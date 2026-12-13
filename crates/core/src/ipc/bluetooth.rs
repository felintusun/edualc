//! Bluetooth Classic RFCOMM streams: a window's connection to an `edualcd --bluetooth` peer by
//! its Bluetooth address and [`super::pairing::RFCOMM_UUID`], and on Windows the byte stream
//! either end carries.

use super::pairing::BluetoothAddress;
use super::stream;

/// An open Bluetooth Classic RFCOMM byte stream.
pub type RfcommStream = tokio::io::DuplexStream;

#[cfg(windows)]
pub use windows_rfcomm::bridge;

/// Connects to `edualcd`'s RFCOMM service on `address`.
///
/// # Errors
///
/// Fails if Bluetooth isn't supported on this platform, the device isn't paired or reachable, or
/// its SDP record doesn't advertise `edualcd`'s UUID.
#[cfg(windows)]
pub async fn connect(address: BluetoothAddress) -> Result<RfcommStream, stream::Error> {
    windows_rfcomm::connect(address).await
}

#[cfg(not(windows))]
pub async fn connect(_address: BluetoothAddress) -> Result<RfcommStream, stream::Error> {
    Err(stream::Error::Unsupported)
}

#[cfg(windows)]
mod windows_rfcomm {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use windows::Devices::Bluetooth::Rfcomm::RfcommServiceId;
    use windows::Devices::Bluetooth::{BluetoothCacheMode, BluetoothDevice};
    use windows::Networking::Sockets::StreamSocket;
    use windows::Storage::Streams::{DataReader, DataWriter, InputStreamOptions};
    use windows::core::GUID;

    use crate::ipc::pairing::{BluetoothAddress, RFCOMM_UUID};
    use crate::ipc::stream;

    const DUPLEX_BUFFER: usize = 64 * 1024;
    const CHUNK_BYTES: usize = 16 * 1024;
    const CHUNK_U32: u32 = 16 * 1024;

    pub(super) async fn connect(
        address: BluetoothAddress,
    ) -> Result<super::RfcommStream, stream::Error> {
        let label = address.to_string();
        let unreachable = |source: windows::core::Error| stream::Error::Bluetooth {
            address: label.clone(),
            source,
        };

        let device = BluetoothDevice::FromBluetoothAddressAsync(address.to_u64())
            .map_err(unreachable)?
            .await
            .map_err(unreachable)?;
        let service_id = RfcommServiceId::FromUuid(GUID::from_u128(RFCOMM_UUID.as_u128()))
            .map_err(unreachable)?;
        // Uncached avoids Windows' stale SDP cache when the machines were paired before edualcd
        // registered its RFCOMM profile.
        let found = device
            .GetRfcommServicesForIdWithCacheModeAsync(&service_id, BluetoothCacheMode::Uncached)
            .map_err(unreachable)?
            .await
            .map_err(unreachable)?;
        let services = found.Services().map_err(unreachable)?;
        if services.Size().map_err(unreachable)? == 0 {
            return Err(stream::Error::NoService(label));
        }
        let service = services.GetAt(0).map_err(unreachable)?;
        let host = service.ConnectionHostName().map_err(unreachable)?;
        let port = service.ConnectionServiceName().map_err(unreachable)?;

        let socket = StreamSocket::new().map_err(unreachable)?;
        socket
            .ConnectAsync(&host, &port)
            .map_err(unreachable)?
            .await
            .map_err(unreachable)?;
        bridge(socket).map_err(unreachable)
    }

    /// Returns a byte stream that pumps to and from the connected `socket`; the socket closes
    /// once the stream is dropped or the socket's peer hangs up.
    ///
    /// Call it within a Tokio runtime: the pumps are tasks of their own.
    ///
    /// # Errors
    ///
    /// Fails if the socket's streams can't be read or written, as when it is closed.
    pub fn bridge(socket: StreamSocket) -> windows::core::Result<super::RfcommStream> {
        let reader = DataReader::CreateDataReader(&socket.InputStream()?)?;
        reader.SetInputStreamOptions(InputStreamOptions::Partial)?;
        let writer = DataWriter::CreateDataWriter(&socket.OutputStream()?)?;

        let (client_end, bridge_end) = tokio::io::duplex(DUPLEX_BUFFER);
        let (mut from_app, mut to_app) = tokio::io::split(bridge_end);
        let closing = socket.clone();

        tokio::spawn(async move {
            let _keep_socket = socket;
            loop {
                let Ok(load) = reader.LoadAsync(CHUNK_U32) else {
                    break;
                };
                let Ok(loaded) = load.await else {
                    break;
                };
                let Ok(loaded) = usize::try_from(loaded) else {
                    break;
                };
                if loaded == 0 {
                    break;
                }
                let mut buf = vec![0u8; loaded];
                if reader.ReadBytes(&mut buf).is_err() {
                    break;
                }
                if to_app.write_all(&buf).await.is_err() {
                    break;
                }
            }
            if let Err(error) = to_app.shutdown().await {
                tracing::debug!(%error, "Bluetooth RFCOMM duplex already closed");
            }
        });

        tokio::spawn(async move {
            let mut buf = vec![0u8; CHUNK_BYTES];
            while let Ok(n) = from_app.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let Some(slice) = buf.get(..n) else {
                    break;
                };
                if writer.WriteBytes(slice).is_err() {
                    break;
                }
                let Ok(store) = writer.StoreAsync() else {
                    break;
                };
                if store.await.is_err() {
                    break;
                }
                let Ok(flush) = writer.FlushAsync() else {
                    break;
                };
                if flush.await.is_err() {
                    break;
                }
            }
            // Our side let go of the line: closing the socket ends the reader's pending load too,
            // rather than leaving the connection open until the peer's next heartbeat.
            if let Err(error) = closing.Close() {
                tracing::debug!(%error, "Bluetooth RFCOMM socket already closed");
            }
        });

        Ok(client_end)
    }

    #[cfg(test)]
    mod tests {
        use std::time::Duration;

        use windows::Networking::HostName;
        use windows::core::HSTRING;

        use super::*;

        /// A TCP `StreamSocket` stands in for RFCOMM: the pumps see only the socket's streams.
        async fn bridged_to_a_peer() -> (super::super::RfcommStream, tokio::net::TcpStream) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("a loopback port");
            let port = listener.local_addr().expect("its address").port();
            let socket = StreamSocket::new().expect("a socket");
            let host = HostName::CreateHostName(&HSTRING::from("127.0.0.1")).expect("a host");
            let connecting = socket
                .ConnectAsync(&host, &HSTRING::from(port.to_string()))
                .expect("connecting");
            let (connected, accepted) = tokio::join!(connecting, listener.accept());
            connected.expect("connected");
            let (peer, _) = accepted.expect("accepted");
            (bridge(socket).expect("bridged"), peer)
        }

        #[tokio::test]
        async fn bytes_cross_both_ways() {
            let (mut line, mut peer) = bridged_to_a_peer().await;
            line.write_all(b"to edualcd").await.expect("written");
            let mut heard = [0u8; 10];
            peer.read_exact(&mut heard).await.expect("the peer reads");
            assert_eq!(&heard, b"to edualcd");
            peer.write_all(b"to the window").await.expect("answered");
            let mut answer = [0u8; 13];
            line.read_exact(&mut answer)
                .await
                .expect("the window reads");
            assert_eq!(&answer, b"to the window");
        }

        #[tokio::test]
        async fn dropping_the_line_hangs_up_on_the_peer() {
            let (line, mut peer) = bridged_to_a_peer().await;
            drop(line);
            let mut rest = Vec::new();
            let read = tokio::time::timeout(Duration::from_secs(5), peer.read_to_end(&mut rest))
                .await
                .expect("the peer sees the line end, without a heartbeat to fail on");
            assert_eq!(read.expect("read to its end"), 0);
        }

        #[tokio::test]
        async fn the_peer_hanging_up_ends_the_line() {
            let (mut line, peer) = bridged_to_a_peer().await;
            drop(peer);
            let mut rest = Vec::new();
            let read = tokio::time::timeout(Duration::from_secs(5), line.read_to_end(&mut rest))
                .await
                .expect("the line ends");
            assert_eq!(read.expect("read to its end"), 0);
        }
    }
}
