//! Process info on Linux, read from `/proc`.

use std::path::{Path, PathBuf};

use super::{Stat, is_claudes};

pub fn stat(pid: u32) -> Option<Stat> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command (field 2) may hold spaces and ends in `)`; field 4 is the parent, field 22
    // the start time.
    let (_, fields) = stat.rsplit_once(')')?;
    let mut fields = fields.split_whitespace();
    let parent = fields.nth(1)?.parse().ok()?;
    let started = fields.nth(17)?.to_owned();
    Some(Stat { parent, started })
}

/// Returns the executable path of process `pid`, as `/proc` knows it.
pub fn program(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

/// Returns which machine and pid namespace this process is in, as Claude Code writes it:
/// `linux:<boot id>:pid:[<namespace>]`.
pub fn pid_domain() -> Option<String> {
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let namespace = std::fs::read_link("/proc/self/ns/pid").ok()?;
    Some(format!(
        "linux:{}:{}",
        boot.trim().replace('-', ""),
        namespace.to_string_lossy()
    ))
}

/// The processes that run at one moment, to ask about many at the cost of one look. Linux
/// answers for each process from `/proc` as it is asked.
#[derive(Debug)]
pub struct Running;

impl Running {
    /// Looks at processes `pids`; Linux reads each as it is asked about.
    ///
    /// # Errors
    ///
    /// None on Linux.
    pub fn of(_pids: &[u32]) -> Result<Self, std::convert::Infallible> {
        Ok(Self)
    }

    /// Returns whether process `pid` runs and is the one that started at `started`.
    pub fn is(&self, pid: u32, started: &str) -> bool {
        stat(pid).is_some_and(|stat| stat.started == started)
    }
}

/// Returns whether process `pid` runs Claude Code: the native `claude`, or Node running the
/// npm package.
pub fn runs_claude(pid: u32) -> bool {
    let named = std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .is_ok_and(|command| command.trim_end() == "claude");
    named
        || std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|cmdline| {
            cmdline
                .split(|&byte| byte == 0)
                .take(2)
                .map(|argument| Path::new(std::str::from_utf8(argument).unwrap_or("")))
                .any(is_claudes)
        })
}

#[cfg(test)]
mod tests {
    use super::super::is_running;
    use super::*;

    #[test]
    fn this_process_reads_back() {
        let own = stat(std::process::id()).expect("our own stat");
        assert!(is_running(std::process::id(), &own.started));
        assert!(!is_running(std::process::id(), "0"));
        assert!(!runs_claude(std::process::id()));
    }
}
