//! edualcd's Bluetooth Classic RFCOMM side, as each system offers it: BlueZ on Linux, WinRT on
//! Windows.

#[cfg(target_os = "linux")]
mod bluez;
#[cfg(windows)]
mod winrt;

#[cfg(target_os = "linux")]
pub use bluez::{Error, local_address, serve};
#[cfg(windows)]
pub use winrt::{Error, local_address, serve};
