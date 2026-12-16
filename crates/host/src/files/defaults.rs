//! Each program's own default model and mode, read from and written to its own settings file,
//! with the choices asked from the program at runtime.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use jsonc_parser::ParseOptions;
use jsonc_parser::cst::{CstInputValue, CstObject, CstRootNode};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::sync::mpsc;

use crate::app::PermissionMode;
use crate::external::acp::{
    AgyUserSettings, CursorCliConfig, OpencodeAgentInfo, OpencodeUserSettings,
};
use crate::external::claude_files::ClaudeUserSettings;
use crate::external::wire::{ControlRequest, ControlResponse, Initialized, Input, Message};
use crate::ids::RequestId;
use crate::ipc::{
    ActFailure, ActId, DefaultOption, FromDaemon, ProgramDefaultChange, ProgramDefaults,
};
use crate::provider::Backend;
use crate::sessions::ClaudeHome;

use super::write_atomically;

/// How long a standalone program probe gets to list its models or agents.
const PROBE_WAIT: Duration = Duration::from_secs(12);
/// The largest settings file we read or rewrite.
const SETTINGS_BYTES: u64 = 1024 * 1024;

/// Why a program's default model or mode wasn't read or saved.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ProgramDefaultError {
    #[error("couldn't locate the program's settings folder")]
    NoFolder,
    #[error("couldn't read {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{0} is too large to be a settings file")]
    TooLarge(PathBuf),
    #[error("{path} doesn't parse as JSON: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: jsonc_parser::errors::ParseError,
    },
    #[error("{0} holds something other than an object where a setting goes")]
    NotAnObject(PathBuf),
    #[error("couldn't write {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{} keeps its defaults itself: change them there", .0.program())]
    KeptByProgram(Backend),
}

/// Why a program didn't list the models or modes it offers.
#[derive(Debug, thiserror::Error)]
enum ProbeError {
    #[error("Couldn't start {}: {source}", backend.program())]
    Start {
        backend: Backend,
        #[source]
        source: std::io::Error,
    },
    #[error("{}'s input or output wasn't piped.", backend.program())]
    Pipes { backend: Backend },
    #[error("Couldn't ask {}: {source}", backend.program())]
    Ask {
        backend: Backend,
        #[source]
        source: std::io::Error,
    },
    #[error("Couldn't write the request for {}: {source}", backend.program())]
    Encode {
        backend: Backend,
        #[source]
        source: serde_json::Error,
    },
    #[error("{} didn't answer in time.", backend.program())]
    TimedOut { backend: Backend },
    #[error("{} closed before answering.", backend.program())]
    Closed { backend: Backend },
    /// The program's own words for why it failed.
    #[error("{} failed: {said}", backend.program())]
    Failed { backend: Backend, said: String },
    #[error("Couldn't read {}'s answer: {source}", backend.program())]
    Unreadable {
        backend: Backend,
        #[source]
        source: serde_json::Error,
    },
    #[error("There's no home folder to ask {} in.", backend.program())]
    NoHome { backend: Backend },
}

/// Returns the folder a program is asked in: your home, which only you write to. A shared
/// folder such as `/tmp` could hold a project's configuration someone else put there, which
/// the program would load.
fn probe_folder(backend: Backend) -> Result<std::path::PathBuf, ProbeError> {
    dirs::home_dir().ok_or(ProbeError::NoHome { backend })
}

/// A program's own settings file, where it keeps its default model and mode, and how the
/// program is asked for the choices it offers.
trait ProgramSettings: 'static {
    const BACKEND: Backend;
    /// Whether Warte writes the defaults you pick to the file; a program that keeps them in a
    /// form of its own only has them shown.
    const WRITABLE: bool = true;
    /// Where the default model is in the file, key by key.
    const MODEL: &'static [&'static str];
    /// Where the default mode is.
    const MODE: &'static [&'static str];
    /// The file's fields that hold them.
    type Saved: serde::de::DeserializeOwned + Default;

    /// Returns where the file is.
    fn path(claude: &ClaudeHome) -> Result<PathBuf, ProgramDefaultError>;
    /// Returns the model and mode `saved` holds, as written.
    fn saved(saved: Self::Saved) -> (Option<String>, Option<String>);
    /// Encodes a mode picked in Settings for the program's file (`None` removes the key).
    fn encode_mode(mode: Option<String>) -> Option<String> {
        clean(mode)
    }
    /// Asks the program for the models it offers.
    fn models() -> impl Future<Output = Result<Vec<DefaultOption>, ProbeError>> + Send;
    /// Returns the modes it offers, asking it where they aren't fixed.
    fn modes() -> impl Future<Output = Result<Vec<DefaultOption>, ProbeError>> + Send;
}

/// Claude Code: `settings.json` in its folder.
struct Claude;

impl ProgramSettings for Claude {
    const BACKEND: Backend = Backend::Claude;
    const MODEL: &'static [&'static str] = &["model"];
    const MODE: &'static [&'static str] = &["permissions", "defaultMode"];
    type Saved = ClaudeUserSettings;

    fn path(claude: &ClaudeHome) -> Result<PathBuf, ProgramDefaultError> {
        Ok(claude.user_settings())
    }

    fn saved(saved: ClaudeUserSettings) -> (Option<String>, Option<String>) {
        let mode = saved
            .permissions
            .and_then(|permissions| permissions.default_mode);
        (saved.model, mode)
    }

    async fn models() -> Result<Vec<DefaultOption>, ProbeError> {
        probe_claude_models().await
    }

    async fn modes() -> Result<Vec<DefaultOption>, ProbeError> {
        Ok(claude_modes())
    }
}

/// agy: `~/.gemini/antigravity-cli/settings.json`.
struct Agy;

impl ProgramSettings for Agy {
    const BACKEND: Backend = Backend::Agy;
    const MODEL: &'static [&'static str] = &["model"];
    const MODE: &'static [&'static str] = &["agentMode"];
    type Saved = AgyUserSettings;

    fn path(_claude: &ClaudeHome) -> Result<PathBuf, ProgramDefaultError> {
        let home = dirs::home_dir().ok_or(ProgramDefaultError::NoFolder)?;
        Ok(home
            .join(".gemini")
            .join("antigravity-cli")
            .join("settings.json"))
    }

    fn saved(saved: AgyUserSettings) -> (Option<String>, Option<String>) {
        // agy 1.5.20+ defaults to Auto when `agentMode` is absent and writes `""` for Default.
        let mode = saved.agent_mode.map(|mode| {
            let trimmed = mode.trim();
            if trimmed.is_empty() {
                "default".to_owned()
            } else {
                trimmed.to_owned()
            }
        });
        (saved.model, mode)
    }

    fn encode_mode(mode: Option<String>) -> Option<String> {
        clean(mode).map(|mode| {
            if mode == "default" {
                String::new()
            } else {
                mode
            }
        })
    }

    async fn models() -> Result<Vec<DefaultOption>, ProbeError> {
        probe_agy_models().await
    }

    async fn modes() -> Result<Vec<DefaultOption>, ProbeError> {
        Ok(agy_modes())
    }
}

/// opencode: `opencode.jsonc`, or else `opencode.json`, in its config folder.
struct Opencode;

impl ProgramSettings for Opencode {
    const BACKEND: Backend = Backend::Opencode;
    const MODEL: &'static [&'static str] = &["model"];
    const MODE: &'static [&'static str] = &["default_agent"];
    type Saved = OpencodeUserSettings;

    fn path(_claude: &ClaudeHome) -> Result<PathBuf, ProgramDefaultError> {
        let config = dirs::config_dir()
            .ok_or(ProgramDefaultError::NoFolder)?
            .join("opencode");
        let jsonc = config.join("opencode.jsonc");
        if jsonc.exists() {
            Ok(jsonc)
        } else {
            Ok(config.join("opencode.json"))
        }
    }

    fn saved(saved: OpencodeUserSettings) -> (Option<String>, Option<String>) {
        (saved.model, saved.default_agent)
    }

    async fn models() -> Result<Vec<DefaultOption>, ProbeError> {
        probe_opencode_models().await
    }

    async fn modes() -> Result<Vec<DefaultOption>, ProbeError> {
        probe_opencode_agents().await
    }
}

/// Cursor's CLI: `cli-config.json` in its config folder, where it keeps its default model as an
/// object of its own (see [`CursorCliConfig`]); its modes aren't saved.
struct Cursor;

impl ProgramSettings for Cursor {
    const BACKEND: Backend = Backend::Cursor;
    const WRITABLE: bool = false;
    const MODEL: &'static [&'static str] = &[];
    const MODE: &'static [&'static str] = &[];
    type Saved = CursorCliConfig;

    /// As Cursor CLI 2026.12.10 finds it: `$CURSOR_CONFIG_DIR`, else `$XDG_CONFIG_HOME/cursor`,
    /// else `~/.cursor`, an empty variable as none.
    fn path(_claude: &ClaudeHome) -> Result<PathBuf, ProgramDefaultError> {
        let set = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.to_string_lossy().trim().is_empty())
                .map(PathBuf::from)
        };
        let folder = match (set("CURSOR_CONFIG_DIR"), set("XDG_CONFIG_HOME")) {
            (Some(config), _) => config,
            (None, Some(xdg)) => xdg.join("cursor"),
            (None, None) => dirs::home_dir()
                .ok_or(ProgramDefaultError::NoFolder)?
                .join(".cursor"),
        };
        Ok(folder.join("cli-config.json"))
    }

    fn saved(saved: CursorCliConfig) -> (Option<String>, Option<String>) {
        (saved.model.and_then(|model| model.model_id), None)
    }

    async fn models() -> Result<Vec<DefaultOption>, ProbeError> {
        let stdout = run_cli(Backend::Cursor, &["--list-models"]).await?;
        Ok(parse_cursor_models(&stdout))
    }

    async fn modes() -> Result<Vec<DefaultOption>, ProbeError> {
        Ok(cursor_modes())
    }
}

/// Reads `backend`'s own default model and mode from its settings file and asks the program for
/// the choices it offers.
pub(crate) async fn read_program_defaults(claude: ClaudeHome, backend: Backend) -> ProgramDefaults {
    match backend {
        Backend::Claude => read_defaults::<Claude>(claude).await,
        Backend::Agy => read_defaults::<Agy>(claude).await,
        Backend::Opencode => read_defaults::<Opencode>(claude).await,
        Backend::Cursor => read_defaults::<Cursor>(claude).await,
    }
}

async fn read_defaults<Program: ProgramSettings>(claude: ClaudeHome) -> ProgramDefaults {
    let backend = Program::BACKEND;
    if !crate::usage::is_available(backend) {
        return ProgramDefaults {
            backend,
            available: false,
            writable: false,
            model: None,
            models: Vec::new(),
            mode: None,
            modes: Vec::new(),
            note: None,
        };
    }
    let mut notes = Vec::new();
    let (model, mode) =
        match tokio::task::spawn_blocking(move || read_saved::<Program>(&claude)).await {
            Ok(Ok(saved)) => saved,
            Ok(Err(error)) => {
                notes.push(error.to_string());
                (None, None)
            }
            Err(error) => {
                notes.push(format!("couldn't read settings: {error}"));
                (None, None)
            }
        };
    let (models, modes) = tokio::join!(Program::models(), Program::modes());
    let mut offered = |listed: Result<Vec<DefaultOption>, ProbeError>| {
        listed.unwrap_or_else(|error| {
            notes.push(error.to_string());
            Vec::new()
        })
    };
    let (models, modes) = (offered(models), offered(modes));
    if !Program::WRITABLE {
        notes.push(format!(
            "{} keeps its defaults itself: change them there.",
            backend.program()
        ));
    }
    let note = (!notes.is_empty()).then(|| notes.join(" "));
    ProgramDefaults {
        backend,
        available: true,
        writable: Program::WRITABLE,
        model,
        models,
        mode,
        modes,
        note,
    }
}

/// A change to a program's own default, and the window to tell once it is written.
#[derive(Debug)]
pub struct DefaultChange {
    pub backend: Backend,
    pub change: ProgramDefaultChange,
    pub request: ActId,
    pub outbox: mpsc::Sender<FromDaemon>,
}

/// Writes the programs' defaults as their one writer, a change at a time: each reads the file,
/// changes it and writes it back, so two at once could lose one.
pub async fn keep_program_defaults(claude: ClaudeHome, mut changes: mpsc::Receiver<DefaultChange>) {
    while let Some(DefaultChange {
        backend,
        change,
        request,
        outbox,
    }) = changes.recv().await
    {
        let claude = claude.clone();
        let saved =
            tokio::task::spawn_blocking(move || write_program_default(&claude, backend, change))
                .await;
        let result = match saved {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(ActFailure::ProgramDefault(error.to_string())),
            Err(error) => {
                tracing::error!(%error, "saving a program default failed");
                Err(ActFailure::Crashed)
            }
        };
        if outbox
            .send(FromDaemon::Done { request, result })
            .await
            .is_err()
        {
            tracing::debug!("the window that changed a program default went away");
        }
    }
}

/// Writes `change` to `backend`'s own settings file, keeping all other keys intact.
fn write_program_default(
    claude: &ClaudeHome,
    backend: Backend,
    change: ProgramDefaultChange,
) -> Result<(), ProgramDefaultError> {
    match backend {
        Backend::Claude => write_default::<Claude>(claude, change),
        Backend::Agy => write_default::<Agy>(claude, change),
        Backend::Opencode => write_default::<Opencode>(claude, change),
        Backend::Cursor => write_default::<Cursor>(claude, change),
    }
}

fn write_default<Program: ProgramSettings>(
    claude: &ClaudeHome,
    change: ProgramDefaultChange,
) -> Result<(), ProgramDefaultError> {
    write_default_at::<Program>(&Program::path(claude)?, change)
}

/// Writes `change` to the program's settings file at `path`.
fn write_default_at<Program: ProgramSettings>(
    path: &Path,
    change: ProgramDefaultChange,
) -> Result<(), ProgramDefaultError> {
    if !Program::WRITABLE {
        return Err(ProgramDefaultError::KeptByProgram(Program::BACKEND));
    }
    match change {
        ProgramDefaultChange::Model(model) => {
            edit_settings(path, Program::MODEL, clean(model).as_deref())
        }
        ProgramDefaultChange::Mode(mode) => {
            edit_settings(path, Program::MODE, Program::encode_mode(mode).as_deref())
        }
    }
}

fn read_saved<Program: ProgramSettings>(
    claude: &ClaudeHome,
) -> Result<(Option<String>, Option<String>), ProgramDefaultError> {
    read_saved_at::<Program>(&Program::path(claude)?)
}

/// Reads the model and mode saved in the program's settings file at `path`.
fn read_saved_at<Program: ProgramSettings>(
    path: &Path,
) -> Result<(Option<String>, Option<String>), ProgramDefaultError> {
    let saved = read_settings::<Program::Saved>(path)?.unwrap_or_default();
    let (model, mode) = Program::saved(saved);
    Ok((clean(model), clean(mode)))
}

fn read_text(path: &Path) -> Result<Option<String>, ProgramDefaultError> {
    use std::io::Read as _;

    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ProgramDefaultError::Read {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let mut bytes = Vec::new();
    file.take(SETTINGS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| ProgramDefaultError::Read {
            path: path.to_path_buf(),
            source,
        })?;
    if bytes.len() as u64 > SETTINGS_BYTES {
        return Err(ProgramDefaultError::TooLarge(path.to_path_buf()));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|error| ProgramDefaultError::Read {
            path: path.to_path_buf(),
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, error),
        })
}

/// Reads the settings file at `path`, comments and all; `None` when there is none, or it is
/// empty.
fn read_settings<T: serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<Option<T>, ProgramDefaultError> {
    let Some(text) = read_text(path)? else {
        return Ok(None);
    };
    jsonc_parser::parse_to_serde_value::<Option<T>>(&text, &ParseOptions::default()).map_err(
        |source| ProgramDefaultError::Parse {
            path: path.to_path_buf(),
            source,
        },
    )
}

/// Sets the text at `keys` in the settings file at `path`, or removes it for `None`, leaving the
/// rest of the file as it was written: its order, formatting and comments. An object left empty
/// by a removal goes too.
fn edit_settings(
    path: &Path,
    keys: &[&str],
    value: Option<&str>,
) -> Result<(), ProgramDefaultError> {
    let text = read_text(path)?.unwrap_or_default();
    let root = CstRootNode::parse(&text, &ParseOptions::default()).map_err(|source| {
        ProgramDefaultError::Parse {
            path: path.to_path_buf(),
            source,
        }
    })?;
    let not_an_object = || ProgramDefaultError::NotAnObject(path.to_path_buf());
    let object = root.object_value_or_create().ok_or_else(not_an_object)?;
    match value {
        Some(value) => {
            let Some((key, parents)) = keys.split_last() else {
                return Ok(());
            };
            let mut object = object;
            for parent in parents {
                object = object
                    .object_value_or_create(parent)
                    .ok_or_else(not_an_object)?;
            }
            let value = CstInputValue::String(value.to_owned());
            match object.get(key) {
                Some(prop) => prop.set_value(value),
                None => drop(object.append(key, value)),
            }
        }
        None => remove_setting(&object, keys),
    }
    let mut written = root.to_string();
    if !written.ends_with('\n') {
        written.push('\n');
    }
    write_text(path, &written)
}

/// Removes the value at `keys` from `object`, and an object that leaves empty.
fn remove_setting(object: &CstObject, keys: &[&str]) {
    match keys {
        [] => {}
        [key] => {
            if let Some(prop) = object.get(key) {
                prop.remove();
            }
        }
        [parent, rest @ ..] => {
            let Some(child) = object.object_value(parent) else {
                return;
            };
            remove_setting(&child, rest);
            if child.properties().is_empty()
                && let Some(prop) = object.get(parent)
            {
                prop.remove();
            }
        }
    }
}

fn write_text(path: &Path, encoded: &str) -> Result<(), ProgramDefaultError> {
    let parent = path.parent().ok_or(ProgramDefaultError::NoFolder)?;
    let name = path.file_name().ok_or(ProgramDefaultError::NoFolder)?;
    std::fs::create_dir_all(parent).map_err(|source| ProgramDefaultError::Write {
        path: parent.to_path_buf(),
        source,
    })?;
    write_atomically(parent, name, encoded.as_bytes()).map_err(|source| {
        ProgramDefaultError::Write {
            path: path.to_path_buf(),
            source,
        }
    })
}

fn clean(value: Option<String>) -> Option<String> {
    value.and_then(|text| {
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

fn claude_modes() -> Vec<DefaultOption> {
    <PermissionMode as strum::IntoEnumIterator>::iter()
        .map(|mode| DefaultOption {
            value: <&'static str>::from(mode).to_owned(),
            label: mode.label().to_owned(),
            detail: mode.description().to_owned(),
        })
        .collect()
}

/// Returns the mode a new `agy acp` session should start in to match `agy`'s own CLI behavior.
///
/// `agy acp`'s `session/new` always initializes sessions in `"default"` mode even when
/// `~/.gemini/antigravity-cli/settings.json` saves `"agentMode": "auto"` or leaves `agentMode`
/// unset (where `agy` CLI 1.5.20+ defaults to Auto unless `toolPermission` is `"strict"`).
pub(crate) fn agy_startup_mode() -> Option<String> {
    let claude = ClaudeHome::of_user()?;
    let path = Agy::path(&claude).ok()?;
    let saved = match read_settings::<AgyUserSettings>(&path) {
        Ok(saved) => saved.unwrap_or_default(),
        Err(error) => {
            tracing::warn!(%error, "couldn't read agy settings for initial mode");
            return None;
        }
    };
    Some(agy_startup_mode_from(&saved))
}

fn agy_startup_mode_from(saved: &AgyUserSettings) -> String {
    if let Some(mode) = &saved.agent_mode {
        let trimmed = mode.trim();
        return if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
            "default".to_owned()
        } else {
            trimmed.to_owned()
        };
    }
    if saved
        .tool_permission
        .as_deref()
        .is_some_and(|perm| perm.trim().eq_ignore_ascii_case("strict"))
    {
        return "default".to_owned();
    }
    "auto".to_owned()
}

fn agy_modes() -> Vec<DefaultOption> {
    [
        ("default", "Default", "Asks before edits and commands"),
        (
            "accept-edits",
            "Accept edits",
            "Edits without asking, asks before commands",
        ),
        (
            "auto",
            "Auto",
            "Approve edits and safe commands; ask before irreversible actions.",
        ),
        ("plan", "Plan", "Reads and plans before editing"),
    ]
    .into_iter()
    .map(|(value, label, detail)| DefaultOption {
        value: value.to_owned(),
        label: label.to_owned(),
        detail: detail.to_owned(),
    })
    .collect()
}

/// Asks Claude Code for its available models through `initialize` without starting a turn.
async fn probe_claude_models() -> Result<Vec<DefaultOption>, ProbeError> {
    const BACKEND: Backend = Backend::Claude;
    let mut command = crate::spawn::command(crate::claude::program());
    command.args([
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--setting-sources=user",
        "--strict-mcp-config",
    ]);
    for name in crate::spawn::INHERITED_SESSION {
        command.env_remove(name);
    }
    command
        .current_dir(probe_folder(BACKEND)?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|source| ProbeError::Start {
        backend: BACKEND,
        source,
    })?;
    let pipes = || ProbeError::Pipes { backend: BACKEND };
    let mut stdin = child.stdin.take().ok_or_else(pipes)?;
    let stdout = child.stdout.take().ok_or_else(pipes)?;
    let init_id = RequestId::local(crate::ids::RequestKind::DefaultsInit, 0);
    let init = Input::ControlRequest {
        request_id: init_id.clone(),
        request: ControlRequest::Initialize {
            per_task_stop_affordance: false,
        },
    };
    let line = serde_json::to_string(&init).map_err(|source| ProbeError::Encode {
        backend: BACKEND,
        source,
    })?;
    stdin
        .write_all(format!("{line}\n").as_bytes())
        .await
        .map_err(|source| ProbeError::Ask {
            backend: BACKEND,
            source,
        })?;
    if let Err(error) = stdin.flush().await {
        tracing::debug!(%error, "flushing claude model probe failed");
    }

    let outcome = tokio::time::timeout(PROBE_WAIT, async {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(message) = serde_json::from_str::<Message>(&line) else {
                continue;
            };
            match message {
                Message::ControlResponse {
                    response:
                        ControlResponse::Success {
                            request_id,
                            response,
                        },
                } if request_id == init_id => {
                    let initialized: Initialized =
                        serde_json::from_value(response).map_err(|source| {
                            ProbeError::Unreadable {
                                backend: BACKEND,
                                source,
                            }
                        })?;
                    let options = initialized
                        .models
                        .into_iter()
                        .filter(|model| !model.value.is_empty() && model.value != "default")
                        .map(|model| DefaultOption {
                            label: if model.display_name.is_empty() {
                                model.value.clone()
                            } else {
                                model.display_name
                            },
                            value: model.value,
                            detail: model.description,
                        })
                        .collect();
                    return Ok(options);
                }
                Message::ControlResponse {
                    response: ControlResponse::Error { request_id, error },
                } if request_id == init_id => {
                    return Err(ProbeError::Failed {
                        backend: BACKEND,
                        said: error,
                    });
                }
                Message::StreamEvent { .. }
                | Message::Assistant { .. }
                | Message::User(_)
                | Message::System(_)
                | Message::Result(_)
                | Message::RateLimitEvent { .. }
                | Message::ControlRequest { .. }
                | Message::ControlCancelRequest { .. }
                | Message::ControlResponse { .. }
                | Message::CommandLifecycle { .. }
                | Message::Other => {}
            }
        }
        Err(ProbeError::Closed { backend: BACKEND })
    })
    .await;
    drop(stdin);
    if let Err(error) = child.kill().await {
        tracing::debug!(%error, "killing claude model probe failed");
    }
    match outcome {
        Ok(result) => result,
        Err(_late) => Err(ProbeError::TimedOut { backend: BACKEND }),
    }
}

/// Runs `backend`'s program, as wartend found it, with `args`, and returns what it printed.
async fn run_cli(backend: Backend, args: &[&str]) -> Result<String, ProbeError> {
    let Some(program) = crate::usage::program_path(backend) else {
        return Err(ProbeError::Start {
            backend,
            source: std::io::ErrorKind::NotFound.into(),
        });
    };
    let mut command = crate::spawn::command(program);
    // Only your own configuration answers, not a project's that the folder may hold.
    match backend {
        Backend::Opencode => {
            command.env("OPENCODE_DISABLE_PROJECT_CONFIG", "1");
        }
        // They have no option to leave it out.
        Backend::Claude | Backend::Agy | Backend::Cursor => {}
    }
    command
        .args(args)
        .current_dir(probe_folder(backend)?)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(PROBE_WAIT, command.output())
        .await
        .map_err(|_late| ProbeError::TimedOut { backend })?
        .map_err(|source| ProbeError::Start { backend, source })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let said = match stderr.lines().map(str::trim).find(|line| !line.is_empty()) {
            Some(line) => line.to_owned(),
            None => format!("it exited with {}", output.status),
        };
        return Err(ProbeError::Failed { backend, said });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

async fn probe_agy_models() -> Result<Vec<DefaultOption>, ProbeError> {
    let stdout = run_cli(Backend::Agy, &["models"]).await?;
    Ok(parse_agy_models(&stdout))
}

fn parse_agy_models(stdout: &str) -> Vec<DefaultOption> {
    stdout
        .lines()
        .filter_map(|line| {
            let (id, display) = line.split_once('\t')?;
            let id = id.trim();
            let display = display.trim();
            if id.is_empty() || display.is_empty() {
                return None;
            }
            // agy writes the display name into ~/.gemini/antigravity-cli/settings.json.
            Some(DefaultOption {
                value: display.to_owned(),
                label: display.to_owned(),
                detail: id.to_owned(),
            })
        })
        .collect()
}

/// Reads `cursor-agent --list-models`: a line `<id> - <name>` for each model, under a heading.
/// Cursor CLI 2026.12.10 ends some names in zero-width spaces, which are dropped.
fn parse_cursor_models(stdout: &str) -> Vec<DefaultOption> {
    stdout
        .lines()
        .filter_map(|line| {
            let line: String = line
                .chars()
                .filter(|&character| !matches!(character, '\u{200b}'..='\u{200d}' | '\u{feff}'))
                .collect();
            let (id, name) = line.split_once(" - ")?;
            let (id, name) = (id.trim(), name.trim());
            let fits = !id.is_empty() && !name.is_empty() && !id.contains(char::is_whitespace);
            fits.then(|| DefaultOption {
                value: id.to_owned(),
                label: name.to_owned(),
                detail: id.to_owned(),
            })
        })
        .collect()
}

/// The modes Cursor's CLI offers a session, as its help names them; it saves none as a default.
fn cursor_modes() -> Vec<DefaultOption> {
    [
        (
            "agent",
            "Agent",
            "Edits and runs commands, asking as its settings say",
        ),
        ("plan", "Plan", "Reads and plans before editing"),
        ("ask", "Ask", "Answers questions without editing"),
    ]
    .into_iter()
    .map(|(value, label, detail)| DefaultOption {
        value: value.to_owned(),
        label: label.to_owned(),
        detail: detail.to_owned(),
    })
    .collect()
}

async fn probe_opencode_models() -> Result<Vec<DefaultOption>, ProbeError> {
    let stdout = run_cli(Backend::Opencode, &["models"]).await?;
    Ok(parse_opencode_models(&stdout))
}

fn parse_opencode_models(stdout: &str) -> Vec<DefaultOption> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && line.contains('/'))
        .map(|model| DefaultOption {
            value: model.to_owned(),
            label: model.to_owned(),
            detail: String::new(),
        })
        .collect()
}

async fn probe_opencode_agents() -> Result<Vec<DefaultOption>, ProbeError> {
    let stdout = run_cli(Backend::Opencode, &["debug", "agents"]).await?;
    parse_opencode_agents(&stdout)
}

fn parse_opencode_agents(stdout: &str) -> Result<Vec<DefaultOption>, ProbeError> {
    let agents: Vec<OpencodeAgentInfo> =
        serde_json::from_str(stdout).map_err(|source| ProbeError::Unreadable {
            backend: Backend::Opencode,
            source,
        })?;
    Ok(agents
        .into_iter()
        .filter(|agent| agent.mode == "primary" && !agent.hidden && !agent.id.is_empty())
        .map(|agent| DefaultOption {
            label: if agent.name.is_empty() {
                agent.id.clone()
            } else {
                agent.name
            },
            value: agent.id,
            detail: agent.description,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("warte-defaults-{label}-{}", std::process::id()));
        if dir.exists() {
            std::fs::remove_dir_all(&dir).expect("clean old scratch");
        }
        std::fs::create_dir_all(&dir).expect("make scratch");
        dir
    }

    #[test]
    fn claude_settings_preserves_other_keys_and_clears_on_none() {
        let dir = scratch("claude");
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            r#"{"env":{"FOO":"bar"},"permissions":{"allow":["Bash(ls)"]}}"#,
        )
        .expect("write");

        write_default_at::<Claude>(
            &path,
            ProgramDefaultChange::Model(Some("sonnet".to_owned())),
        )
        .expect("set model");
        write_default_at::<Claude>(
            &path,
            ProgramDefaultChange::Mode(Some("acceptEdits".to_owned())),
        )
        .expect("set mode");
        assert_eq!(
            read_saved_at::<Claude>(&path).expect("read"),
            (Some("sonnet".to_owned()), Some("acceptEdits".to_owned()))
        );

        let raw = std::fs::read_to_string(&path).expect("raw");
        assert!(raw.contains(r#""env":{"FOO":"bar"}"#), "{raw}");
        assert!(raw.contains("\"Bash(ls)\""), "{raw}");

        write_default_at::<Claude>(&path, ProgramDefaultChange::Model(None)).expect("clear model");
        write_default_at::<Claude>(&path, ProgramDefaultChange::Mode(None)).expect("clear mode");
        assert_eq!(read_saved_at::<Claude>(&path).expect("read"), (None, None));
        let raw = std::fs::read_to_string(&path).expect("raw");
        assert!(raw.contains("\"Bash(ls)\""), "{raw}");
        assert!(!raw.contains("defaultMode"), "{raw}");
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[tokio::test]
    async fn changes_sent_together_all_land_and_are_each_answered() {
        let dir = scratch("keeper");
        let (changes, taken) = mpsc::channel(8);
        let keeper = tokio::spawn(keep_program_defaults(
            ClaudeHome::moved_to(dir.clone()),
            taken,
        ));
        let (outbox, mut told) = mpsc::channel(8);
        let first = ActId::default().next();
        let second = first.next();
        for (request, change) in [
            (
                first,
                ProgramDefaultChange::Model(Some("sonnet".to_owned())),
            ),
            (
                second,
                ProgramDefaultChange::Mode(Some("acceptEdits".to_owned())),
            ),
        ] {
            changes
                .send(DefaultChange {
                    backend: Backend::Claude,
                    change,
                    request,
                    outbox: outbox.clone(),
                })
                .await
                .expect("the keeper listens");
        }
        drop(changes);
        keeper.await.expect("the keeper ends");
        for request in [first, second] {
            assert_eq!(
                told.recv().await,
                Some(FromDaemon::Done {
                    request,
                    result: Ok(())
                })
            );
        }
        assert_eq!(
            read_saved_at::<Claude>(&dir.join("settings.json")).expect("read"),
            (Some("sonnet".to_owned()), Some("acceptEdits".to_owned()))
        );
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn claude_settings_change_only_where_the_key_is() {
        let dir = scratch("claude-order");
        let path = dir.join("settings.json");
        let written = "{\n    \"theme\": \"dark\",\n    \"model\": \"opus\",\n    \"env\": { \"ZED\": \"1\", \"ALPHA\": \"2\" },\n    \"cleanupPeriodDays\": 30\n}\n";
        std::fs::write(&path, written).expect("write");

        write_default_at::<Claude>(
            &path,
            ProgramDefaultChange::Model(Some("sonnet".to_owned())),
        )
        .expect("set model");

        let raw = std::fs::read_to_string(&path).expect("raw");
        assert_eq!(raw, written.replace("\"opus\"", "\"sonnet\""));
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn claude_settings_keep_the_order_of_their_keys() {
        let dir = scratch("claude-key-order");
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            r#"{"theme":"dark","env":{"ZED":"1","ALPHA":"2"},"cleanupPeriodDays":30}"#,
        )
        .expect("write");

        write_default_at::<Claude>(
            &path,
            ProgramDefaultChange::Model(Some("sonnet".to_owned())),
        )
        .expect("set model");

        let raw = std::fs::read_to_string(&path).expect("raw");
        let at = |key: &str| raw.find(key).unwrap_or_else(|| panic!("{key} in {raw}"));
        assert!(at("\"theme\"") < at("\"env\""), "{raw}");
        assert!(at("\"env\"") < at("\"cleanupPeriodDays\""), "{raw}");
        assert!(at("\"ZED\"") < at("\"ALPHA\""), "{raw}");
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn agy_settings_preserves_trusted_workspaces() {
        let dir = scratch("agy");
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"trustedWorkspaces":["/work/app"]}"#).expect("write");

        write_default_at::<Agy>(
            &path,
            ProgramDefaultChange::Model(Some("Gemini 4 Neon (Medium)".to_owned())),
        )
        .expect("set model");
        write_default_at::<Agy>(&path, ProgramDefaultChange::Mode(Some("plan".to_owned())))
            .expect("set mode");
        assert_eq!(
            read_saved_at::<Agy>(&path).expect("read"),
            (
                Some("Gemini 4 Neon (Medium)".to_owned()),
                Some("plan".to_owned())
            )
        );
        let raw = std::fs::read_to_string(&path).expect("raw");
        assert!(raw.contains("/work/app"), "{raw}");

        // Choosing Default writes `"agentMode": ""` (matching agy's `/config`), which reads back
        // as `"default"`, whereas clearing it removes the key so agy defaults to Auto.
        write_default_at::<Agy>(
            &path,
            ProgramDefaultChange::Mode(Some("default".to_owned())),
        )
        .expect("set default mode");
        let raw = std::fs::read_to_string(&path).expect("raw");
        assert!(raw.contains(r#""agentMode": """#), "{raw}");
        assert_eq!(
            read_saved_at::<Agy>(&path).expect("read").1.as_deref(),
            Some("default")
        );

        write_default_at::<Agy>(&path, ProgramDefaultChange::Mode(None)).expect("clear mode");
        assert_eq!(read_saved_at::<Agy>(&path).expect("read").1, None);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn agy_startup_mode_matches_cli_defaults() {
        assert_eq!(agy_startup_mode_from(&AgyUserSettings::default()), "auto");
        assert_eq!(
            agy_startup_mode_from(&AgyUserSettings {
                tool_permission: Some("strict".to_owned()),
                ..AgyUserSettings::default()
            }),
            "default"
        );
        assert_eq!(
            agy_startup_mode_from(&AgyUserSettings {
                agent_mode: Some(String::new()),
                ..AgyUserSettings::default()
            }),
            "default"
        );
        assert_eq!(
            agy_startup_mode_from(&AgyUserSettings {
                agent_mode: Some("accept-edits".to_owned()),
                ..AgyUserSettings::default()
            }),
            "accept-edits"
        );
    }

    #[test]
    fn opencode_jsonc_keeps_its_comments_when_changed() {
        let dir = scratch("opencode");
        let path = dir.join("opencode.jsonc");
        std::fs::write(
            &path,
            "// User comment\n{\n  \"$schema\": \"https://opencode.ai/config.json\", /* why */\n  \"model\": \"opencode/big-pickle\"\n}\n",
        )
        .expect("write");

        assert_eq!(
            read_saved_at::<Opencode>(&path).expect("reads commented jsonc"),
            (Some("opencode/big-pickle".to_owned()), None)
        );
        write_default_at::<Opencode>(&path, ProgramDefaultChange::Mode(Some("plan".to_owned())))
            .expect("set mode");
        assert_eq!(
            read_saved_at::<Opencode>(&path).expect("read"),
            (
                Some("opencode/big-pickle".to_owned()),
                Some("plan".to_owned())
            )
        );
        let raw = std::fs::read_to_string(&path).expect("raw");
        assert!(raw.starts_with("// User comment\n"), "{raw}");
        assert!(raw.contains("/* why */"), "{raw}");

        // A URL's `//` isn't a comment.
        std::fs::write(
            &path,
            r#"{"$schema":"https://opencode.ai/config.json","compaction":{"auto":false}}"#,
        )
        .expect("write plain");
        write_default_at::<Opencode>(
            &path,
            ProgramDefaultChange::Model(Some("opencode/big-pickle".to_owned())),
        )
        .expect("set model");
        write_default_at::<Opencode>(&path, ProgramDefaultChange::Mode(Some("plan".to_owned())))
            .expect("set mode");
        assert_eq!(
            read_saved_at::<Opencode>(&path).expect("read"),
            (
                Some("opencode/big-pickle".to_owned()),
                Some("plan".to_owned())
            )
        );
        let raw = std::fs::read_to_string(&path).expect("raw");
        assert!(raw.contains("https://opencode.ai/config.json"), "{raw}");
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn cli_parsers_extract_models_and_primary_agents() {
        let agy = parse_agy_models(
            "Fetching available models...\ngemini-4-neon-medium\tGemini 4 Neon (Medium)\n",
        );
        assert_eq!(
            agy,
            vec![DefaultOption {
                value: "Gemini 4 Neon (Medium)".to_owned(),
                label: "Gemini 4 Neon (Medium)".to_owned(),
                detail: "gemini-4-neon-medium".to_owned(),
            }]
        );

        let oc_models = parse_opencode_models("opencode/big-pickle\nnot-a-model\n");
        assert_eq!(oc_models.len(), 1);
        assert_eq!(
            oc_models.first().map(|opt| opt.value.as_str()),
            Some("opencode/big-pickle")
        );

        let oc_agents = parse_opencode_agents(
            r#"[
                {"id":"build","name":"Build","description":"Default","mode":"primary","hidden":false},
                {"id":"explore","name":"Explore","description":"Sub","mode":"subagent","hidden":false},
                {"id":"hidden","name":"Hidden","description":"No","mode":"primary","hidden":true}
            ]"#,
        )
        .expect("agents");
        assert_eq!(oc_agents.len(), 1);
        assert_eq!(
            oc_agents.first().map(|opt| opt.value.as_str()),
            Some("build")
        );
    }

    /// Lines as `cursor-agent --list-models` printed them (2026.12.10), a zero-width space
    /// pair after one name included.
    #[test]
    fn cursor_models_are_read_from_its_list() {
        let listed = parse_cursor_models(
            "Available models\n\nauto - Auto (default)\ngpt-5.3-codex - Codex 5.3\n\
             grok-4.7-low-fast - Grok 4.7 Low Fast\u{200b}\u{200b}\n",
        );
        let read: Vec<(&str, &str)> = listed
            .iter()
            .map(|option| (option.value.as_str(), option.label.as_str()))
            .collect();
        assert_eq!(
            read,
            [
                ("auto", "Auto (default)"),
                ("gpt-5.3-codex", "Codex 5.3"),
                ("grok-4.7-low-fast", "Grok 4.7 Low Fast"),
            ]
        );
    }

    /// Cursor's CLI writes its default model as an object; Warte reads its id and writes
    /// nothing.
    #[test]
    fn cursor_s_default_model_is_read_and_left_as_it_is() {
        let dir = scratch("cursor");
        let path = dir.join("cli-config.json");
        let written = r#"{"version":1,"model":{"modelId":"gpt-5.3-codex","displayName":"Codex 5.3"},"hasChangedDefaultModel":true,"approvalMode":"allowlist"}"#;
        std::fs::write(&path, written).expect("write");
        assert_eq!(
            read_saved_at::<Cursor>(&path).expect("read"),
            (Some("gpt-5.3-codex".to_owned()), None)
        );
        assert!(matches!(
            write_default_at::<Cursor>(&path, ProgramDefaultChange::Model(Some("auto".to_owned()))),
            Err(ProgramDefaultError::KeptByProgram(Backend::Cursor))
        ));
        assert_eq!(std::fs::read_to_string(&path).expect("read"), written);
        std::fs::remove_dir_all(&dir).expect("scratch cleaned");
    }
}
