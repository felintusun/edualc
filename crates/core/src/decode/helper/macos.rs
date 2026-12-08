//! Image decoder helper confinement on macOS via `sandbox-exec`.

use std::os::fd::AsRawFd;
use std::path::Path;

use rustix::fs::{Mode, OFlags};
use rustix::process::{Resource, Rlimit};

use super::{Error, Job, PATIENCE};

/// Where the helper lists the descriptors it holds.
const OPEN_DESCRIPTORS: &str = "/dev/fd";

/// What starts a program in a sandbox: part of macOS, at this place on every Mac.
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// A file every Mac has, which the sandbox keeps out of reach: the helper won't go on if it can
/// read it.
const OUT_OF_REACH: &str = "/etc/hosts";

#[derive(Debug, thiserror::Error)]
pub(super) enum ConfineError {
    #[error("{0}")]
    System(#[from] rustix::io::Errno),
    #[error("descriptor {fd} is open")]
    Inherited { fd: i32 },
    #[error("the helper isn't running inside its sandbox")]
    Unconfined,
}

/// Builds the command for the helper: this program, started inside `sandbox-exec`.
pub(super) fn command(job: Job) -> Result<tokio::process::Command, Error> {
    let exe = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(Error::Start)?;
    let mut command = sandboxed(&exe).map_err(Error::Start)?;
    command.arg(job.as_ref()).env_clear();
    Ok(tokio::process::Command::from(command))
}

/// `program` started in the sandbox, its own arguments still to come.
fn sandboxed(program: &Path) -> std::io::Result<std::process::Command> {
    let mut command = std::process::Command::new(SANDBOX_EXEC);
    command.arg("-p").arg(profile(program)?).arg(program);
    Ok(command)
}

fn profile(program: &Path) -> std::io::Result<String> {
    let program = program
        .to_str()
        .filter(|path| !path.contains(['"', '\\']))
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("{} can't be named in a sandbox profile", program.display()),
            )
        })?;
    Ok(format!(
        r#"(version 1)
(deny default)
(allow process-exec (literal "{program}"))
(allow file-read-metadata)
(allow file-read*
    (literal "/")
    (literal "{program}")
    (subpath "/usr/lib")
    (subpath "/System")
    (subpath "/private/var/db/dyld")
    (subpath "{OPEN_DESCRIPTORS}"))
(allow sysctl-read (sysctl-name "hw.pagesize" "hw.pagesize_compat"))"#
    ))
}

/// Checks the helper is in its sandbox and holds nothing but its standard streams, then bounds
/// it. macOS refuses a bound on memory (`RLIMIT_AS`, `RLIMIT_DATA`), so what bounds it there is
/// the decoder's own limit on what it allocates, and the time it is given before it is killed.
pub(super) fn confine() -> Result<(), ConfineError> {
    if std::fs::File::open(OUT_OF_REACH).is_ok() {
        return Err(ConfineError::Unconfined);
    }
    only_standard_streams()?;
    let seconds = PATIENCE.as_secs();
    for (resource, limit) in [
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
    Ok(())
}

fn only_standard_streams() -> Result<(), ConfineError> {
    let listing = rustix::fs::open(
        OPEN_DESCRIPTORS,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let own = listing.as_raw_fd();
    for entry in rustix::fs::Dir::new(listing)? {
        let entry = entry?;
        let Ok(fd) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if fd > 2 && fd != own {
            return Err(ConfineError::Inherited { fd });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;

    use super::*;

    #[test]
    fn a_sandboxed_helper_reaches_no_file() {
        const CHILD: &str = "EDUALC_CONFINED_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let confined = confine().inspect_err(|error| eprintln!("{error}")).is_ok();
            let home = std::env::var_os("HOME").unwrap_or_default();
            let opened =
                std::fs::read_dir(home).is_ok() || std::fs::File::open("/etc/passwd").is_ok();
            std::process::exit(match (confined, opened) {
                (true, false) => 0,
                (false, _) => 3,
                (true, true) => 4,
            });
        }
        let test = std::env::current_exe().expect("this test");
        let args = [
            "--exact",
            "decode::helper::macos::tests::a_sandboxed_helper_reaches_no_file",
            "--test-threads=1",
        ];
        let run = |in_sandbox: bool| {
            let mut command = if in_sandbox {
                sandboxed(&test.canonicalize().expect("a path")).expect("a profile")
            } else {
                std::process::Command::new(&test)
            };
            command
                .args(args)
                .env(CHILD, "1")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("ran")
                .code()
        };
        assert_eq!(run(true), Some(0), "sandboxed");
        assert_eq!(run(false), Some(3), "started without the sandbox");
    }
}
