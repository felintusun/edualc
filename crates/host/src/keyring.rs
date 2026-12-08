//! The Anthropic API key in the desktop's keyring: the Secret Service on Linux, Credential
//! Manager on Windows, Keychain on macOS. Only the daemon reaches it.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(windows, target_os = "macos"))]
mod native;

#[cfg(target_os = "linux")]
pub use linux::Error;
#[cfg(target_os = "linux")]
pub(crate) use linux::{load, remove, store, stored};

#[cfg(any(windows, target_os = "macos"))]
pub use native::Error;
#[cfg(any(windows, target_os = "macos"))]
pub(crate) use native::{load, remove, store, stored};
