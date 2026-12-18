//! Warte's daemon (`wartend`): runs the agents' sessions for the windows and reads their files.

// The window's modules, under the names this crate's modules know them by.
use warte_core::*;

mod acp;
mod daemon;
pub mod demo;
mod driver;
mod files;
mod keyring;
pub mod net;
#[cfg(windows)]
mod running;
mod snapshots;
mod spawn;
mod usage;

// What `wartend` starts as: the daemon (with its network side, [`net`], if it is given one), or
// an ACP session's adapter or its messaging tool. The image decoder's helper is the window's
// crate's (`warte_core::decode`).
pub use acp::{ADAPTER_FLAG, TOOL_FLAG, run_adapter, run_tool};
pub use daemon::{Line, Options, run, run_within};
// A window watches its own machine's `config.toml` as wartend watches its own.
pub use files::watch_file;
#[cfg(windows)]
pub use running::{Error as RunningError, Running, hold as hold_running_mutex};
