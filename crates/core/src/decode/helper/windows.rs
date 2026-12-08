//! Image decoder helper on Windows: a separate process without OS sandboxing yet.

use super::{Error, Job};

#[derive(Debug, thiserror::Error)]
#[error("no confinement error")]
pub(super) enum ConfineError {}

/// Builds the command for the helper on Windows, keeping `SystemRoot` and suppressing any
/// console window.
pub(super) fn command(job: Job) -> Result<tokio::process::Command, Error> {
    let program = std::env::current_exe().map_err(Error::Start)?;
    let mut command = tokio::process::Command::new(program);
    command.arg(job.as_ref()).env_clear();
    // Windows loads parts of itself from where `SystemRoot` says, some of them as a process
    // starts.
    if let Some(root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    // `CREATE_NO_WINDOW`: started from edualcd, a console program, it opens no console window.
    command.creation_flags(0x0800_0000);
    Ok(command)
}

/// TODO: on Windows the helper isn't confined: a restricted token or an AppContainer would
/// do what Landlock and seccomp do on Linux. Until then, a crafted image that gets past the
/// image crate runs as you, in a process of its own.
pub(super) fn confine() -> Result<(), ConfineError> {
    Ok(())
}
