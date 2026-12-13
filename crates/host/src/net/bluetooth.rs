//! edualcd's Bluetooth Classic RFCOMM side, as each system offers it: BlueZ on Linux, WinRT on
//! Windows.

#[cfg(target_os = "linux")]
mod bluez;
#[cfg(windows)]
mod winrt;

#[cfg(target_os = "linux")]
pub use bluez::{Error, Offered, local_address, offer};
#[cfg(windows)]
pub use winrt::{Error, Offered, local_address, offer};
