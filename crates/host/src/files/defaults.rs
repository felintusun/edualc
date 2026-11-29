//! Each program's own default model and mode, read from and written to its own settings file,
//! with the choices asked from the program at runtime.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::app::PermissionMode;
use crate::external::acp::{AgyUserSettings, OpencodeAgentInfo, OpencodeUserSettings};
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
        source: serde_json::Error,
    },
    #[error("{0} contains comments; edit it by hand so they aren't lost")]
    CommentsInJsonc(PathBuf),
    #[error("couldn't encode settings: {0}")]
    Encode(#[source] serde_json::Error),
    #[error("couldn't write {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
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
}

/// Reads `backend`'s own default model and mode from its settings file and asks the program for
/// the choices it offers.
pub(crate) async fn read_program_defaults(claude: ClaudeHome, backend: Backend) -> ProgramDefaults {
    let available = crate::usage::is_available(backend);
    if !available {
        return ProgramDefaults {
            backend,
            available: false,
            model: None,
            models: Vec::new(),
            mode: None,
            modes: Vec::new(),
            note: None,
        };
    }
    let mut notes = Vec::new();
    let (model, mode) =
        match tokio::task::spawn_blocking(move || read_saved(&claude, backend)).await {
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
    let (models, modes) = match backend {
        Backend::Claude => {
            let models = match probe_claude_models().await {
                Ok(models) => models,
                Err(error) => {
                    notes.push(error.to_string());
                    Vec::new()
                }
            };
            (models, claude_modes())
        }
        Backend::Agy => {
            let models = match probe_agy_models().await {
                Ok(models) => models,
                Err(error) => {
                    notes.push(error.to_string());
                    Vec::new()
                }
            };
            (models, agy_modes())
        }
        Backend::Opencode => {
            let (models_res, modes_res) =
                tokio::join!(probe_opencode_models(), probe_opencode_agents());
            let models = match models_res {
                Ok(models) => models,
                Err(error) => {
                    notes.push(error.to_string());
                    Vec::new()
                }
            };
            let modes = match modes_res {
                Ok(modes) => modes,
                Err(error) => {
                    notes.push(error.to_string());
                    Vec::new()
                }
            };
            (models, modes)
        }
    };
    let note = (!notes.is_empty()).then(|| notes.join(" "));
    ProgramDefaults {
        backend,
        available: true,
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
        Backend::Claude => write_claude_default(&claude_settings_path(claude), change),
        Backend::Agy => write_agy_default(&agy_settings_path()?, change),
        Backend::Opencode => write_opencode_default(&opencode_settings_path()?, change),
    }
}

fn claude_settings_path(claude: &ClaudeHome) -> PathBuf {
    claude.user_settings()
}

fn agy_settings_path() -> Result<PathBuf, ProgramDefaultError> {
    let home = dirs::home_dir().ok_or(ProgramDefaultError::NoFolder)?;
    Ok(home
        .join(".gemini")
        .join("antigravity-cli")
        .join("settings.json"))
}

fn opencode_settings_path() -> Result<PathBuf, ProgramDefaultError> {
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

fn read_saved(
    claude: &ClaudeHome,
    backend: Backend,
) -> Result<(Option<String>, Option<String>), ProgramDefaultError> {
    match backend {
        Backend::Claude => read_claude_saved(&claude_settings_path(claude)),
        Backend::Agy => read_agy_saved(&agy_settings_path()?),
        Backend::Opencode => read_opencode_saved(&opencode_settings_path()?),
    }
}

fn read_text(path: &Path) -> Result<Option<String>, ProgramDefaultError> {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.len() > SETTINGS_BYTES => {
            Err(ProgramDefaultError::TooLarge(path.to_path_buf()))
        }
        Ok(_) => {
            std::fs::read_to_string(path)
                .map(Some)
                .map_err(|source| ProgramDefaultError::Read {
                    path: path.to_path_buf(),
                    source,
                })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ProgramDefaultError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), ProgramDefaultError> {
    let mut encoded = serde_json::to_string_pretty(value).map_err(ProgramDefaultError::Encode)?;
    encoded.push('\n');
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

fn read_claude_saved(path: &Path) -> Result<(Option<String>, Option<String>), ProgramDefaultError> {
    let Some(text) = read_text(path)? else {
        return Ok((None, None));
    };
    let settings: ClaudeUserSettings =
        serde_json::from_str(&text).map_err(|source| ProgramDefaultError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
    let mode = settings
        .permissions
        .and_then(|permissions| clean(permissions.default_mode));
    Ok((clean(settings.model), mode))
}

fn write_claude_default(
    path: &Path,
    change: ProgramDefaultChange,
) -> Result<(), ProgramDefaultError> {
    let mut settings = match read_text(path)? {
        Some(text) => serde_json::from_str::<ClaudeUserSettings>(&text).map_err(|source| {
            ProgramDefaultError::Parse {
                path: path.to_path_buf(),
                source,
            }
        })?,
        None => ClaudeUserSettings::default(),
    };
    match change {
        ProgramDefaultChange::Model(model) => settings.model = clean(model),
        ProgramDefaultChange::Mode(mode) => {
            let mode = clean(mode);
            let mut permissions = settings.permissions.unwrap_or_default();
            permissions.default_mode = mode;
            settings.permissions =
                if permissions.default_mode.is_none() && permissions.rest.is_empty() {
                    None
                } else {
                    Some(permissions)
                };
        }
    }
    write_json(path, &settings)
}

fn read_agy_saved(path: &Path) -> Result<(Option<String>, Option<String>), ProgramDefaultError> {
    let Some(text) = read_text(path)? else {
        return Ok((None, None));
    };
    let settings: AgyUserSettings =
        serde_json::from_str(&text).map_err(|source| ProgramDefaultError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
    Ok((clean(settings.model), clean(settings.agent_mode)))
}

fn write_agy_default(path: &Path, change: ProgramDefaultChange) -> Result<(), ProgramDefaultError> {
    let mut settings = match read_text(path)? {
        Some(text) => serde_json::from_str::<AgyUserSettings>(&text).map_err(|source| {
            ProgramDefaultError::Parse {
                path: path.to_path_buf(),
                source,
            }
        })?,
        None => AgyUserSettings::default(),
    };
    match change {
        ProgramDefaultChange::Model(model) => settings.model = clean(model),
        ProgramDefaultChange::Mode(mode) => settings.agent_mode = clean(mode),
    }
    write_json(path, &settings)
}

fn read_opencode_saved(
    path: &Path,
) -> Result<(Option<String>, Option<String>), ProgramDefaultError> {
    let Some(text) = read_text(path)? else {
        return Ok((None, None));
    };
    let stripped = strip_jsonc_comments(&text);
    let settings: OpencodeUserSettings =
        serde_json::from_str(&stripped).map_err(|source| ProgramDefaultError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
    Ok((clean(settings.model), clean(settings.default_agent)))
}

fn write_opencode_default(
    path: &Path,
    change: ProgramDefaultChange,
) -> Result<(), ProgramDefaultError> {
    let mut settings = match read_text(path)? {
        Some(text) => {
            if has_jsonc_comments(&text) {
                return Err(ProgramDefaultError::CommentsInJsonc(path.to_path_buf()));
            }
            serde_json::from_str::<OpencodeUserSettings>(&text).map_err(|source| {
                ProgramDefaultError::Parse {
                    path: path.to_path_buf(),
                    source,
                }
            })?
        }
        None => OpencodeUserSettings::default(),
    };
    match change {
        ProgramDefaultChange::Model(model) => settings.model = clean(model),
        ProgramDefaultChange::Mode(mode) => settings.default_agent = clean(mode),
    }
    write_json(path, &settings)
}

/// Returns whether `text` contains `//` or `/*` JSONC comments outside string literals.
fn has_jsonc_comments(text: &str) -> bool {
    strip_jsonc_comments(text) != text
}

/// Strips `//` line comments and `/* */` block comments outside JSON string literals.
fn strip_jsonc_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(character) = chars.next() {
        if in_string {
            out.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        if character == '"' {
            in_string = true;
            out.push(character);
        } else if character == '/' && chars.peek() == Some(&'/') {
            chars.next();
            for next in chars.by_ref() {
                if next == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if character == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut prev_star = false;
            for next in chars.by_ref() {
                if prev_star && next == '/' {
                    break;
                }
                prev_star = next == '*';
            }
        } else {
            out.push(character);
        }
    }
    out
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

fn agy_modes() -> Vec<DefaultOption> {
    [
        ("default", "Default", "Asks before edits and commands"),
        (
            "accept-edits",
            "Accept edits",
            "Edits without asking, asks before commands",
        ),
        ("auto", "Auto", "Approves edits and safe sandboxed commands"),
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
    let mut command = Command::new(crate::claude::program());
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
        .current_dir(std::env::temp_dir())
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

/// Runs `backend`'s program with `args`, and returns what it printed.
async fn run_cli(backend: Backend, args: &[&str]) -> Result<String, ProbeError> {
    let mut command = Command::new(<&'static str>::from(backend));
    command
        .args(args)
        .current_dir(std::env::temp_dir())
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
            std::env::temp_dir().join(format!("edualc-defaults-{label}-{}", std::process::id()));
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

        write_claude_default(
            &path,
            ProgramDefaultChange::Model(Some("sonnet".to_owned())),
        )
        .expect("set model");
        write_claude_default(
            &path,
            ProgramDefaultChange::Mode(Some("acceptEdits".to_owned())),
        )
        .expect("set mode");
        assert_eq!(
            read_claude_saved(&path).expect("read"),
            (Some("sonnet".to_owned()), Some("acceptEdits".to_owned()))
        );

        let raw = std::fs::read_to_string(&path).expect("raw");
        assert!(raw.contains("\"FOO\": \"bar\""), "{raw}");
        assert!(raw.contains("\"Bash(ls)\""), "{raw}");

        write_claude_default(&path, ProgramDefaultChange::Model(None)).expect("clear model");
        write_claude_default(&path, ProgramDefaultChange::Mode(None)).expect("clear mode");
        assert_eq!(read_claude_saved(&path).expect("read"), (None, None));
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
            read_claude_saved(&dir.join("settings.json")).expect("read"),
            (Some("sonnet".to_owned()), Some("acceptEdits".to_owned()))
        );
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn agy_settings_preserves_trusted_workspaces() {
        let dir = scratch("agy");
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"trustedWorkspaces":["/work/app"]}"#).expect("write");

        write_agy_default(
            &path,
            ProgramDefaultChange::Model(Some("Gemini 4 Neon (Medium)".to_owned())),
        )
        .expect("set model");
        write_agy_default(&path, ProgramDefaultChange::Mode(Some("plan".to_owned())))
            .expect("set mode");
        assert_eq!(
            read_agy_saved(&path).expect("read"),
            (
                Some("Gemini 4 Neon (Medium)".to_owned()),
                Some("plan".to_owned())
            )
        );
        let raw = std::fs::read_to_string(&path).expect("raw");
        assert!(raw.contains("/work/app"), "{raw}");
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn opencode_jsonc_reads_with_comments_and_refuses_to_clobber_them() {
        let dir = scratch("opencode");
        let path = dir.join("opencode.jsonc");
        std::fs::write(
            &path,
            "// User comment\n{\"$schema\":\"https://opencode.ai/config.json\",\"model\":\"opencode/big-pickle\"}\n",
        )
        .expect("write");

        assert_eq!(
            read_opencode_saved(&path).expect("reads commented jsonc"),
            (Some("opencode/big-pickle".to_owned()), None)
        );
        assert!(matches!(
            write_opencode_default(&path, ProgramDefaultChange::Mode(Some("plan".to_owned()))),
            Err(ProgramDefaultError::CommentsInJsonc(_))
        ));

        // Plain JSON inside .jsonc updates cleanly while keeping URLs with `//` intact.
        std::fs::write(
            &path,
            r#"{"$schema":"https://opencode.ai/config.json","compaction":{"auto":false}}"#,
        )
        .expect("write plain");
        write_opencode_default(
            &path,
            ProgramDefaultChange::Model(Some("opencode/big-pickle".to_owned())),
        )
        .expect("set model");
        write_opencode_default(&path, ProgramDefaultChange::Mode(Some("plan".to_owned())))
            .expect("set mode");
        assert_eq!(
            read_opencode_saved(&path).expect("read"),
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
}
