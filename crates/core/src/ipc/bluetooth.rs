//! Client-side Bluetooth Classic RFCOMM connection: opens a stream to an `edualcd --bluetooth`
//! peer by its Bluetooth address and [`super::pairing::RFCOMM_UUID`].

use super::pairing::BluetoothAddress;
use super::stream;

/// An open Bluetooth Classic RFCOMM byte stream.
pub type RfcommStream = tokio::io::DuplexStream;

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

        let reader = DataReader::CreateDataReader(&socket.InputStream().map_err(unreachable)?)
            .map_err(unreachable)?;
        reader
            .SetInputStreamOptions(InputStreamOptions::Partial)
            .map_err(unreachable)?;
        let writer = DataWriter::CreateDataWriter(&socket.OutputStream().map_err(unreachable)?)
            .map_err(unreachable)?;

        let (client_end, bridge_end) = tokio::io::duplex(DUPLEX_BUFFER);
        let (mut from_app, mut to_app) = tokio::io::split(bridge_end);

        // Keep `socket` alive for the lifetime of the reader pump; closing either side ends both.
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
        });

        Ok(client_end)
    }
}
