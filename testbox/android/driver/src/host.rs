//! The host's side of `just android-testbox`: an edualcd of its own, in a scratch folder, a join
//! code from it, testbox/android's image built and run against it, and what edualcd's log says
//! joined.

use std::io::{BufRead as _, BufReader};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const IMAGE: &str = "edualc-testbox-android";
/// What edualcd logs once its socket takes windows, and `edualcd --pair` reaches it.
const TAKING: &str = "taking windows";
const LISTEN_PATIENCE: Duration = Duration::from_secs(60);
/// What edualcd logs as a device joins, before its id and name (`net::devices`).
const JOINED: &str = "a device joined device=";
/// The name the app joins as (`DeviceName::of_this_machine` on Android).
const JOINED_AS: &str = "Android";

/// Why the host's side failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("couldn't make the scratch folder {path}: {source}")]
    Scratch {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("no free port on the loopback: {0}")]
    NoPort(#[source] std::io::Error),
    #[error("couldn't run {program}: {source}")]
    Run {
        program: Program,
        #[source]
        source: std::io::Error,
    },
    #[error("{0} failed")]
    Failed(Program),
    #[error("edualcd didn't take windows within {0:?}")]
    NotListening(Duration),
    #[error("edualcd logged {0:?} as joined, not one device named {JOINED_AS:?}")]
    Joined(Vec<String>),
}

/// What the host's side runs.
#[derive(Debug, Clone, Copy)]
pub enum Program {
    Edualcd,
    EdualcdPair,
    PodmanBuild,
    PodmanRun,
}

impl std::fmt::Display for Program {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Edualcd => "edualcd",
            Self::EdualcdPair => "edualcd --pair",
            Self::PodmanBuild => "podman build",
            Self::PodmanRun => "podman run",
        })
    }
}

/// Starts an edualcd of its own, builds and runs the image against it, and checks that one
/// device joined, as the app.
///
/// # Errors
///
/// Fails if any of it fails, or another than the app joined.
pub fn run() -> Result<(), Error> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let scratch = Scratch::make()?;
    eprintln!(
        "testbox-android: edualcd's folders are in {}",
        scratch.0.display()
    );
    let edualcd = Edualcd::start(&root, scratch)?;
    let address = edualcd.pair()?;

    let built = Command::new("podman")
        .args([
            "build",
            "-t",
            IMAGE,
            "-f",
            "testbox/android/Containerfile",
            ".",
        ])
        .current_dir(&root)
        .status()
        .map_err(|source| Error::Run {
            program: Program::PodmanBuild,
            source,
        })?;
    if !built.success() {
        return Err(Error::Failed(Program::PodmanBuild));
    }
    // The address goes in by the environment, not the command line, which others may read.
    let ran = Command::new("podman")
        // A network of its own, so that adb, the emulator and the app's devtools socket listen
        // there alone; the container's loopback port of edualcd's reaches the host's.
        .args(["run", "--rm", "--device", "/dev/kvm"])
        .args(["--network", &format!("pasta:-T,{}", edualcd.port)])
        .args(["-e", "EDUALC_JOIN", IMAGE])
        .env("EDUALC_JOIN", &address)
        .status()
        .map_err(|source| Error::Run {
            program: Program::PodmanRun,
            source,
        })?;
    if !ran.success() {
        return Err(Error::Failed(Program::PodmanRun));
    }

    // The app joined well before its checks were done and the run ended: the line was read.
    let joined = edualcd.joined();
    if joined != [JOINED_AS] {
        return Err(Error::Joined(joined));
    }
    eprintln!("testbox-android: edualcd logged the app as the one device that joined");
    Ok(())
}

/// The scratch folder edualcd keeps its state and socket in.
struct Scratch(PathBuf);

impl Scratch {
    /// Makes the folder, yours alone, and refuses one that is there already: another user may
    /// have made it in the shared temporary folder first.
    fn make() -> Result<Self, Error> {
        let path = std::env::temp_dir().join(format!("edualc-testbox-{}", std::process::id()));
        #[cfg(unix)]
        let builder = {
            let mut builder = std::fs::DirBuilder::new();
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder
        };
        #[cfg(not(unix))]
        let builder = std::fs::DirBuilder::new();
        builder.create(&path).map_err(|source| Error::Scratch {
            path: path.clone(),
            source,
        })?;
        for folder in ["run", "state", "config", "public", "home"] {
            let made = path.join(folder);
            builder.create(&made).map_err(|source| Error::Scratch {
                path: made.clone(),
                source,
            })?;
        }
        Ok(Self(path))
    }

    /// The environment that puts edualcd, and a line to it, in this folder. Its home is the
    /// folder's own too: the edualcd a device reaches has none of your programs' sign-ins.
    fn environment(&self) -> [(&'static str, PathBuf); 5] {
        [
            ("XDG_RUNTIME_DIR", self.0.join("run")),
            ("XDG_STATE_HOME", self.0.join("state")),
            ("XDG_CONFIG_HOME", self.0.join("config")),
            ("HOME", self.0.join("home")),
            // `--listen` serves the page from here; the app doesn't load it.
            ("DIOXUS_PUBLIC_PATH", self.0.join("public")),
        ]
    }
}

/// What edualcd's log says that the run waits for or checks.
enum Said {
    Taking,
    /// A device joined, by this name.
    Joined(String),
}

/// The edualcd started for the run, ended when dropped.
struct Edualcd {
    child: Child,
    program: PathBuf,
    /// Where it listens, on the loopback.
    port: u16,
    scratch: Scratch,
    said: mpsc::Receiver<Said>,
}

impl Edualcd {
    /// Starts `target/debug/edualcd` (`cargo build -p edualc-server --features server`) on a
    /// free loopback port, and returns once it takes windows.
    fn start(root: &Path, scratch: Scratch) -> Result<Self, Error> {
        let port = TcpListener::bind(("127.0.0.1", 0))
            .and_then(|listener| listener.local_addr())
            .map_err(Error::NoPort)?
            .port();
        let program = root.join("target/debug/edualcd");
        let mut child = Command::new(&program)
            .args(["--listen", &format!("127.0.0.1:{port}")])
            .envs(scratch.environment())
            .env_remove("CLAUDE_CONFIG_DIR")
            // edualcd's own default, whatever this shell's, uncoloured: the run reads its lines.
            .env("RUST_LOG", "edualc=info,edualc_host=info,edualc_core=info")
            .env("NO_COLOR", "1")
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|source| Error::Run {
                program: Program::Edualcd,
                source,
            })?;
        let stderr = child.stderr.take().ok_or(Error::Failed(Program::Edualcd))?;
        let (saying, said) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("{line}");
                let heard = if line.contains(TAKING) {
                    Some(Said::Taking)
                } else {
                    joined_name(&line).map(|name| Said::Joined(name.to_owned()))
                };
                if let Some(heard) = heard
                    && saying.send(heard).is_err()
                {
                    return;
                }
            }
        });
        let edualcd = Self {
            child,
            program,
            port,
            scratch,
            said,
        };
        match edualcd.said.recv_timeout(LISTEN_PATIENCE) {
            Ok(Said::Taking) => Ok(edualcd),
            Ok(Said::Joined(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(Error::Failed(Program::Edualcd))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Err(Error::NotListening(LISTEN_PATIENCE)),
        }
    }

    /// Returns the address `edualcd --pair` prints, with a new join code.
    fn pair(&self) -> Result<String, Error> {
        let output = Command::new(&self.program)
            .arg("--pair")
            .envs(self.scratch.environment())
            .stderr(Stdio::inherit())
            .output()
            .map_err(|source| Error::Run {
                program: Program::EdualcdPair,
                source,
            })?;
        if !output.status.success() {
            return Err(Error::Failed(Program::EdualcdPair));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    /// Returns the names of the devices edualcd logged as joined so far.
    fn joined(&self) -> Vec<String> {
        self.said
            .try_iter()
            .filter_map(|said| match said {
                Said::Joined(name) => Some(name),
                Said::Taking => None,
            })
            .collect()
    }
}

/// Returns the name in edualcd's line for a device that joined, its last field.
fn joined_name(line: &str) -> Option<&str> {
    let (_, fields) = line.split_once(JOINED)?;
    fields.split_once(" name=").map(|(_, name)| name)
}

impl Drop for Edualcd {
    fn drop(&mut self) {
        if let Err(error) = self.child.kill() {
            eprintln!("testbox-android: the edualcd started wasn't ended: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_joined_devices_name_is_read_from_edualcds_line() {
        let line = "2026-12-11T21:44:29.911970Z  INFO edualc_host::net::devices: a device joined \
                    device=1 name=A browser on Linux x86_64";
        assert_eq!(joined_name(line), Some("A browser on Linux x86_64"));
        assert_eq!(joined_name("edualcd: taking windows"), None);
    }
}
