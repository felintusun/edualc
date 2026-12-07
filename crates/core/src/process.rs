//! What the system says about a process: who started it, when, and what it runs. `/proc` on
//! Linux; on Windows, what `sysinfo` asks Windows.

use std::path::Path;

/// From `/proc/<pid>/stat`, or Windows' view of the process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stat {
    pub parent: u32,
    /// With the pid, it names one process, as pids are reused. On Linux the ticks after boot;
    /// on Windows the seconds since the Unix epoch.
    pub started: String,
}

#[cfg(not(windows))]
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

/// Returns whether process `pid` runs and is the one that started at `started`.
pub fn is_running(pid: u32, started: &str) -> bool {
    Running::of(&[pid]).is(pid, started)
}

/// The processes that run at one moment, to ask about many at the cost of one look. Linux
/// answers for each process from `/proc` as it is asked.
#[cfg(not(windows))]
#[derive(Debug)]
pub struct Running;

#[cfg(not(windows))]
impl Running {
    pub fn of(_pids: &[u32]) -> Self {
        Self
    }

    /// Returns whether process `pid` runs and is the one that started at `started`.
    pub fn is(&self, pid: u32, started: &str) -> bool {
        stat(pid).is_some_and(|stat| stat.started == started)
    }
}

/// Returns whether process `pid` runs Claude Code: the native `claude`, or Node running the
/// npm package.
#[cfg(not(windows))]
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

/// Returns whether a program or script on a command line is Claude Code's.
fn is_claudes(argument: &Path) -> bool {
    argument
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("claude"))
        || argument
            .components()
            .any(|part| part.as_os_str() == "claude-code" || part.as_os_str() == "claude")
}

/// Asks Windows about process `pid` alone: what `asked` names, and its start and parent.
#[cfg(windows)]
fn process<Answer>(
    pid: u32,
    asked: sysinfo::ProcessRefreshKind,
    answer: impl FnOnce(&sysinfo::Process) -> Answer,
) -> Option<Answer> {
    use sysinfo::{ProcessesToUpdate, System};
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), false, asked);
    system.process(pid).map(answer)
}

/// Its program and command line.
#[cfg(windows)]
fn program_and_command() -> sysinfo::ProcessRefreshKind {
    use sysinfo::{ProcessRefreshKind, UpdateKind};
    ProcessRefreshKind::nothing()
        .with_exe(UpdateKind::OnlyIfNotSet)
        .with_cmd(UpdateKind::OnlyIfNotSet)
}

/// Who runs process `pid`, and its program, as Windows tells them.
#[cfg(windows)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    /// The user's security identifier.
    pub user: sysinfo::Uid,
    pub program: Option<std::path::PathBuf>,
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

#[cfg(windows)]
pub fn stat(pid: u32) -> Option<Stat> {
    process(pid, program_and_command(), |process| {
        Some(Stat {
            parent: process.parent()?.as_u32(),
            started: process.start_time().to_string(),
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
#[cfg(windows)]
#[derive(Debug)]
pub struct Running {
    system: sysinfo::System,
}

#[cfg(windows)]
impl Running {
    /// Looks at processes `pids`, for their start times alone.
    pub fn of(pids: &[u32]) -> Self {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
        let pids: Vec<sysinfo::Pid> = pids.iter().copied().map(sysinfo::Pid::from_u32).collect();
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            false,
            ProcessRefreshKind::nothing(),
        );
        Self { system }
    }

    /// Returns whether process `pid` runs and is the one that started at `started`: as Claude
    /// Code 2.1.329 writes it on Windows (`procStart`), the process's creation time in 100 ns
    /// ticks from 1601. Windows is asked to the second, so a pid taken again within the same
    /// second passes. A process left out of [`Running::of`] doesn't run here.
    pub fn is(&self, pid: u32, started: &str) -> bool {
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
}

/// Returns whether process `pid` runs Claude Code: the native `claude.exe`, or Node running the
/// npm package.
#[cfg(windows)]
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
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn this_process_reads_back() {
        let own = stat(std::process::id()).expect("our own stat");
        assert!(is_running(std::process::id(), &own.started));
        assert!(!is_running(std::process::id(), "0"));
        assert!(!runs_claude(std::process::id()));
    }

    #[cfg(windows)]
    #[test]
    fn this_process_reads_back() {
        let own = stat(std::process::id()).expect("our own stat");
        let started_secs: u64 = own.started.parse().expect("seconds");
        // As Claude Code writes it: ticks from 1601, here half a second into that second.
        let ticks =
            (started_secs * TICKS_PER_SECOND + UNIX_EPOCH_TICKS + TICKS_PER_SECOND / 2).to_string();
        assert!(is_running(std::process::id(), &ticks));
        let a_second_later = (started_secs + 1) * TICKS_PER_SECOND + UNIX_EPOCH_TICKS;
        assert!(!is_running(std::process::id(), &a_second_later.to_string()));
        assert!(!is_running(std::process::id(), "0"));
        assert!(!runs_claude(std::process::id()));
    }

    #[cfg(windows)]
    #[test]
    fn one_look_answers_for_each_process_asked_about() {
        let own_pid = std::process::id();
        let own = stat(own_pid).expect("our own stat");
        let parent = stat(own.parent).expect("our parent's stat");
        // As Claude Code writes a start: ticks from 1601.
        let ticks = |stat: &Stat| {
            let secs: u64 = stat.started.parse().expect("seconds");
            (secs * TICKS_PER_SECOND + UNIX_EPOCH_TICKS).to_string()
        };
        let running = Running::of(&[own_pid, own.parent]);
        assert!(running.is(own_pid, &ticks(&own)));
        assert!(running.is(own.parent, &ticks(&parent)));
        assert!(
            !Running::of(&[own.parent]).is(own_pid, &ticks(&own)),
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
            own.program,
            Some(std::env::current_exe().expect("our program"))
        );
    }

    #[test]
    fn claudes_programs_are_told_apart() {
        assert!(is_claudes(Path::new("claude")));
        assert!(is_claudes(Path::new(
            "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js"
        )));
        assert!(!is_claudes(Path::new("/usr/bin/node")));
    }
}
