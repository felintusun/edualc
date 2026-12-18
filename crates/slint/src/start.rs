//! How the window starts: its command line read, its daemon reached (or started), and the
//! window opened.

use std::path::PathBuf;

use crate::folder::{Folder, FolderError};
use crate::ids::SessionId;
use crate::ipc::pairing::{Address, Endpoint, PairingError, Server};
use crate::ipc::servers::Servers;
use crate::ipc::{NotAShortCode, ShortCode};
use crate::provider::Backend;
use crate::sessions::ClaudeHome;
use crate::{app, connect, decode, desktop, sessions, windows};

/// A native desktop window for coding agents: Claude Code, agy, opencode and Cursor's CLI.
///
/// Its arguments work like claude's own: the folder to work in, the model, a session to
/// continue, and a first prompt. It needs the program it runs on the PATH: claude (Claude Code)
/// by default, agy, opencode or cursor-agent with --backend.
#[derive(Debug, clap::Parser)]
#[command(name = "warten", version, about)]
struct Args {
    /// The program to work with: claude (Claude Code), agy (Google's Antigravity CLI),
    /// opencode, or cursor (Cursor's CLI, cursor-agent).
    #[arg(long, value_name = "PROGRAM", default_value = "claude", value_parser = backends())]
    backend: Backend,
    /// The model: for claude an alias such as sonnet, or a full name; for agy a name that
    /// `agy models` lists; for opencode one it offers once it runs; for cursor one that
    /// `cursor-agent --list-models` lists.
    #[arg(short, long)]
    model: Option<String>,
    /// The permission mode to start in.
    #[arg(long = "permission-mode", value_name = "MODE", value_parser = permission_modes())]
    mode: Option<app::PermissionMode>,
    /// A session to continue, by its id.
    #[arg(short, long, value_name = "SESSION", value_parser = session_id)]
    resume: Option<SessionId>,
    /// Run the sessions in this window's own process, without a background daemon: no socket,
    /// nothing on the network. They end as the window closes, and other windows don't show them.
    #[arg(long, conflicts_with = "daemon")]
    standalone: bool,
    /// Run as the local background daemon instead of opening a window. Warte starts this for
    /// itself when no daemon is running.
    #[arg(long)]
    daemon: bool,
    /// Open the window with a scripted demo project instead of real sessions.
    #[arg(long, conflicts_with_all = ["daemon", "standalone", "server", "pair"])]
    demo: bool,
    /// Pair with a remote wartend, keep it for `--server`, and exit: by the address `wartend
    /// --pair` prints (`https://…` or `bt://…`), by a short code alone (as `7-acorn-ember`, found
    /// over Bluetooth), or by where it is (`bt://` and its Bluetooth address, or `host:port`) and
    /// the short code. Either code is good for one pairing within minutes.
    #[arg(
        long,
        num_args = 1..=2,
        value_names = ["ADDRESS", "CODE"],
        conflicts_with_all = ["daemon", "standalone", "demo", "server"]
    )]
    pair: Option<Vec<String>>,
    /// Connect to a remote wartend instead of the local daemon: a name paired with `--pair`, or a
    /// demo's address (`http://…`).
    #[arg(long, value_name = "SERVER", conflicts_with_all = ["daemon", "standalone", "demo", "pair"])]
    server: Option<String>,
    /// The folder to work in. Without one or `--resume`, opens the start page.
    // Text, checked once it is known where it is: with `--server`, a folder of that machine's.
    dir: Option<String>,
    /// A first prompt.
    prompt: Option<String>,
}

/// Parses the permission modes by Claude Code's names for them, each with what it lets
/// through, so that help lists them and a wrong one is told the right ones.
fn permission_modes() -> impl clap::builder::TypedValueParser<Value = app::PermissionMode> {
    use clap::builder::{PossibleValue, PossibleValuesParser, TypedValueParser as _};
    PossibleValuesParser::new(
        <app::PermissionMode as strum::IntoEnumIterator>::iter()
            .map(|mode| PossibleValue::new(<&'static str>::from(mode)).help(mode.description())),
    )
    .try_map(|name| name.parse::<app::PermissionMode>())
}

/// Parses the programs by their names, so that help lists them and a wrong one is told the
/// right ones.
fn backends() -> impl clap::builder::TypedValueParser<Value = Backend> {
    use clap::builder::{PossibleValuesParser, TypedValueParser as _};
    PossibleValuesParser::new(
        <Backend as strum::IntoEnumIterator>::iter().map(<&'static str>::from),
    )
    .try_map(|name| name.parse::<Backend>())
}

/// Why the folder named on the command line isn't worked in.
#[derive(Debug, thiserror::Error)]
enum DirError {
    #[error(transparent)]
    Folder(#[from] FolderError),
    /// No folder by that name, nor a path: `claude` takes its prompt first, and this may be one.
    #[error("{source}. A first prompt comes after the folder, as in: warten . \"{prompt}\"")]
    Prompt {
        prompt: String,
        #[source]
        source: FolderError,
    },
}

/// Reads the folder a command line names, relative to where Warte was started.
fn folder(text: &str) -> Result<Folder, DirError> {
    Folder::at(PathBuf::from(text)).map_err(|error| match error {
        FolderError::Missing(_) if !text.contains(std::path::is_separator) => DirError::Prompt {
            prompt: text.to_owned(),
            source: error,
        },
        FolderError::Missing(_) | FolderError::NotAFolder(_) | FolderError::Unreadable { .. } => {
            DirError::Folder(error)
        }
    })
}

/// Returns where Warte was started, or the home folder if that is gone.
fn here() -> Result<Folder, FolderError> {
    Folder::at(
        std::env::current_dir()
            .ok()
            .or_else(dirs::home_dir)
            .unwrap_or_default(),
    )
}

/// Why Warte doesn't start where its command line points.
#[derive(Debug, thiserror::Error)]
enum WhereError {
    #[error(transparent)]
    Folder(#[from] FolderError),
    #[error(transparent)]
    Dir(#[from] DirError),
    #[error("There is no session {0}")]
    NoSession(SessionId),
    #[error(
        "There is no folder of Claude Code's to find a session in: set $CLAUDE_CONFIG_DIR or $HOME"
    )]
    NoClaudeHome,
}

impl Args {
    /// Returns the folder to work in: the one named; else, continuing a session, the one it was
    /// started in, or where Warte was started if its transcript names none; else none, which
    /// opens the start page. A first prompt always comes after a folder.
    ///
    /// `claude --resume` goes on in whatever folder it is started from, and its tools work
    /// there, so the session's own folder matters.
    ///
    /// # Errors
    ///
    /// Refuses a session to continue that no transcript in `claude` has, or that can't be
    /// looked for without a `claude`.
    fn working_folder(&self, claude: Option<&ClaudeHome>) -> Result<Option<Folder>, WhereError> {
        let dir = self.dir.as_deref().map(folder).transpose()?;
        let Some(id) = &self.resume else {
            return Ok(dir);
        };
        let claude = claude.ok_or(WhereError::NoClaudeHome)?;
        match sessions::saved(claude, id) {
            sessions::Saved::Nowhere => Err(WhereError::NoSession(id.clone())),
            sessions::Saved::StartedIn(_) | sessions::Saved::Unplaced if dir.is_some() => Ok(dir),
            sessions::Saved::StartedIn(started) => Ok(Some(Folder::at(started)?)),
            sessions::Saved::Unplaced => Ok(Some(here()?)),
        }
    }
}

/// Reads a session's id as Claude Code writes one, refusing anything else before it reaches
/// claude's command line.
fn session_id(id: &str) -> Result<SessionId, String> {
    SessionId::try_from(id.to_owned()).map_err(|error| error.to_string())
}

pub(crate) fn main() -> Result<std::process::ExitCode, slint::PlatformError> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warten=info,warte_host=info,warte_core=info".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    // The image decoder the daemon and the window start, confined before it reads (see
    // `decode`).
    if let Some(job) = std::env::args()
        .nth(1)
        .and_then(|argument| argument.parse::<decode::Job>().ok())
    {
        return Ok(decode::run(job));
    }
    // An ACP session's adapter and its messaging tool, which the daemon starts as this program
    // when it runs in the window (`--standalone`), as wartend starts itself.
    match std::env::args().nth(1).as_deref() {
        Some(warte_host::ADAPTER_FLAG) => return Ok(warte_host::run_adapter()),
        Some(warte_host::TOOL_FLAG) => return Ok(warte_host::run_tool()),
        Some(_) | None => {}
    }

    // Help and the version are printed here, and wrong arguments said, before anything starts.
    let args: Args = clap::Parser::parse();
    if args.daemon {
        return Ok(warte_host::run(warte_host::Options::default()));
    }
    if let Some(pairing) = &args.pair {
        return Ok(pair_remote(pairing));
    }
    let remote_server = match &args.server {
        Some(spec) => match resolve_remote(spec) {
            Ok(server) => Some(server),
            Err(message) => {
                eprintln!("warten:{message}");
                return Ok(std::process::ExitCode::from(2));
            }
        },
        None => None,
    };
    let claude = ClaudeHome::of_user();
    let cwd = if remote_server.is_some() {
        args.dir.clone().map(PathBuf::from)
    } else {
        match args.working_folder(claude.as_ref()) {
            Ok(folder) => folder.map(Folder::into_path),
            Err(error) => {
                eprintln!("warten:{error}");
                return Ok(std::process::ExitCode::from(2));
            }
        }
    };
    let Args {
        backend,
        model,
        mode,
        resume,
        prompt,
        standalone,
        demo,
        ..
    } = args;

    let connected = if let Some((_, server)) = &remote_server {
        connect::remote(server).map(|connected| (connected, None))
    } else if demo {
        connect::demo().map(|(connected, within)| (connected, Some(within)))
    } else if standalone {
        connect::within().map(|(connected, within)| (connected, Some(within)))
    } else {
        connect::connect().map(|connected| (connected, None))
    };
    let (connected, within) = match connected {
        Ok(connected) => connected,
        Err(error) => {
            eprintln!("warten:{error}");
            return Ok(std::process::ExitCode::FAILURE);
        }
    };
    // We ask the desktop's text size on a thread of its own while the fonts are found here:
    // Slint's font collection belongs to the thread that draws.
    let (fonts, text_size) = std::thread::scope(|scope| {
        let text_size = scope.spawn(crate::appearance::desktop_text_size);
        let fonts = crate::appearance::fonts();
        let text_size = text_size
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        (fonts, text_size)
    });
    // Hold Warte's running-instance mutex on Windows so Inno Setup's AppMutex sees open windows.
    #[cfg(windows)]
    let _running = match warte_host::hold_running_mutex() {
        Ok(running) => Some(running),
        Err(error) => {
            tracing::warn!(%error, "the installer won't see this window running");
            None
        }
    };
    // Before the windows are made: the compositor is told the id once, as each is made.
    slint::set_xdg_app_id(desktop::APP_ID)?;
    #[cfg(windows)]
    crate::toast::bind_process_app_id();
    let (lines, daemon) = match (remote_server, within) {
        (Some((name, server)), _) => (windows::Lines::Remote { name, server }, None),
        (None, Some(connect::Within { daemon, more })) => {
            (windows::Lines::Within(more), Some(daemon))
        }
        (None, None) => (windows::Lines::Daemon, None),
    };
    let opener = windows::Opener {
        fonts,
        text_size,
        claude,
        lines,
    };
    let begin = windows::Begin {
        start: app::Start {
            cwd,
            backend,
            model,
        },
        resume,
        mode,
        prompt,
    };
    if let Err(error) = windows::start(opener, connected, begin) {
        eprintln!("warten:{error}");
        return Ok(std::process::ExitCode::FAILURE);
    }
    slint::run_event_loop_until_quit()?;
    // A daemon in this process ends its sessions before the process ends with them.
    if let Some(daemon) = daemon
        && daemon.join().is_err()
    {
        tracing::warn!("the daemon in this window failed as it ended");
    }
    Ok(std::process::ExitCode::SUCCESS)
}

/// Returns where desktop `warten` keeps its paired remote `wartend`s.
pub(crate) fn servers_path() -> Result<PathBuf, String> {
    // macOS and Windows have no state folder: the local data folder, as for Warte's state.
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        // Pairings made with join codes: those kept before in `servers.json` hold no device and
        // a token no wartend takes now, and that file is left as it is, unread.
        .map(|dir| dir.join("warte").join("pairings.json"))
        .ok_or_else(|| "no state folder to keep paired wartend servers in".to_owned())
}

/// Why `--pair` didn't pair.
#[derive(Debug, thiserror::Error)]
enum PairError {
    /// What was given isn't an address or a code: as wrong arguments are.
    #[error(transparent)]
    Address(#[from] PairingError),
    #[error(transparent)]
    Code(#[from] NotAShortCode),
    #[error(transparent)]
    Line(#[from] crate::line::Error),
    #[error(
        "no wartend found over Bluetooth: pair the two machines in your Bluetooth settings first \
         and run `wartend --bluetooth` on the other machine, or pass its address"
    )]
    NoBluetoothFound,
    #[error("found several wartends over Bluetooth ({0}); pass the address you want")]
    SeveralBluetoothFound(String),
}

/// Pairs with the remote `wartend` that `--pair` names: by an address that holds a join code, by
/// a short code alone (found over Bluetooth), or by where it is and a short code. Returns the
/// server to reach it by from then on, and a suggested name if discovered over Bluetooth.
fn paired(given: &[String]) -> Result<(Server, Option<String>), PairError> {
    match given {
        [address, code] => {
            let endpoint = Endpoint::parse(address)?;
            let code = code.parse::<ShortCode>()?;
            Ok((crate::line::pair(endpoint, &code)?, None))
        }
        // clap takes one or two.
        [one, ..] => {
            if let Ok(code) = one.parse::<ShortCode>() {
                let found = crate::line::discover_bluetooth()?;
                return match found.as_slice() {
                    [] => Err(PairError::NoBluetoothFound),
                    [device] => {
                        eprintln!(
                            "warten:pairing with {:?} (bt://{})",
                            device.name, device.address
                        );
                        let server = crate::line::pair(Endpoint::Bluetooth(device.address), &code)?;
                        Ok((server, Some(device.name.clone())))
                    }
                    many => {
                        let listed = many
                            .iter()
                            .map(|device| format!("{:?} (bt://{})", device.name, device.address))
                            .collect::<Vec<_>>()
                            .join(", ");
                        Err(PairError::SeveralBluetoothFound(listed))
                    }
                };
            }
            match Address::parse(one)? {
                Address::Demo(demo) => Ok((Server::Demo(demo), None)),
                Address::Invitation(invitation) => Ok((crate::line::join(invitation)?, None)),
            }
        }
        [] => Err(PairingError::NoAddress.into()),
    }
}

/// Pairs with the remote `wartend` that `--pair` names, and saves it to `pairings.json`.
fn pair_remote(given: &[String]) -> std::process::ExitCode {
    let (server, suggested_name) = match paired(given) {
        Ok(paired) => paired,
        Err(error) => {
            eprintln!("warten:{error}");
            return match error {
                PairError::Address(_) | PairError::Code(_) => std::process::ExitCode::from(2),
                PairError::Line(_)
                | PairError::NoBluetoothFound
                | PairError::SeveralBluetoothFound(_) => std::process::ExitCode::FAILURE,
            };
        }
    };
    let path = match servers_path() {
        Ok(path) => path,
        Err(message) => {
            eprintln!("warten:{message}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let mut servers = match Servers::load(&path) {
        Ok(servers) => servers,
        Err(error) => {
            eprintln!("warten:{error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let name = suggested_name
        .as_deref()
        .and_then(Servers::valid_name)
        .filter(|candidate| servers.free(candidate, &server.place()).is_ok())
        .unwrap_or_else(|| servers.name_for(&server.place()));
    let authority = server.authority();
    if let Err(error) = servers.pair(name.clone(), server) {
        eprintln!("warten:{error}");
        return std::process::ExitCode::FAILURE;
    }
    if let Err(error) = servers.save(&path) {
        eprintln!("warten:{error}");
        return std::process::ExitCode::FAILURE;
    }
    println!("warten:paired as {name:?} ({authority}); connect with `warten --server {name:?}`");
    std::process::ExitCode::SUCCESS
}

/// Resolves `--server <spec>` as a name kept in `pairings.json`, or a demo's address.
fn resolve_remote(spec: &str) -> Result<(app::MachineName, Server), String> {
    match Address::parse(spec) {
        Ok(Address::Demo(demo)) => {
            let server = Server::Demo(demo);
            return Ok((server.label().into(), server));
        }
        // A join code is good for one pairing: the device keeps its own token from then on.
        Ok(Address::Invitation(_)) => {
            return Err(format!(
                "that address joins wartend once: pair with it first (`warten --pair {spec}`)"
            ));
        }
        Err(_not_an_address) => {}
    }
    let path = servers_path()?;
    let servers = Servers::load(&path).map_err(|error| error.to_string())?;
    let (name, server) = servers
        .chosen(Some(spec))
        .map_err(|error| error.to_string())?;
    Ok((name.into(), server))
}

#[cfg(test)]
mod manual;

#[cfg(test)]
mod tests {
    use clap::{CommandFactory as _, Parser as _};

    use super::*;

    fn args(line: &str) -> Result<Args, clap::Error> {
        Args::try_parse_from(std::iter::once("warten").chain(line.split_whitespace()))
    }

    /// A folder that is there, as a command line names it: the system's temporary folder.
    fn a_folder() -> String {
        std::env::temp_dir().display().to_string()
    }

    #[test]
    fn the_command_line_holds_together() {
        Args::command().debug_assert();
    }

    #[test]
    fn help_and_version_are_asked_for() {
        for line in ["--help", "-h", "--model haiku --help"] {
            let shown = args(line).map(|_| ()).map_err(|error| error.kind());
            assert_eq!(shown, Err(clap::error::ErrorKind::DisplayHelp), "{line}");
        }
        let in_a_folder = format!("{} --version", a_folder());
        for line in ["--version", "-V", in_a_folder.as_str()] {
            let shown = args(line).map(|_| ()).map_err(|error| error.kind());
            assert_eq!(shown, Err(clap::error::ErrorKind::DisplayVersion), "{line}");
        }
    }

    #[test]
    fn arguments_read_like_claudes() {
        let id = "ee79c043-bfa7-44c0-82b6-509839a05c22";
        let folder = a_folder();
        let parsed = args(&format!(
            "--model haiku --permission-mode plan -r {id} {folder} hello"
        ))
        .expect("valid arguments");
        assert_eq!(parsed.mode, Some(app::PermissionMode::Plan));
        assert_eq!(parsed.model.as_deref(), Some("haiku"));
        assert_eq!(parsed.resume, SessionId::try_from(id.to_owned()).ok());
        assert_eq!(parsed.dir.as_deref(), Some(folder.as_str()));
        assert_eq!(parsed.prompt.as_deref(), Some("hello"));
        assert!(args("--resume").is_err());
        // Ids end up on claude's command line: one that reads as an option is refused.
        assert!(args("--resume --dangerously-skip-permissions").is_err());
        assert!(args("--resume ../../etc/x").is_err());
        assert!(args("--bogus").is_err());
        assert!(args("--permission-mode sometimes").is_err());
        assert!(args(&format!("{folder} hello extra")).is_err());
        let joined = args("--model=opus --permission-mode=acceptEdits").expect("valid arguments");
        assert_eq!(joined.model.as_deref(), Some("opus"));
        assert_eq!(joined.mode, Some(app::PermissionMode::AcceptEdits));
        assert!(!joined.standalone, "wartend unless asked otherwise");
        assert!(args("--standalone").expect("valid arguments").standalone);
    }

    #[test]
    fn a_folder_of_a_remote_wartends_machine_is_taken_as_named() {
        let remote = args("--server box /home/me/project").expect("valid arguments");
        assert_eq!(remote.dir.as_deref(), Some("/home/me/project"));
    }

    #[test]
    fn a_wrong_folder_is_said_before_anything_starts() {
        let said = |argument: &str| {
            Args::try_parse_from(["warten", argument])
                .expect("the arguments read")
                .working_folder(None)
                .map(|_| ())
                .map_err(|error| error.to_string())
                .expect_err(argument)
        };
        let prompt = said("explain this repository");
        assert!(
            prompt.contains("There is no folder explain this repository")
                && prompt.contains("warten . \"explain this repository\""),
            "{prompt}"
        );
        let missing = said("/no/such/warte/folder");
        assert!(
            missing.contains("There is no folder /no/such/warte/folder")
                && !missing.contains("prompt"),
            "{missing}"
        );
        let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        assert!(
            said(manifest).contains(&format!("{manifest} is a file, not a folder")),
            "{manifest}"
        );
    }

    #[test]
    fn help_lists_the_permission_modes() {
        let help = Args::command().render_long_help().to_string();
        for mode in <app::PermissionMode as strum::IntoEnumIterator>::iter() {
            let name: &str = mode.into();
            let listed = help.lines().any(|line| {
                line.trim_start()
                    .strip_prefix(&format!("- {name}:"))
                    .is_some_and(|rest| rest.trim() == mode.description())
            });
            assert!(listed, "{name} in\n{help}");
        }
    }

    fn folder_for(line: &str, claude: Option<&ClaudeHome>) -> Result<Option<PathBuf>, WhereError> {
        args(line)
            .expect("a command line")
            .working_folder(claude)
            .map(|folder| folder.map(Folder::into_path))
    }

    #[test]
    fn a_folder_is_worked_in_as_named_and_none_opens_the_start_page() {
        assert_eq!(folder_for("", None).expect("the start page"), None);
        assert_eq!(
            folder_for(&a_folder(), None).expect("a folder"),
            dunce::canonicalize(a_folder()).ok()
        );
    }

    #[test]
    fn a_session_goes_on_in_the_folder_it_was_started_in_unless_one_is_named() {
        let scratch = std::env::temp_dir().join(format!("warte-resume-{}", std::process::id()));
        let started = scratch.join("work");
        std::fs::create_dir_all(&started).expect("the session's folder");
        let claude = ClaudeHome::moved_to(scratch.join("claude"));
        let id = "5d6e7f80-91a2-4b3c-8d4e-5f60718293a4";
        let transcript = scratch
            .join("claude/projects/-work")
            .join(format!("{id}.jsonl"));
        std::fs::create_dir_all(transcript.parent().expect("a folder")).expect("a project");
        let line = serde_json::json!({ "type": "user", "cwd": started, "sessionId": id });
        std::fs::write(&transcript, format!("{line}\n")).expect("a transcript");

        let resume = format!("--resume {id}");
        assert_eq!(
            folder_for(&resume, Some(&claude)).expect("a session"),
            dunce::canonicalize(&started).ok()
        );
        assert_eq!(
            folder_for(&format!("{resume} {}", a_folder()), Some(&claude))
                .expect("a session elsewhere"),
            dunce::canonicalize(a_folder()).ok()
        );
        assert!(matches!(
            folder_for(
                "--resume 00000000-1111-4222-8333-444444444444",
                Some(&claude)
            ),
            Err(WhereError::NoSession(_))
        ));
        assert!(matches!(
            folder_for(&resume, None),
            Err(WhereError::NoClaudeHome)
        ));
        std::fs::remove_dir_all(&scratch).expect("the scratch folder goes");
    }
}
