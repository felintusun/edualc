//! Linux Bluetooth Classic RFCOMM listener over BlueZ D-Bus (`org.bluez.ProfileManager1` /
//! `org.bluez.Profile1`), using pure-Rust `zbus` with no `libdbus` dependency.

use std::collections::HashMap;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream as StdUnixStream;

use tokio::net::UnixStream;
use tokio::sync::mpsc;
use zbus::{ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

use crate::ipc::pairing::{BluetoothAddress, RFCOMM_UUID};
use crate::net::line::Access;

/// D-Bus object path where edualcd exports its `org.bluez.Profile1` handler.
const PROFILE_PATH: &str = "/org/edualc/bluetooth/profile";
/// Incoming RFCOMM socket queue between the D-Bus callback and the accept loop.
const PENDING_CONNECTIONS: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("couldn't reach the system D-Bus for Bluetooth: {0}")]
    Bus(#[from] zbus::Error),
    #[error("no Bluetooth adapter found in BlueZ (is bluetoothd running?)")]
    NoAdapter,
    #[error("the Bluetooth adapter {0} is powered off")]
    PoweredOff(String),
    #[error("BlueZ gave an invalid adapter address: {0}")]
    BadAddress(#[from] crate::ipc::pairing::NotABluetoothAddress),
    #[error("couldn't register edualcd's Bluetooth RFCOMM profile with BlueZ: {0}")]
    Register(#[source] zbus::Error),
    #[error("no runtime to ask BlueZ with: {0}")]
    Runtime(#[source] std::io::Error),
}

type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedVariant>>>;

/// Returns the Bluetooth address of the first available BlueZ adapter.
///
/// # Errors
///
/// Fails if D-Bus or BlueZ isn't reachable, no adapter exists, or the adapter is powered off.
pub async fn local_address() -> Result<BluetoothAddress, Error> {
    let connection = zbus::Connection::system().await?;
    let proxy = zbus::Proxy::new(
        &connection,
        "org.bluez",
        "/",
        "org.freedesktop.DBus.ObjectManager",
    )
    .await?;
    let objects: ManagedObjects = proxy.call("GetManagedObjects", &()).await?;
    let mut adapters: Vec<(String, HashMap<String, OwnedVariant>)> = objects
        .into_iter()
        .filter_map(|(path, mut interfaces)| {
            interfaces
                .remove("org.bluez.Adapter1")
                .map(|props| (path.to_string(), props))
        })
        .collect();
    adapters.sort_by(|(a, _), (b, _)| a.cmp(b));
    let Some((path, props)) = adapters.into_iter().next() else {
        return Err(Error::NoAdapter);
    };
    let powered = props
        .get("Powered")
        .and_then(|value| bool::try_from(value).ok())
        .ok_or(Error::NoAdapter)?;
    if !powered {
        return Err(Error::PoweredOff(path));
    }
    let address = props
        .get("Address")
        .and_then(|value| <&str>::try_from(value).ok())
        .ok_or(Error::NoAdapter)?;
    Ok(address.parse()?)
}

/// edualcd's RFCOMM profile, registered with BlueZ, with the connections BlueZ hands it.
pub struct Offered {
    // BlueZ reaches the profile over this connection; it is unregistered as it closes.
    _connection: zbus::Connection,
    incoming: mpsc::Receiver<OwnedFd>,
}

impl Offered {
    /// Serves the connections BlueZ hands the profile, over TLS, for as long as it is registered.
    pub async fn serve(mut self, tls: rustls::ServerConfig, access: Access) {
        while let Some(fd) = self.incoming.recv().await {
            match rfcomm_stream(fd) {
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
    }
}

/// Registers edualcd's RFCOMM profile with BlueZ; BlueZ hands it connections from here on,
/// which [`Offered::serve`] serves.
///
/// # Errors
///
/// Fails if D-Bus or BlueZ rejects the profile registration.
pub async fn offer() -> Result<Offered, Error> {
    let connection = zbus::Connection::system().await?;
    let (incoming_tx, incoming) = mpsc::channel(PENDING_CONNECTIONS);
    let profile = Profile {
        incoming: incoming_tx,
    };
    let path = ObjectPath::from_static_str_unchecked(PROFILE_PATH);
    connection.object_server().at(&path, profile).await?;

    let manager = zbus::Proxy::new(
        &connection,
        "org.bluez",
        "/org/bluez",
        "org.bluez.ProfileManager1",
    )
    .await?;
    let mut options: HashMap<&str, Variant<'_>> = HashMap::new();
    options.insert("Name", Variant::from("edualcd"));
    options.insert("Role", Variant::from("server"));
    options.insert("RequireAuthentication", Variant::from(true));
    options.insert("RequireAuthorization", Variant::from(false));
    let uuid = RFCOMM_UUID.hyphenated().to_string();
    manager
        .call::<_, _, ()>("RegisterProfile", &(&path, uuid.as_str(), options))
        .await
        .map_err(Error::Register)?;
    tracing::info!(%uuid, "registered Bluetooth RFCOMM profile");
    Ok(Offered {
        _connection: connection,
        incoming,
    })
}

/// Wraps a connected BlueZ RFCOMM file descriptor as a non-blocking Tokio stream.
fn rfcomm_stream(fd: OwnedFd) -> io::Result<UnixStream> {
    let stream = StdUnixStream::from(fd);
    stream.set_nonblocking(true)?;
    UnixStream::from_std(stream)
}

/// BlueZ `org.bluez.Profile1` object that receives connected RFCOMM file descriptors.
struct Profile {
    incoming: mpsc::Sender<OwnedFd>,
}

#[zbus::interface(name = "org.bluez.Profile1")]
impl Profile {
    async fn release(&self) {
        tracing::info!("BlueZ released edualcd's Bluetooth RFCOMM profile");
    }

    async fn new_connection(
        &self,
        device: ObjectPath<'_>,
        fd: zbus::OwnedFd,
        _properties: HashMap<String, OwnedVariant>,
    ) {
        tracing::info!(%device, "accepted Bluetooth RFCOMM connection");
        let owned: OwnedFd = fd.into();
        if self.incoming.send(owned).await.is_err() {
            tracing::debug!("Bluetooth RFCOMM accept loop ended");
        }
    }

    async fn request_disconnection(&self, device: ObjectPath<'_>) {
        tracing::info!(%device, "BlueZ requested Bluetooth RFCOMM disconnection");
    }
}
