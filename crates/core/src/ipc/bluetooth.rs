//! Bluetooth Classic RFCOMM streams: a window's connection to a `wartend --bluetooth` peer by
//! its Bluetooth address and [`super::pairing::RFCOMM_UUID`], discovery of paired machines
//! offering that service, and on Windows the byte stream either end carries.

use super::pairing::BluetoothAddress;
use super::stream;

/// An open Bluetooth Classic RFCOMM byte stream.
pub type RfcommStream = tokio::io::DuplexStream;

/// A machine paired with this one in the operating system's Bluetooth settings whose SDP record
/// (or cached BlueZ UUID list) includes `wartend`'s RFCOMM service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundDevice {
    pub name: String,
    pub address: BluetoothAddress,
}

/// Returns whether this platform can discover and dial `wartend` over Bluetooth Classic RFCOMM.
#[must_use]
pub const fn supported() -> bool {
    cfg!(any(windows, target_os = "linux"))
}

#[cfg(windows)]
pub use windows_rfcomm::bridge;

/// Connects to `wartend`'s RFCOMM service on `address`.
///
/// # Errors
///
/// Fails if Bluetooth isn't supported on this platform, the device isn't paired or reachable, or
/// its SDP record doesn't advertise `wartend`'s UUID.
#[cfg(windows)]
pub async fn connect(address: BluetoothAddress) -> Result<RfcommStream, stream::Error> {
    windows_rfcomm::connect(address).await
}

/// Connects to `wartend`'s RFCOMM service on `address` through BlueZ (`org.bluez.Profile1`).
///
/// # Errors
///
/// Fails if BlueZ isn't reachable, the device isn't paired, or its SDP record doesn't advertise
/// `wartend`'s UUID.
#[cfg(target_os = "linux")]
pub async fn connect(address: BluetoothAddress) -> Result<RfcommStream, stream::Error> {
    linux_rfcomm::connect(address).await
}

#[cfg(not(any(windows, target_os = "linux")))]
pub async fn connect(_address: BluetoothAddress) -> Result<RfcommStream, stream::Error> {
    Err(stream::Error::Unsupported)
}

/// Lists OS-paired Bluetooth machines whose SDP record currently advertises `wartend`'s RFCOMM
/// service (probed live).
///
/// # Errors
///
/// Fails if Bluetooth discovery isn't supported on this platform or the system Bluetooth service
/// can't be reached.
#[cfg(windows)]
pub async fn discover() -> Result<Vec<FoundDevice>, stream::Error> {
    windows_rfcomm::discover().await
}

/// Lists OS-paired Bluetooth machines whose BlueZ `UUIDs` list includes `wartend`'s RFCOMM
/// service. BlueZ caches those UUIDs from prior SDP lookups, so a listed machine may not have
/// `wartend --bluetooth` running right now.
///
/// # Errors
///
/// Fails if BlueZ can't be reached on the system bus.
#[cfg(target_os = "linux")]
pub async fn discover() -> Result<Vec<FoundDevice>, stream::Error> {
    linux_rfcomm::discover().await
}

#[cfg(not(any(windows, target_os = "linux")))]
pub async fn discover() -> Result<Vec<FoundDevice>, stream::Error> {
    Err(stream::Error::Unsupported)
}

#[cfg(target_os = "linux")]
mod linux_rfcomm {
    use std::collections::HashMap;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream as StdUnixStream;
    use std::time::Duration;

    use tokio::net::UnixStream;
    use tokio::sync::mpsc;
    use zbus::{ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

    use super::FoundDevice;
    use crate::ipc::device::DeviceName;
    use crate::ipc::pairing::{BluetoothAddress, RFCOMM_UUID};
    use crate::ipc::stream;

    const DUPLEX_BUFFER: usize = 64 * 1024;
    const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

    type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedVariant>>>;

    pub(super) async fn discover() -> Result<Vec<FoundDevice>, stream::Error> {
        let connection = zbus::Connection::system()
            .await
            .map_err(stream::Error::BluezDiscover)?;
        let objects = managed_objects(&connection)
            .await
            .map_err(stream::Error::BluezDiscover)?;
        Ok(parse_found_devices(&objects))
    }

    pub(super) async fn connect(
        address: BluetoothAddress,
    ) -> Result<super::RfcommStream, stream::Error> {
        let label = address.to_string();
        let bus_err = |source: zbus::Error| stream::Error::Bluez {
            address: label.clone(),
            source,
        };
        let connection = zbus::Connection::system().await.map_err(&bus_err)?;
        let bluez_owner = bluez_bus_owner(&connection).await.map_err(&bus_err)?;
        let objects = managed_objects(&connection).await.map_err(&bus_err)?;
        let Some(device_path) = find_device_path(&objects, address) else {
            return Err(stream::Error::NoService(label));
        };

        let (connected_tx, mut connected_rx) = mpsc::channel(1);
        let profile = ClientProfile {
            bluez_owner,
            device_path: device_path.to_string(),
            connected: connected_tx,
        };
        let unique = uuid::Uuid::new_v4().simple();
        let profile_path = ObjectPath::try_from(format!(
            "/org/warte/bluetooth/client/{}/u{unique}",
            std::process::id()
        ))
        .map_err(&bus_err)?;
        connection
            .object_server()
            .at(&profile_path, profile)
            .await
            .map_err(&bus_err)?;

        let manager = zbus::Proxy::new(
            &connection,
            "org.bluez",
            "/org/bluez",
            "org.bluez.ProfileManager1",
        )
        .await
        .map_err(&bus_err)?;
        let mut options: HashMap<&str, Variant<'_>> = HashMap::new();
        options.insert("Name", Variant::from("warten"));
        options.insert("Role", Variant::from("client"));
        options.insert("RequireAuthentication", Variant::from(true));
        options.insert("RequireAuthorization", Variant::from(false));
        let uuid = RFCOMM_UUID.hyphenated().to_string();
        manager
            .call::<_, _, ()>("RegisterProfile", &(&profile_path, uuid.as_str(), options))
            .await
            .map_err(&bus_err)?;

        let device = zbus::Proxy::new(&connection, "org.bluez", device_path, "org.bluez.Device1")
            .await
            .map_err(&bus_err)?;
        let uuid_arg = (uuid.as_str(),);
        let mut connect_call = std::pin::pin!(device.call::<_, _, ()>("ConnectProfile", &uuid_arg));
        let mut connect_done = false;
        let received = tokio::time::timeout(CONNECT_TIMEOUT, async {
            loop {
                tokio::select! {
                    call_result = &mut connect_call, if !connect_done => {
                        connect_done = true;
                        if let Err(error) = call_result {
                            // BlueZ reports DoesNotExist / NotAvailable when SDP has no record.
                            let message = error.to_string();
                            if message.contains("DoesNotExist") || message.contains("NotAvailable") {
                                return Err(stream::Error::NoService(label.clone()));
                            }
                            return Err(bus_err(error));
                        }
                    }
                    fd = connected_rx.recv() => {
                        return fd.ok_or_else(|| stream::Error::NoService(label.clone()));
                    }
                }
            }
        })
        .await
        .map_err(|_elapsed| stream::Error::Slow(label.clone()))??;

        let unix = rfcomm_stream(received).map_err(|source| stream::Error::Unreachable {
            address: label,
            source,
        })?;
        Ok(bridge_unix(unix, connection))
    }

    async fn bluez_bus_owner(connection: &zbus::Connection) -> Result<String, zbus::Error> {
        let dbus = zbus::Proxy::new(
            connection,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        )
        .await?;
        dbus.call("GetNameOwner", &("org.bluez",)).await
    }

    async fn managed_objects(connection: &zbus::Connection) -> Result<ManagedObjects, zbus::Error> {
        let proxy = zbus::Proxy::new(
            connection,
            "org.bluez",
            "/",
            "org.freedesktop.DBus.ObjectManager",
        )
        .await?;
        proxy.call("GetManagedObjects", &()).await
    }

    fn parse_found_devices(objects: &ManagedObjects) -> Vec<FoundDevice> {
        let wanted = RFCOMM_UUID.hyphenated().to_string();
        let mut found: Vec<FoundDevice> = objects
            .values()
            .filter_map(|interfaces| {
                let props = interfaces.get("org.bluez.Device1")?;
                let paired = props
                    .get("Paired")
                    .and_then(|value| bool::try_from(value).ok())?;
                if !paired {
                    return None;
                }
                let uuids: Vec<String> = props
                    .get("UUIDs")
                    .and_then(|value| Vec::<String>::try_from(value.clone()).ok())?;
                if !uuids.iter().any(|uuid| uuid.eq_ignore_ascii_case(&wanted)) {
                    return None;
                }
                let address_text = props
                    .get("Address")
                    .and_then(|value| <&str>::try_from(value).ok())?;
                let address: BluetoothAddress = address_text.parse().ok()?;
                let name = props
                    .get("Alias")
                    .and_then(|value| <&str>::try_from(value).ok())
                    .and_then(|name| DeviceName::parse(name).ok())
                    .or_else(|| {
                        props
                            .get("Name")
                            .and_then(|value| <&str>::try_from(value).ok())
                            .and_then(|name| DeviceName::parse(name).ok())
                    })
                    .map_or_else(|| address.to_string(), |name| name.as_str().to_owned());
                Some(FoundDevice { name, address })
            })
            .collect();
        found.sort_by(|left, right| {
            left.name
                .to_lowercase()
                .cmp(&right.name.to_lowercase())
                .then_with(|| left.address.to_string().cmp(&right.address.to_string()))
        });
        found.dedup_by(|left, right| left.address == right.address);
        found
    }

    fn find_device_path(
        objects: &ManagedObjects,
        wanted: BluetoothAddress,
    ) -> Option<OwnedObjectPath> {
        objects.iter().find_map(|(path, interfaces)| {
            let props = interfaces.get("org.bluez.Device1")?;
            let address_text = props
                .get("Address")
                .and_then(|value| <&str>::try_from(value).ok())?;
            let address: BluetoothAddress = address_text.parse().ok()?;
            (address == wanted).then(|| path.clone())
        })
    }

    fn rfcomm_stream(fd: OwnedFd) -> std::io::Result<UnixStream> {
        let stream = StdUnixStream::from(fd);
        stream.set_nonblocking(true)?;
        UnixStream::from_std(stream)
    }

    /// Bridges a connected BlueZ RFCOMM Unix stream to a [`super::RfcommStream`], holding the
    /// D-Bus connection open until the stream closes so BlueZ keeps the profile registered.
    fn bridge_unix(mut unix: UnixStream, connection: zbus::Connection) -> super::RfcommStream {
        let (client_end, mut bridge_end) = tokio::io::duplex(DUPLEX_BUFFER);
        tokio::spawn(async move {
            let _keep_profile = connection;
            if let Err(error) = tokio::io::copy_bidirectional(&mut bridge_end, &mut unix).await {
                tracing::debug!(%error, "Linux Bluetooth RFCOMM bridge ended");
            }
        });
        client_end
    }

    struct ClientProfile {
        bluez_owner: String,
        device_path: String,
        connected: mpsc::Sender<OwnedFd>,
    }

    #[zbus::interface(name = "org.bluez.Profile1")]
    impl ClientProfile {
        async fn release(&self) {
            tracing::debug!("BlueZ released warten's client Bluetooth profile");
        }

        async fn new_connection(
            &self,
            #[zbus(header)] header: zbus::message::Header<'_>,
            device: ObjectPath<'_>,
            fd: zbus::OwnedFd,
            _properties: HashMap<String, OwnedVariant>,
        ) {
            if header.sender().map(zbus::names::UniqueName::as_str)
                != Some(self.bluez_owner.as_str())
            {
                tracing::debug!(
                    sender = ?header.sender(),
                    expected = %self.bluez_owner,
                    "ignoring Bluetooth NewConnection from non-BlueZ bus sender"
                );
                return;
            }
            if device.as_str() != self.device_path {
                tracing::debug!(%device, expected = %self.device_path, "ignoring unexpected Bluetooth peer");
                return;
            }
            let owned: OwnedFd = fd.into();
            if self.connected.send(owned).await.is_err() {
                tracing::debug!("Bluetooth client connect stopped waiting before NewConnection");
            }
        }

        async fn request_disconnection(&self, device: ObjectPath<'_>) {
            tracing::debug!(%device, "BlueZ requested client Bluetooth disconnection");
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn device_entry(
            path: &str,
            address: &str,
            alias: &str,
            paired: bool,
            uuids: &[&str],
        ) -> (
            OwnedObjectPath,
            HashMap<String, HashMap<String, OwnedVariant>>,
        ) {
            let mut props = HashMap::new();
            props.insert(
                "Address".to_owned(),
                OwnedVariant::try_from(Variant::from(address)).expect("address"),
            );
            props.insert(
                "Alias".to_owned(),
                OwnedVariant::try_from(Variant::from(alias)).expect("alias"),
            );
            props.insert(
                "Paired".to_owned(),
                OwnedVariant::try_from(Variant::from(paired)).expect("paired"),
            );
            let list: Vec<String> = uuids.iter().map(|uuid| (*uuid).to_owned()).collect();
            props.insert(
                "UUIDs".to_owned(),
                OwnedVariant::try_from(Variant::from(list)).expect("uuids"),
            );
            let mut ifaces = HashMap::new();
            ifaces.insert("org.bluez.Device1".to_owned(), props);
            let path = OwnedObjectPath::try_from(path).expect("object path");
            (path, ifaces)
        }

        #[test]
        fn discovery_keeps_only_paired_devices_advertising_wartes_uuid() {
            let uuid = RFCOMM_UUID.hyphenated().to_string();
            let upper = uuid.to_ascii_uppercase();
            let objects: ManagedObjects = [
                device_entry(
                    "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_01",
                    "AA:BB:CC:DD:EE:01",
                    "notebook",
                    true,
                    &[upper.as_str()],
                ),
                device_entry(
                    "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_02",
                    "AA:BB:CC:DD:EE:02",
                    "unpaired-box",
                    false,
                    &[uuid.as_str()],
                ),
                device_entry(
                    "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_03",
                    "AA:BB:CC:DD:EE:03",
                    "headphones",
                    true,
                    &["0000110b-0000-1000-8000-00805f9b34fb"],
                ),
                device_entry(
                    "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_04",
                    "AA:BB:CC:DD:EE:04",
                    "build-box",
                    true,
                    &[uuid.as_str()],
                ),
            ]
            .into_iter()
            .collect();

            let found = parse_found_devices(&objects);
            assert_eq!(
                found,
                vec![
                    FoundDevice {
                        name: "build-box".to_owned(),
                        address: "AA:BB:CC:DD:EE:04".parse().expect("address"),
                    },
                    FoundDevice {
                        name: "notebook".to_owned(),
                        address: "AA:BB:CC:DD:EE:01".parse().expect("address"),
                    },
                ]
            );
            assert_eq!(
                find_device_path(&objects, "AA:BB:CC:DD:EE:01".parse().expect("address"))
                    .map(|path| path.to_string()),
                Some("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_01".to_owned())
            );
            assert_eq!(
                find_device_path(&objects, "11:22:33:44:55:66".parse().expect("address")),
                None
            );
        }

        #[test]
        fn discovery_falls_back_to_address_for_untrusted_aliases() {
            let uuid = RFCOMM_UUID.hyphenated().to_string();
            let oversized = "x".repeat(DeviceName::LONGEST + 1);
            let objects: ManagedObjects = [
                device_entry(
                    "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_10",
                    "AA:BB:CC:DD:EE:10",
                    "evil\x1b[31m",
                    true,
                    &[uuid.as_str()],
                ),
                device_entry(
                    "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_11",
                    "AA:BB:CC:DD:EE:11",
                    &oversized,
                    true,
                    &[uuid.as_str()],
                ),
            ]
            .into_iter()
            .collect();

            let found = parse_found_devices(&objects);
            assert_eq!(
                found,
                vec![
                    FoundDevice {
                        name: "AA:BB:CC:DD:EE:10".to_owned(),
                        address: "AA:BB:CC:DD:EE:10".parse().expect("address"),
                    },
                    FoundDevice {
                        name: "AA:BB:CC:DD:EE:11".to_owned(),
                        address: "AA:BB:CC:DD:EE:11".parse().expect("address"),
                    },
                ]
            );
        }
    }
}

#[cfg(windows)]
mod windows_rfcomm {
    use std::time::Duration;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use windows::Devices::Bluetooth::Rfcomm::RfcommServiceId;
    use windows::Devices::Bluetooth::{BluetoothCacheMode, BluetoothDevice};
    use windows::Devices::Enumeration::DeviceInformation;
    use windows::Networking::Sockets::StreamSocket;
    use windows::Storage::Streams::{DataReader, DataWriter, InputStreamOptions};
    use windows::core::{GUID, HSTRING};

    use super::FoundDevice;
    use crate::ipc::device::DeviceName;
    use crate::ipc::pairing::{BluetoothAddress, RFCOMM_UUID};
    use crate::ipc::stream;

    const DUPLEX_BUFFER: usize = 64 * 1024;
    const CHUNK_BYTES: usize = 16 * 1024;
    const CHUNK_U32: u32 = 16 * 1024;
    /// Per-device SDP lookup budget so an unreachable paired device doesn't stall discovery.
    const PROBE_TIMEOUT: Duration = Duration::from_secs(6);

    pub(super) async fn discover() -> Result<Vec<FoundDevice>, stream::Error> {
        let selector = BluetoothDevice::GetDeviceSelectorFromPairingState(true)
            .map_err(stream::Error::BluetoothDiscover)?;
        let infos = DeviceInformation::FindAllAsyncAqsFilter(&selector)
            .map_err(stream::Error::BluetoothDiscover)?
            .await
            .map_err(stream::Error::BluetoothDiscover)?;
        let count = infos.Size().map_err(stream::Error::BluetoothDiscover)?;
        let mut candidates = Vec::new();
        for index in 0..count {
            let Ok(info) = infos.GetAt(index) else {
                continue;
            };
            let Ok(id) = info.Id() else {
                continue;
            };
            let fallback_name = info
                .Name()
                .map(|name| name.to_string_lossy())
                .unwrap_or_default();
            candidates.push((id, fallback_name));
        }

        let mut probes = tokio::task::JoinSet::new();
        for (id, fallback_name) in candidates {
            probes.spawn(async move {
                tokio::time::timeout(PROBE_TIMEOUT, probe_device(id, fallback_name))
                    .await
                    .ok()
                    .flatten()
            });
        }
        let mut found = Vec::new();
        while let Some(result) = probes.join_next().await {
            if let Ok(Some(device)) = result {
                found.push(device);
            }
        }
        found.sort_by(|left, right| {
            left.name
                .to_lowercase()
                .cmp(&right.name.to_lowercase())
                .then_with(|| left.address.to_string().cmp(&right.address.to_string()))
        });
        found.dedup_by(|left, right| left.address == right.address);
        Ok(found)
    }

    async fn probe_device(id: HSTRING, fallback_name: String) -> Option<FoundDevice> {
        let device = BluetoothDevice::FromIdAsync(&id).ok()?.await.ok()?;
        let service_id = RfcommServiceId::FromUuid(GUID::from_u128(RFCOMM_UUID.as_u128())).ok()?;
        // Uncached avoids Windows' stale SDP cache when the machines were paired before wartend
        // registered its RFCOMM profile.
        let found = device
            .GetRfcommServicesForIdWithCacheModeAsync(&service_id, BluetoothCacheMode::Uncached)
            .ok()?
            .await
            .ok()?;
        let services = found.Services().ok()?;
        if services.Size().ok()? == 0 {
            return None;
        }
        let [_, _, a, b, c, d, e, f] = device.BluetoothAddress().ok()?.to_be_bytes();
        let address = BluetoothAddress::new([a, b, c, d, e, f]);
        let name = device
            .Name()
            .ok()
            .map(|name| name.to_string_lossy())
            .and_then(|name| DeviceName::parse(&name).ok())
            .or_else(|| DeviceName::parse(&fallback_name).ok())
            .map_or_else(|| address.to_string(), |name| name.as_str().to_owned());
        Some(FoundDevice { name, address })
    }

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
        // Uncached avoids Windows' stale SDP cache when the machines were paired before wartend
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
            line.write_all(b"to wartend").await.expect("written");
            let mut heard = [0u8; 10];
            peer.read_exact(&mut heard).await.expect("the peer reads");
            assert_eq!(&heard, b"to wartend");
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
