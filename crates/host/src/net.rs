//! edualcd's network side: windows on other machines reach the daemon over TLS at `/api/line`
//! or over Bluetooth Classic RFCOMM, and their asks of this machine's desktop are refused.

#[cfg(target_os = "linux")]
pub mod bluetooth;
mod line;
mod listener;
pub mod state;
#[cfg(target_os = "linux")]
mod stream;

pub use line::{Access, router};
pub use listener::{serve, serve_plain};

/// What the daemon's network side is told: where to listen, with what TLS, its certificate
/// fingerprint, and the token a line must prove knowledge of.
pub struct Config {
    pub listen: std::net::SocketAddr,
    pub tls: rustls::ServerConfig,
    pub fingerprint: crate::ipc::pairing::Fingerprint,
    pub token: crate::ipc::Token,
    /// What else is served over the same connections: a page and its files.
    pub page: Option<axum::Router>,
}

/// Where it listens; neither the TLS nor the token.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("listen", &self.listen)
            .finish_non_exhaustive()
    }
}

/// What the daemon's Bluetooth RFCOMM side is told: its TLS configuration, certificate
/// fingerprint, and the token a line must prove knowledge of.
pub struct BluetoothConfig {
    pub tls: rustls::ServerConfig,
    pub fingerprint: crate::ipc::pairing::Fingerprint,
    pub token: crate::ipc::Token,
}

/// Neither the TLS key nor the token.
impl std::fmt::Debug for BluetoothConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BluetoothConfig")
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}
