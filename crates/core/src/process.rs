//! What the system says about a process: who started it, when, and what it runs.

#[cfg(not(any(windows, target_os = "macos")))]
mod linux;
#[cfg(any(windows, target_os = "macos"))]
mod sysinfo;
#[cfg(windows)]
mod windows;

use std::path::Path;

#[cfg(not(any(windows, target_os = "macos")))]
pub use linux::*;
#[cfg(any(windows, target_os = "macos"))]
pub use sysinfo::*;
#[cfg(windows)]
pub use windows::pid_domain;

/// From `/proc/<pid>/stat`, or the OS's view of the process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stat {
    pub parent: u32,
    /// With the pid, it names one process, as pids are reused, written as Claude Code writes
    /// `procStart`: on Linux the ticks after boot; on Windows the 100 ns ticks from 1601; on
    /// macOS `ps -o lstart` in UTC.
    pub started: String,
}

/// Returns whether process `pid` runs and is the one that started at `started`.
pub fn is_running(pid: u32, started: &str) -> bool {
    Running::of(&[pid]).is_ok_and(|running| running.is(pid, started))
}

/// Returns whether a program or script on a command line is Claude Code's.
fn is_claudes(argument: &Path) -> bool {
    argument
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("claude"))
        || argument
            .components()
            .any(|part| part.as_os_str() == "claude-code" || part.as_os_str() == "claude")
}
