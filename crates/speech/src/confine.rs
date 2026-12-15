//! Process confinement for local speech inference: read-only access to the model directory alone
//! (no execute, no writes), rlimits, and a seccomp filter blocking sockets, networking, and exec.

use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[cfg(target_os = "linux")]
    #[error("system confinement failed: {0}")]
    System(#[from] rustix::io::Errno),
    #[cfg(target_os = "linux")]
    #[error("Landlock failed: {0}")]
    Landlock(#[from] landlock::RulesetError),
    #[cfg(target_os = "linux")]
    #[error("Landlock confinement is not enforced by this kernel")]
    NotEnforced,
    #[cfg(target_os = "linux")]
    #[error("couldn't open model folder for Landlock: {0}")]
    PathFd(#[from] landlock::PathFdError),
    #[cfg(target_os = "linux")]
    #[error("seccomp filter build failed: {0}")]
    Seccomp(#[from] seccompiler::Error),
    #[cfg(target_os = "linux")]
    #[error("seccomp filter install failed: {0}")]
    SeccompBackend(#[from] seccompiler::BackendError),
    #[cfg(target_os = "linux")]
    #[error("seccomp confinement isn't supported on this architecture")]
    UnsupportedArch,
}

/// Confines this process so it can only read files under `model_dir` (never execute or write),
/// cannot open sockets or network connections (TCP, UDP, or Unix domain), and cannot `execve`.
#[cfg(target_os = "linux")]
pub(crate) fn confine_to_model_dir(model_dir: &Path) -> Result<(), Error> {
    use landlock::{
        ABI, Access, AccessFs, AccessNet, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset,
        RulesetAttr, RulesetCreatedAttr, RulesetStatus, Scope,
    };
    use rustix::process::{DumpableBehavior, Resource, Rlimit};

    const ABI_KNOWN: ABI = ABI::V9;
    /// Cap address space at 4 GiB — ample for Whisper-small + Kokoro-82M while preventing OOM abuse.
    const MAX_ADDRESS_SPACE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

    rustix::process::set_dumpable_behavior(DumpableBehavior::NotDumpable)?;

    // Read-only without `AccessFs::Execute` so nothing inside `model_dir` can be executed.
    let read_only = AccessFs::ReadFile | AccessFs::ReadDir;
    let fd = PathFd::new(model_dir)?;
    let status = Ruleset::default()
        .set_compatibility(CompatLevel::BestEffort)
        .handle_access(AccessFs::from_all(ABI_KNOWN))?
        .handle_access(AccessNet::BindTcp | AccessNet::ConnectTcp)?
        .scope(Scope::AbstractUnixSocket | Scope::Signal)?
        .create()?
        .add_rule(PathBeneath::new(fd, read_only))?
        .restrict_self()?;
    if status.ruleset == RulesetStatus::NotEnforced {
        return Err(Error::NotEnforced);
    }

    for (resource, limit) in [(Resource::Core, 0), (Resource::As, MAX_ADDRESS_SPACE_BYTES)] {
        rustix::process::setrlimit(
            resource,
            Rlimit {
                current: Some(limit),
                maximum: Some(limit),
            },
        )?;
    }

    seccompiler::apply_filter(&network_and_exec_denylist()?)?;
    Ok(())
}

/// Builds a seccomp BPF denylist blocking socket/network creation (including Unix domain sockets
/// to D-Bus or `wartend.sock` and UDP), `execve`/`execveat`, `memfd_create`, `ptrace`, and
/// `io_uring_setup`, while permitting Candle's thread pool and stdio.
#[cfg(target_os = "linux")]
fn network_and_exec_denylist() -> Result<seccompiler::BpfProgram, Error> {
    use std::collections::BTreeMap;

    use seccompiler::{SeccompAction, SeccompFilter, TargetArch};

    let arch = if cfg!(target_arch = "x86_64") {
        TargetArch::x86_64
    } else if cfg!(target_arch = "aarch64") {
        TargetArch::aarch64
    } else {
        return Err(Error::UnsupportedArch);
    };

    let denied: &[i64] = &[
        libc::SYS_socket,
        libc::SYS_socketpair,
        libc::SYS_connect,
        libc::SYS_bind,
        libc::SYS_listen,
        libc::SYS_accept,
        libc::SYS_accept4,
        libc::SYS_sendto,
        libc::SYS_recvfrom,
        libc::SYS_sendmsg,
        libc::SYS_recvmsg,
        libc::SYS_execve,
        libc::SYS_execveat,
        libc::SYS_ptrace,
        libc::SYS_memfd_create,
        libc::SYS_io_uring_setup,
    ];

    let mut rules = BTreeMap::new();
    for &nr in denied {
        rules.insert(nr, Vec::new());
    }

    let eperm = u32::try_from(libc::EPERM).unwrap_or(1);
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(eperm),
        arch,
    )?;
    Ok(filter.try_into()?)
}

/// Non-Linux platforms run without Landlock confinement.
#[cfg(not(target_os = "linux"))]
pub(crate) fn confine_to_model_dir(_model_dir: &Path) -> Result<(), Error> {
    Ok(())
}
