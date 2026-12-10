//! Image decoder helper confinement on Linux: Landlock, rlimits, descriptor check, and seccomp.

use std::collections::BTreeMap;
use std::os::fd::AsRawFd;
use std::path::PathBuf;

use landlock::{
    ABI, Access, AccessFs, AccessNet, CompatLevel, Compatible, Ruleset, RulesetAttr, Scope,
};
use rustix::fs::{Mode, OFlags};
use rustix::process::{DumpableBehavior, Resource, Rlimit};
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule,
};

use super::{Error, Job, PATIENCE};

/// The newest Landlock this helper knows.
const ABI_KNOWN: ABI = ABI::V9;

/// The helper's address space: decoding's allocations and the program around them.
const MAX_ADDRESS_SPACE_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub(super) enum ConfineError {
    #[error("{0}")]
    System(#[from] rustix::io::Errno),
    #[error("descriptor {fd} is open ({target})")]
    Inherited { fd: i32, target: String },
    #[error("{0}")]
    Landlock(#[from] landlock::RulesetError),
    #[error("{0}")]
    Seccomp(#[from] seccompiler::Error),
    #[error("{0}")]
    SeccompBackend(#[from] seccompiler::BackendError),
}

/// Builds the command for the helper: `/proc/self/exe`, which still names this binary once a
/// new build replaced it on disk.
pub(super) fn command(job: Job) -> Result<tokio::process::Command, Error> {
    let mut command = tokio::process::Command::new(PathBuf::from("/proc/self/exe"));
    command.arg(job.as_ref()).env_clear();
    Ok(command)
}

/// Confines the helper, in an order where nothing set up later needs what was taken away
/// earlier: closed to other processes; holding nothing but its standard streams; no file,
/// socket or signal (Landlock); bounded (rlimits); and last only the system calls decoding
/// makes, with no memory made executable (seccomp).
pub(super) fn confine() -> Result<(), ConfineError> {
    rustix::process::set_dumpable_behavior(DumpableBehavior::NotDumpable)?;
    only_standard_streams()?;
    let status = Ruleset::default()
        .set_compatibility(CompatLevel::BestEffort)
        .handle_access(AccessFs::from_all(ABI_KNOWN))?
        .handle_access(AccessNet::BindTcp | AccessNet::ConnectTcp)?
        .scope(Scope::AbstractUnixSocket | Scope::Signal)?
        .create()?
        .restrict_self()?;
    if matches!(status.ruleset, landlock::RulesetStatus::NotEnforced) {
        // Older kernels without Landlock still enforce seccomp, rlimits, and empty fds below.
        tracing::debug!("Landlock not enforced on this kernel; relying on seccomp and rlimits");
    }
    let seconds = PATIENCE.as_secs();
    for (resource, limit) in [
        (Resource::As, MAX_ADDRESS_SPACE_BYTES),
        (Resource::Cpu, seconds),
        (Resource::Fsize, 0),
        (Resource::Core, 0),
        (Resource::Nofile, 3),
    ] {
        rustix::process::setrlimit(
            resource,
            Rlimit {
                current: Some(limit),
                maximum: Some(limit),
            },
        )?;
    }
    seccompiler::apply_filter(&filter()?)?;
    Ok(())
}

/// Refuses to go on with any descriptor but the standard streams: one inherited by mistake
/// could reach what the rest of the confinement keeps away.
fn only_standard_streams() -> Result<(), ConfineError> {
    let listing = rustix::fs::open(
        "/proc/self/fd",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let own = listing.as_raw_fd();
    // Owned by the listing, which opens no descriptor of its own.
    for entry in rustix::fs::Dir::new(listing)? {
        let entry = entry?;
        let Ok(fd) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if fd > 2 && fd != own {
            let target = std::fs::read_link(format!("/proc/self/fd/{fd}"))
                .map_or_else(|error| error.to_string(), |path| path.display().to_string());
            return Err(ConfineError::Inherited { fd, target });
        }
    }
    Ok(())
}

/// Builds the filter of the system calls the helper makes once confined: reading its input,
/// writing its answer, memory (never executable), and ending. Any other kills it.
fn filter() -> Result<BpfProgram, ConfineError> {
    let on_fd = |fd: u64| -> Result<SeccompRule, ConfineError> {
        Ok(SeccompRule::new(vec![SeccompCondition::new(
            0,
            SeccompCmpArgLen::Dword,
            SeccompCmpOp::Eq,
            fd,
        )?])?)
    };
    let not_executable = || -> Result<SeccompRule, ConfineError> {
        let exec = u64::from(libc::PROT_EXEC.unsigned_abs());
        Ok(SeccompRule::new(vec![SeccompCondition::new(
            2,
            SeccompCmpArgLen::Dword,
            SeccompCmpOp::MaskedEq(exec),
            0,
        )?])?)
    };
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();
    rules.insert(libc::SYS_read, vec![on_fd(0)?]);
    rules.insert(libc::SYS_write, vec![on_fd(1)?, on_fd(2)?]);
    rules.insert(libc::SYS_mmap, vec![not_executable()?]);
    rules.insert(libc::SYS_mprotect, vec![not_executable()?]);
    for always in [
        libc::SYS_munmap,
        libc::SYS_mremap,
        libc::SYS_brk,
        libc::SYS_madvise,
        libc::SYS_futex,
        libc::SYS_rt_sigreturn,
        libc::SYS_rt_sigprocmask,
        libc::SYS_sigaltstack,
        libc::SYS_getrandom,
        libc::SYS_exit,
        libc::SYS_exit_group,
    ] {
        rules.insert(always, Vec::new());
    }
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::KillProcess,
        SeccompAction::Allow,
        std::env::consts::ARCH.try_into()?,
    )?;
    Ok(filter.try_into()?)
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;

    use super::*;

    #[test]
    fn a_confined_helper_is_killed_reaching_for_a_file() {
        use std::os::unix::process::ExitStatusExt;
        const CHILD: &str = "EDUALC_CONFINED_CHILD";
        if std::env::var_os(CHILD).is_some() {
            confine().expect("confined");
            let opened = std::fs::File::open("/etc/hostname");
            // Still here: the parent sees an exit, not the kill it waits for.
            std::process::exit(if opened.is_ok() { 3 } else { 4 });
        }
        let status = std::process::Command::new(std::env::current_exe().expect("this test"))
            .args([
                "--exact",
                "decode::helper::linux::tests::a_confined_helper_is_killed_reaching_for_a_file",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("ran");
        assert_eq!(status.signal(), Some(libc::SIGSYS), "{status}");
    }
}
