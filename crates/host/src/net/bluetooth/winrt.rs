//! Windows Bluetooth Classic RFCOMM listener over WinRT: an RFCOMM service provider for
//! edualcd's UUID and a stream socket listener bound to it.

use tokio::sync::mpsc;
use windows::Devices::Bluetooth::BluetoothAdapter;
use windows::Devices::Bluetooth::Rfcomm::{RfcommServiceId, RfcommServiceProvider};
use windows::Devices::Radios::RadioState;
use windows::Foundation::TypedEventHandler;
use windows::Networking::Sockets::{
    SocketProtectionLevel, StreamSocket, StreamSocketListener,
    StreamSocketListenerConnectionReceivedEventArgs,
};
use windows::Storage::Streams::DataWriter;
use windows::core::GUID;

use crate::ipc::pairing::{BluetoothAddress, RFCOMM_UUID};
use crate::net::line::Access;

/// Incoming RFCOMM sockets queued between WinRT's callback and the accept loop.
const PENDING_CONNECTIONS: usize = 32;
/// The SDP ServiceName attribute, in the primary language's base (Bluetooth Core 5.4, Vol 3,
/// Part B, 5.1.15).
const SDP_SERVICE_NAME: u32 = 0x0100;
/// "edualcd", as BlueZ's profile is named on Linux, as an SDP text string whose length follows
/// in one byte: type 4, size index 5 (Bluetooth Core 5.4, Vol 3, Part B, 3.2–3.3).
const SDP_NAMED_EDUALCD: [u8; 9] = [(4 << 3) | 5, 7, b'e', b'd', b'u', b'a', b'l', b'c', b'd'];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no Bluetooth adapter on this machine")]
    NoAdapter,
    #[error("the Bluetooth adapter has no Bluetooth Classic, which RFCOMM needs")]
    NoClassic,
    #[error("the Bluetooth adapter's radio is off")]
    PoweredOff,
    #[error("couldn't ask Windows about the Bluetooth adapter: {0}")]
    Adapter(#[source] windows::core::Error),
    #[error("couldn't offer edualcd's Bluetooth RFCOMM service: {0}")]
    Register(#[source] windows::core::Error),
    #[error("no runtime to ask Windows with: {0}")]
    Runtime(#[source] std::io::Error),
}

/// Returns the Bluetooth address of this machine's default adapter.
///
/// # Errors
///
/// [`Error::NoAdapter`] if Windows has no default adapter, [`Error::NoClassic`] if it has no
/// Bluetooth Classic, [`Error::PoweredOff`] if its radio is off, and [`Error::Adapter`] if
/// Windows can't be asked, as when its Bluetooth service is stopped.
pub async fn local_address() -> Result<BluetoothAddress, Error> {
    let adapter = BluetoothAdapter::GetDefaultAsync()
        .map_err(Error::Adapter)?
        .await
        .map_err(|error| {
            // windows-rs gives a null result, Windows' answer when there is no adapter, as the
            // empty error.
            if error == windows::core::Error::empty() {
                Error::NoAdapter
            } else {
                Error::Adapter(error)
            }
        })?;
    if !adapter.IsClassicSupported().map_err(Error::Adapter)? {
        return Err(Error::NoClassic);
    }
    let radio = adapter
        .GetRadioAsync()
        .map_err(Error::Adapter)?
        .await
        .map_err(Error::Adapter)?;
    if radio.State().map_err(Error::Adapter)? != RadioState::On {
        return Err(Error::PoweredOff);
    }
    // A Bluetooth address is 48 bits, in the low six bytes.
    let [_, _, a, b, c, d, e, f] = adapter
        .BluetoothAddress()
        .map_err(Error::Adapter)?
        .to_be_bytes();
    Ok(BluetoothAddress::new([a, b, c, d, e, f]))
}

/// edualcd's RFCOMM service, in this machine's SDP record, with the connections it takes.
pub struct Offered {
    // The service is withdrawn as these are dropped.
    _provider: RfcommServiceProvider,
    _listener: StreamSocketListener,
    incoming: mpsc::Receiver<StreamSocket>,
}

impl Offered {
    /// Serves the connections the service takes, over TLS, for as long as it is offered.
    pub async fn serve(mut self, tls: rustls::ServerConfig, access: Access) {
        while let Some(socket) = self.incoming.recv().await {
            accept(socket, &tls, &access);
        }
    }
}

/// Offers edualcd's RFCOMM service in this machine's SDP record; it takes connections from here
/// on, which [`Offered::serve`] serves.
///
/// # Errors
///
/// Fails if Windows refuses the service or the listener.
pub async fn offer() -> Result<Offered, Error> {
    let service_id = RfcommServiceId::FromUuid(GUID::from_u128(RFCOMM_UUID.as_u128()))
        .map_err(Error::Register)?;
    let provider = RfcommServiceProvider::CreateAsync(&service_id)
        .map_err(Error::Register)?
        .await
        .map_err(Error::Register)?;

    let (incoming_tx, incoming) = mpsc::channel(PENDING_CONNECTIONS);
    let listener = StreamSocketListener::new().map_err(Error::Register)?;
    send_connections(&listener, incoming_tx).map_err(Error::Register)?;
    // An encrypted link, whose pairing may have been Just Works, as BlueZ's
    // RequireAuthentication lets in on Linux. What lets a window in is TLS with the pinned
    // certificate and its device's proof, not the link.
    listener
        .BindServiceNameWithProtectionLevelAsync(
            &service_id.AsString().map_err(Error::Register)?,
            SocketProtectionLevel::BluetoothEncryptionAllowNullAuthentication,
        )
        .map_err(Error::Register)?
        .await
        .map_err(Error::Register)?;
    name_service(&provider).map_err(Error::Register)?;
    provider
        .StartAdvertising(&listener)
        .map_err(Error::Register)?;
    tracing::info!(uuid = %RFCOMM_UUID.hyphenated(), "offering Bluetooth RFCOMM service");
    Ok(Offered {
        _provider: provider,
        _listener: listener,
        incoming,
    })
}

/// Has `listener` send each socket it takes to `incoming`.
// The handler isn't `Send`, so it is made and dropped here, outside `serve`'s awaits; the
// listener holds it from then on.
fn send_connections(
    listener: &StreamSocketListener,
    incoming: mpsc::Sender<StreamSocket>,
) -> windows::core::Result<()> {
    let received = TypedEventHandler::<
        StreamSocketListener,
        StreamSocketListenerConnectionReceivedEventArgs,
    >::new(move |_listener, received| {
        let socket = received.ok()?.Socket()?;
        if incoming.try_send(socket).is_err() {
            // The accept loop is gone or far behind: the socket closes as it is dropped, and
            // the window tries again.
            tracing::warn!("a Bluetooth RFCOMM connection let go: too many waiting");
        }
        Ok(())
    });
    listener.ConnectionReceived(&received)?;
    Ok(())
}

/// Carries a connected socket as a window's line.
fn accept(socket: StreamSocket, tls: &rustls::ServerConfig, access: &Access) {
    let peer = socket
        .Information()
        .and_then(|information| information.RemoteHostName())
        .and_then(|host| host.DisplayName())
        .map(|name| name.to_string_lossy());
    match peer {
        Ok(peer) => tracing::info!(%peer, "accepted Bluetooth RFCOMM connection"),
        Err(error) => {
            tracing::info!(%error, "accepted Bluetooth RFCOMM connection, from whom unsaid")
        }
    }
    match edualc_core::ipc::bluetooth::bridge(socket) {
        Ok(stream) => {
            tokio::spawn(crate::net::stream::carry_stream(
                stream,
                tls.clone(),
                access.clone(),
            ));
        }
        Err(error) => {
            tracing::warn!(%error, "couldn't prepare incoming Bluetooth RFCOMM socket");
        }
    }
}

/// Names edualcd's service in its SDP record.
fn name_service(provider: &RfcommServiceProvider) -> windows::core::Result<()> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(&SDP_NAMED_EDUALCD)?;
    provider
        .SdpRawAttributes()?
        .Insert(SDP_SERVICE_NAME, &writer.DetachBuffer()?)?;
    Ok(())
}
