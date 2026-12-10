//! Process confinement for local speech inference: read-only access to the model directory alone,
//! no writes, and no network.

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
    #[error("couldn't open model folder for Landlock: {0}")]
    PathFd(#[from] landlock::PathFdError),
}

/// Confines this process so it can only read files under `model_dir`, cannot write anywhere,
/// and cannot open network sockets.
#[cfg(target_os = "linux")]
pub(crate) fn confine_to_model_dir(model_dir: &Path) -> Result<(), Error> {
    use landlock::{
        ABI, Access, AccessFs, AccessNet, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset,
        RulesetAttr, RulesetCreatedAttr, Scope,
    };
    use rustix::process::{DumpableBehavior, Resource, Rlimit};

    const ABI_KNOWN: ABI = ABI::V9;

    rustix::process::set_dumpable_behavior(DumpableBehavior::NotDumpable)?;
    let read_only = AccessFs::from_read(ABI_KNOWN);
    let fd = PathFd::new(model_dir)?;
    Ruleset::default()
        .set_compatibility(CompatLevel::BestEffort)
        .handle_access(AccessFs::from_all(ABI_KNOWN))?
        .handle_access(AccessNet::BindTcp | AccessNet::ConnectTcp)?
        .scope(Scope::AbstractUnixSocket | Scope::Signal)?
        .create()?
        .add_rule(PathBeneath::new(fd, read_only))?
        .restrict_self()?;

    rustix::process::setrlimit(
        Resource::Core,
        Rlimit {
            current: Some(0),
            maximum: Some(0),
        },
    )?;
    Ok(())
}

/// Non-Linux platforms run without Landlock confinement.
#[cfg(not(target_os = "linux"))]
pub(crate) fn confine_to_model_dir(_model_dir: &Path) -> Result<(), Error> {
    Ok(())
}
