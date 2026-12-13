//! Process info on Windows and macOS, via `sysinfo`.

use std::path::{Path, PathBuf};

use super::{Stat, is_claudes};

/// Asks the OS about process `pid` alone: what `asked` names, and its start and parent.
fn process<Answer>(
    pid: u32,
    asked: sysinfo::ProcessRefreshKind,
    answer: impl FnOnce(&sysinfo::Process) -> Answer,
) -> Option<Answer> {
    use sysinfo::{ProcessesToUpdate, System};
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = System::new().ok()?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), false, asked);
    system.process(pid).map(answer)
}

/// Its program and command line.
fn program_and_command() -> sysinfo::ProcessRefreshKind {
    use sysinfo::{ProcessRefreshKind, UpdateKind};
    ProcessRefreshKind::nothing()
        .with_exe(UpdateKind::OnlyIfNotSet)
        .with_cmd(UpdateKind::OnlyIfNotSet)
}

/// Who runs process `pid`, and its program, as the OS tells them.
#[cfg(windows)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    /// The user's security identifier.
    pub user: sysinfo::Uid,
    pub program: Option<PathBuf>,
}

/// Returns who runs process `pid`; `None` where Windows doesn't say, as for another user's
/// process it won't open.
#[cfg(windows)]
pub fn owner(pid: u32) -> Option<Owner> {
    use sysinfo::{ProcessRefreshKind, UpdateKind};
    let asked = ProcessRefreshKind::nothing()
        .with_user(UpdateKind::OnlyIfNotSet)
        .with_exe(UpdateKind::OnlyIfNotSet);
    process(pid, asked, |process| {
        Some(Owner {
            user: process.user_id()?.clone(),
            program: process.exe().map(Path::to_path_buf),
        })
    })
    .flatten()
}

/// Returns the executable path of process `pid`.
pub fn program(pid: u32) -> Option<PathBuf> {
    use sysinfo::{ProcessRefreshKind, UpdateKind};
    let asked = ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet);
    process(pid, asked, |process| process.exe().map(Path::to_path_buf)).flatten()
}

/// Returns which system this process is in, as Claude Code writes it on macOS: `darwin`.
#[cfg(target_os = "macos")]
pub fn pid_domain() -> Option<String> {
    Some("darwin".to_owned())
}

/// Formats a start time as Claude Code writes `procStart` on macOS: `ps -o lstart` in UTC
/// (`"Sun Sep  9 01:46:40 2001"`).
#[cfg(target_os = "macos")]
fn lstart(secs: u64) -> Option<String> {
    let secs = i64::try_from(secs).ok()?;
    let started = jiff::Timestamp::from_second(secs).ok()?;
    Some(started.strftime("%a %b %e %H:%M:%S %Y").to_string())
}

pub fn stat(pid: u32) -> Option<Stat> {
    process(pid, program_and_command(), |process| {
        #[cfg(target_os = "macos")]
        let started = lstart(process.start_time())?;
        #[cfg(windows)]
        let started = super::windows::creation_ticks(pid)?.to_string();
        Some(Stat {
            parent: process.parent()?.as_u32(),
            started,
        })
    })
    .flatten()
}

/// The 100 ns ticks from 1601, where Windows counts time from, to 1970.
#[cfg(windows)]
const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
#[cfg(windows)]
const TICKS_PER_SECOND: u64 = 10_000_000;

/// The processes that run at one moment, to ask about many at the cost of one look: Windows
/// lists every process each time it is asked about any (about 20 ms with 300 running).
#[derive(Debug)]
pub struct Running {
    system: sysinfo::System,
}

impl Running {
    /// Looks at processes `pids`, for their start times alone.
    ///
    /// # Errors
    ///
    /// Where `sysinfo` can't look at processes on this system.
    pub fn of(pids: &[u32]) -> Result<Self, sysinfo::Error> {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
        let pids: Vec<sysinfo::Pid> = pids.iter().copied().map(sysinfo::Pid::from_u32).collect();
        let mut system = System::new()?;
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            false,
            ProcessRefreshKind::nothing(),
        );
        Ok(Self { system })
    }

    /// Returns whether process `pid` runs and is the one that started at `started`.
    #[cfg(windows)]
    pub fn is(&self, pid: u32, started: &str) -> bool {
        // As Claude Code 2.1.329 writes it on Windows (`procStart`), the process's creation time
        // in 100 ns ticks from 1601.
        let Some(started_secs) = started
            .parse::<u64>()
            .ok()
            .and_then(|ticks| ticks.checked_sub(UNIX_EPOCH_TICKS))
            .map(|ticks| ticks / TICKS_PER_SECOND)
        else {
            return false;
        };
        self.system
            .process(sysinfo::Pid::from_u32(pid))
            .is_some_and(|process| process.start_time() == started_secs)
    }

    /// Returns whether process `pid` runs and is the one that started at `started`.
    #[cfg(target_os = "macos")]
    pub fn is(&self, pid: u32, started: &str) -> bool {
        let Some(process) = self.system.process(sysinfo::Pid::from_u32(pid)) else {
            return false;
        };
        lstart(process.start_time()).is_some_and(|actual| actual == started)
    }
}

/// Returns whether process `pid` runs Claude Code: the native `claude`, or Node running the
/// npm package.
pub fn runs_claude(pid: u32) -> bool {
    process(pid, program_and_command(), |process| {
        process.exe().is_some_and(is_claudes)
            || process
                .cmd()
                .iter()
                .take(2)
                .any(|argument| is_claudes(Path::new(argument)))
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::super::is_running;
    use super::*;

    #[cfg(windows)]
    #[test]
    fn this_process_reads_back() {
        let own = stat(std::process::id()).expect("our own stat");
        // sysinfo's own view of the start, in whole seconds, agrees with the exact ticks.
        assert!(is_running(std::process::id(), &own.started));
        let ticks: u64 = own.started.parse().expect("ticks");
        let a_second_later = ticks + TICKS_PER_SECOND;
        assert!(!is_running(std::process::id(), &a_second_later.to_string()));
        assert!(!is_running(std::process::id(), "0"));
        assert!(!runs_claude(std::process::id()));
    }

    /// Checked against what `hostname` says, a program of Windows' own.
    #[cfg(windows)]
    #[test]
    fn the_pid_domain_names_this_machine() {
        let hostname = std::process::Command::new("hostname")
            .output()
            .expect("hostname runs");
        let host = String::from_utf8(hostname.stdout).expect("text");
        assert_eq!(
            super::super::pid_domain(),
            Some(format!("win32:{}", host.trim().to_lowercase()))
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn this_process_reads_back() {
        let own = stat(std::process::id()).expect("our own stat");
        assert!(is_running(std::process::id(), &own.started));
        assert!(!is_running(std::process::id(), "0"));
        assert!(!runs_claude(std::process::id()));
    }

    #[cfg(windows)]
    #[test]
    fn one_look_answers_for_each_process_asked_about() {
        let own_pid = std::process::id();
        let own = stat(own_pid).expect("our own stat");
        let parent = stat(own.parent).expect("our parent's stat");
        let running = Running::of(&[own_pid, own.parent]).expect("Windows lets us look");
        assert!(running.is(own_pid, &own.started));
        assert!(running.is(own.parent, &parent.started));
        assert!(
            !Running::of(&[own.parent])
                .expect("Windows lets us look")
                .is(own_pid, &own.started),
            "not asked about"
        );
    }

    /// Checked against what `whoami` says, a program of Windows' own.
    #[cfg(windows)]
    #[test]
    fn this_process_is_the_users_who_runs_it() {
        let own = owner(std::process::id()).expect("our own owner");
        let whoami = std::process::Command::new("whoami")
            .arg("/user")
            .arg("/fo")
            .arg("csv")
            .arg("/nh")
            .output()
            .expect("whoami runs");
        let line = String::from_utf8(whoami.stdout).expect("text");
        assert!(
            line.trim_end().ends_with(&format!("\"{}\"", *own.user)),
            "{line} names {}",
            *own.user
        );
        assert_eq!(
            own.program
                .as_deref()
                .and_then(|path| std::fs::canonicalize(path).ok()),
            std::env::current_exe()
                .ok()
                .and_then(|path| std::fs::canonicalize(path).ok())
        );
    }
}
