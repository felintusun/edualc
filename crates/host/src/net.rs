//! edualcd's network side: windows on other machines reach the daemon over TLS at `/api/line`
//! or over Bluetooth Classic RFCOMM, and their asks of this machine's desktop are refused.

#[cfg(any(target_os = "linux", windows))]
pub mod bluetooth;
mod devices;
mod line;
mod listener;
pub mod state;
#[cfg(any(target_os = "linux", windows))]
mod stream;

pub use devices::Devices;
pub(crate) use devices::Kept;
pub use line::{Access, router};
pub use listener::{serve, serve_plain};

/// What the daemon's network side is told: where to listen, with what TLS, and its
/// certificate's fingerprint, which a device's proof covers.
pub struct Config {
    pub listen: std::net::SocketAddr,
    pub tls: rustls::ServerConfig,
    pub fingerprint: crate::ipc::pairing::Fingerprint,
    /// What else is served over the same connections: a page and its files.
    pub page: Option<axum::Router>,
}

/// Where it listens; not the TLS.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("listen", &self.listen)
            .finish_non_exhaustive()
    }
}

/// What the daemon's Bluetooth RFCOMM side is told: its TLS configuration and its
/// certificate's fingerprint.
pub struct BluetoothConfig {
    pub tls: rustls::ServerConfig,
    pub fingerprint: crate::ipc::pairing::Fingerprint,
}

/// Not the TLS key.
impl std::fmt::Debug for BluetoothConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BluetoothConfig")
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}
