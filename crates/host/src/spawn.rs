//! Starting `claude` for the daemon, its command line made from typed values alone.

use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;

use tokio::process::{Child, Command};

use crate::provider::{Conversation, FolderConfiguration, Launch, SignInWith};
use crate::sessions::MessagingName;

/// Set by Claude Code for its own children. Launched from inside a Claude Code session, the
/// child would take them as its own and think itself nested.
pub(crate) const INHERITED_SESSION: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SSE_PORT",
    "CLAUDE_PID",
    "CLAUDE_EFFORT",
];

/// `CREATE_NO_WINDOW`: a console program gets a console that isn't shown.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Returns a command for `program` that opens no console window on Windows, whether wartend
/// starts it or a window with no console of its own (`--standalone`).
#[cfg(windows)]
pub(crate) fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

/// Returns a command for `program` that opens no console window on Windows, whether wartend
/// starts it or a window with no console of its own (`--standalone`).
#[cfg(not(windows))]
pub(crate) fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    Command::new(program)
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0} isn't a folder to work in")]
    NoFolder(PathBuf),
    #[error("{0:?} isn't a model's name")]
    NoModel(String),
    #[error(
        "couldn't start claude: {0}. Is Claude Code installed and `claude` on PATH? CLAUDE_BIN can name it."
    )]
    Start(#[source] std::io::Error),
    #[error("couldn't start Warte's adapter for an ACP agent: {0}")]
    Adapter(#[source] std::io::Error),
    #[error("sessions of ACP agents can't be copied yet, only continued")]
    AcpFork,
    #[error("no Anthropic API key is kept: add one in Warte's settings")]
    NoApiKey,
    #[error("couldn't read the Anthropic API key: {0}")]
    Keyring(#[source] crate::keyring::Error),
    #[error("agy and opencode sign in themselves, not with an Anthropic API key")]
    AcpApiKey,
    #[error(
        "{} has no option to start without the folder's own settings: trust the folder first",
        .0.program()
    )]
    ReadsFolderSettings(crate::provider::Backend),
}

/// A started process, its pipes still in it. Dropped, it is killed.
#[derive(Debug)]
pub struct Spawned {
    pub child: Child,
    /// The canonicalized folder the process runs in.
    pub cwd: PathBuf,
}

/// A [`Launch`] whose folder, trust policy, and sign-in mode have been verified; only
/// [`CheckedLaunch::check`] makes one, and [`spawn`] takes nothing else.
#[derive(Debug)]
pub struct CheckedLaunch {
    launch: Launch,
    cwd: PathBuf,
}

impl CheckedLaunch {
    /// Checks that `launch`'s folder exists, its program can honor `folder_configuration`, and
    /// its sign-in mode is supported.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NoFolder`], [`Error::ReadsFolderSettings`], or [`Error::AcpApiKey`].
    pub fn check(launch: Launch) -> Result<Self, Error> {
        let cwd = dunce::canonicalize(&launch.cwd)
            .ok()
            .filter(|cwd| cwd.is_dir())
            .ok_or_else(|| Error::NoFolder(launch.cwd.clone()))?;
        if launch.folder_configuration == FolderConfiguration::Skipped
            && !launch.backend.skips_folder_settings()
        {
            return Err(Error::ReadsFolderSettings(launch.backend));
        }
        if launch.sign_in == SignInWith::ApiKey
            && !launch.backend.capabilities(launch.sign_in).api_key_sign_in
        {
            return Err(Error::AcpApiKey);
        }
        Ok(Self { launch, cwd })
    }
}

/// Starts the process; `runtime` is the daemon's, which the process's pipes and exit are waited
/// on with.
pub fn spawn(checked: CheckedLaunch, runtime: &tokio::runtime::Handle) -> Result<Spawned, Error> {
    let CheckedLaunch { launch, cwd } = checked;
    if launch.backend.is_acp() {
        return spawn_acp(&launch, &cwd, runtime);
    }
    let mut command = command(crate::claude::program());
    command.args([
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        // Echoes what reaches the session's inbox from other sessions, which is shown; the
        // window's own messages come back too, and are left out.
        "--replay-user-messages",
        // Permission requests come to the window as `can_use_tool` control requests.
        "--permission-prompt-tool",
        "stdio",
    ]);
    // One argument each: the CLI takes an option's value only if it doesn't look like an
    // option. The ids are UUIDs, checked as they were read or made.
    match &launch.conversation {
        Conversation::New(id) => {
            command.arg(format!("--session-id={id}"));
        }
        Conversation::Continue(id) => {
            command.arg(format!("--resume={id}"));
        }
        Conversation::Fork { of, id } => {
            command.args([
                format!("--resume={of}"),
                "--fork-session".to_owned(),
                format!("--session-id={id}"),
            ]);
        }
    }
    let name = MessagingName::of(launch.conversation.id(), &cwd);
    command.arg(format!("--name={name}"));
    // The terminal's Claude Code turns Claude in Chrome on by `.claude.json`'s default, which
    // `claude -p` passes over: we say it, so a session here has the browser it has there.
    if crate::sessions::ClaudeHome::of_user()
        .and_then(|home| home.read_global_config())
        .is_some_and(|claude| claude.chrome_by_default)
    {
        command.arg("--chrome");
    }
    if let Some(model) = &launch.model {
        command.arg(format!("--model={}", model_name(model)?));
    }
    if let Some(instruction) = launch
        .reply_language
        .and_then(crate::tts::SpeechLanguage::reply_instruction)
    {
        command.args(["--append-system-prompt", instruction]);
    }
    match launch.folder_configuration {
        // Whether Claude Code also applies the folder's permission rules is its own record's
        // (`~/.claude.json`), which the window asks you about (`Act::TrustForClaudeCode`).
        FolderConfiguration::Read => {}
        FolderConfiguration::Skipped => {
            command.args(["--setting-sources=user", "--strict-mcp-config"]);
        }
    }
    for name in INHERITED_SESSION {
        command.env_remove(name);
    }
    match launch.sign_in {
        SignInWith::Account => {}
        // Claude Code takes the key from its environment, before the user's own sign-in. This
        // runs on a thread of its own (see `daemon`), which may wait on the keyring.
        SignInWith::ApiKey => {
            let key = runtime
                .block_on(crate::keyring::load())
                .map_err(Error::Keyring)?
                .ok_or(Error::NoApiKey)?;
            command.env("ANTHROPIC_API_KEY", key.as_str());
        }
    }
    command
        .current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // The child's pipes are made with the daemon's runtime.
    let _in_runtime = runtime.enter();
    Ok(Spawned {
        child: command.spawn().map_err(Error::Start)?,
        cwd,
    })
}

/// Starts an ACP agent's session in Warte's own adapter (see [`crate::acp`]). It runs the
/// agent's ACP command, speaks stream-json to the daemon as `claude` does, serves the
/// session's inbox, publishes its record and carries its messages.
fn spawn_acp(
    launch: &Launch,
    cwd: &Path,
    runtime: &tokio::runtime::Handle,
) -> Result<Spawned, Error> {
    let program = std::env::current_exe().map_err(Error::Adapter)?;
    let mut command = command(program);
    command.arg(crate::acp::ADAPTER_FLAG);
    // The backend's own name, which the adapter's `--agent` takes.
    command.arg(format!("--agent={}", <&'static str>::from(launch.backend)));
    command.arg(format!("--cwd={}", cwd.display()));
    match &launch.conversation {
        Conversation::New(id) => command.arg(format!("--session-id={id}")),
        Conversation::Continue(id) => command.arg(format!("--resume={id}")),
        Conversation::Fork { of, id } => {
            if !launch.backend.capabilities(launch.sign_in).fork {
                return Err(Error::AcpFork);
            }
            command
                .arg(format!("--fork={of}"))
                .arg(format!("--session-id={id}"))
        }
    };
    if let Some(model) = &launch.model {
        command.arg(format!("--model={}", model_name(model)?));
    }
    if let crate::provider::Origin::Session { parent } = &launch.origin {
        command.arg(format!("--spawned-by={parent}"));
    }
    if let Some(code) = launch
        .reply_language
        .and_then(crate::tts::SpeechLanguage::iso_code)
    {
        command.arg(format!("--reply-language={code}"));
    }
    // A folder you haven't trusted: its own configuration is left out.
    if launch.folder_configuration == FolderConfiguration::Skipped {
        match launch.backend {
            crate::provider::Backend::Opencode => {
                command.env("OPENCODE_DISABLE_PROJECT_CONFIG", "1");
            }
            // agy and Cursor's CLI are refused in `spawn`; Claude Code isn't started here.
            crate::provider::Backend::Claude
            | crate::provider::Backend::Agy
            | crate::provider::Backend::Cursor => {}
        }
    }
    for variable in INHERITED_SESSION {
        command.env_remove(variable);
    }
    command
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let _in_runtime = runtime.enter();
    Ok(Spawned {
        child: command.spawn().map_err(Error::Adapter)?,
        cwd: cwd.to_path_buf(),
    })
}

/// Checks a model's name or alias as the programs take them (`opus`, `claude-sonnet-5-5[1m]`,
/// opencode's `opencode/big-pickle`), refusing anything that could be read as more than that.
fn model_name(model: &str) -> Result<&str, Error> {
    let fits = !model.is_empty()
        && model.len() <= 100
        && !model.starts_with('-')
        && model
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "._:-[]/".contains(character));
    if fits {
        Ok(model)
    } else {
        Err(Error::NoModel(model.to_owned()))
    }
}

impl From<Error> for crate::ipc::StartFailure {
    fn from(error: Error) -> Self {
        match error {
            Error::NoFolder(path) => Self::NoFolder(path),
            Error::NoModel(model) => Self::NoModel(model),
            Error::Start(source) => Self::Start(source.to_string()),
            error @ (Error::Adapter(_) | Error::AcpFork) => Self::Acp(error.to_string()),
            error @ (Error::NoApiKey | Error::Keyring(_) | Error::AcpApiKey) => {
                Self::ApiKey(error.to_string())
            }
            Error::ReadsFolderSettings(_) => Self::Refused(crate::ipc::Refused::FolderNotTrusted),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_model_names_pass() {
        assert!(model_name("opus").is_ok());
        assert!(model_name("claude-sonnet-5-5[1m]").is_ok());
        assert!(model_name("opencode/big-pickle").is_ok());
        assert!(model_name("--dangerously-skip-permissions").is_err());
        assert!(model_name("haiku; rm -rf ~").is_err());
        assert!(model_name("").is_err());
    }

    #[test]
    fn a_program_that_reads_the_folders_settings_anyway_isnt_started_without_them() {
        use crate::provider::{Backend, Conversation, Origin};
        let launch = |backend| Launch {
            backend,
            cwd: std::env::temp_dir(),
            conversation: Conversation::New(crate::ids::SessionId::new_random()),
            model: None,
            folder_configuration: FolderConfiguration::Skipped,
            sign_in: SignInWith::Account,
            origin: Origin::User,
            reply_language: None,
        };
        for backend in [Backend::Agy, Backend::Cursor] {
            assert!(
                matches!(
                    CheckedLaunch::check(launch(backend)),
                    Err(Error::ReadsFolderSettings(refused)) if refused == backend
                ),
                "{backend:?}"
            );
        }
    }

    #[test]
    fn opencode_and_agy_allow_fork_while_cursor_refuses_it() {
        assert!(crate::provider::Backend::Opencode.can_fork());
        assert!(crate::provider::Backend::Agy.can_fork());
        assert!(!crate::provider::Backend::Cursor.can_fork());
    }
}
