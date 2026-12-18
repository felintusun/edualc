//! The window and its daemon over a Unix socket in a folder of the user's alone (on Windows, a
//! named pipe only the user may open), each peer checked as it connects; messages are
//! COBS-framed postcard of at most [`MAX_MESSAGE`].

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use web_time::SystemTime;

mod frame;
#[cfg(test)]
pub(crate) mod generate;
pub use frame::{Deframer, Error, HEARTBEAT, MAX_FRAME, deframe, frame};
#[cfg(windows)]
mod pipe;
#[cfg(unix)]
mod socket;
#[cfg(windows)]
pub use pipe::{
    AsyncChannel, Channel, Folder, Instance, Listener, Writing, private_pipe, recv, send,
    server_of, users_client,
};
#[cfg(unix)]
pub use socket::{AsyncChannel, Channel, Folder, Listener, Writing, recv, runtime_dir, send};

#[cfg(not(target_arch = "wasm32"))]
pub mod bluetooth;
mod code;
mod device;
pub mod pairing;
#[cfg(not(target_arch = "wasm32"))]
pub mod pake;
#[cfg(not(target_arch = "wasm32"))]
pub mod servers;
#[cfg(not(target_arch = "wasm32"))]
pub mod stream;
#[cfg(not(target_arch = "wasm32"))]
pub mod tls;
mod token;
#[cfg(not(target_arch = "wasm32"))]
pub mod ws;
pub use code::{NotAShortCode, NotASlot, ShortCode, Slot};
pub use device::{
    Device, DeviceId, DeviceName, DevicesRefused, Invited, NotADeviceName, TransportKind,
};
pub use token::{
    Admission, Auth, Join, JoinCode, Joined, OPENING_REFUSED, Opening, Pair, PairAnswer,
    PairOutcome, PairProof, PairRefused, PakeMessage, Token,
};

use crate::decode::{Picture, Refusal};
use crate::external::wire::SubagentTask;
use crate::ids::SessionId;
use crate::provider::Launch;
use crate::sessions::{LiveSession, ProjectInfo, Saved, SessionInfo, Worktree};
use crate::settings::Settings;

/// The largest message either side sends; a larger one means a broken or hostile peer. Text is
/// cut to fit (see [`chunks`]), but an answer to a read is one message, and a thousand sessions
/// fill one well past 64 KiB.
pub const MAX_MESSAGE: usize = 1024 * 1024;
/// The most text one message carries, leaving room for the rest of the message. A longer line
/// goes in several.
pub const MAX_CHUNK: usize = MAX_MESSAGE - 1024;
/// The longest line kept of a process's output or a window's input.
pub const MAX_LINE: usize = 32 * 1024 * 1024;

/// Splits a byte stream, such as a process's output, into lines as it is read. A line longer
/// than [`MAX_LINE`] is replaced by a note that it was dropped.
#[derive(Debug, Default)]
pub struct LineSplitter {
    buffer: Vec<u8>,
    /// Set while passing over a line too long to keep, up to its end.
    skipping: bool,
}

impl LineSplitter {
    /// Returns the whole lines that `bytes` complete.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        for piece in bytes.split_inclusive(|&byte| byte == b'\n') {
            let ends = piece.last() == Some(&b'\n');
            if !self.skipping {
                self.buffer.extend_from_slice(piece);
                if self.buffer.len() > MAX_LINE {
                    self.buffer.clear();
                    self.skipping = true;
                }
            }
            if ends {
                if self.skipping {
                    self.skipping = false;
                    lines.push(format!("[a line over {MAX_LINE} bytes, left out]"));
                } else {
                    let line = std::mem::take(&mut self.buffer);
                    lines.push(
                        String::from_utf8_lossy(&line)
                            .trim_end_matches('\n')
                            .to_owned(),
                    );
                }
            }
        }
        lines
    }

    /// Returns what is left at the end of the stream, as a last line.
    pub fn finish(&mut self) -> Option<String> {
        let rest = std::mem::take(&mut self.buffer);
        (!rest.is_empty()).then(|| String::from_utf8_lossy(&rest).into_owned())
    }
}

/// Joins lines again from the pieces they were sent in, up to [`MAX_LINE`].
#[derive(Debug)]
pub struct Assembler<K: Eq + std::hash::Hash> {
    partial: std::collections::HashMap<K, String>,
}

impl<K: Eq + std::hash::Hash> Default for Assembler<K> {
    fn default() -> Self {
        Self {
            partial: std::collections::HashMap::new(),
        }
    }
}

impl<K: Eq + std::hash::Hash> Assembler<K> {
    /// Adds a piece, and returns the whole line once its last piece came.
    ///
    /// # Errors
    ///
    /// [`Error::Oversized`] for a line longer than [`MAX_LINE`]; its pieces are dropped.
    pub fn push(&mut self, key: K, piece: &str, last: bool) -> Result<Option<String>, Error> {
        let line = self.partial.entry(key).or_default();
        if line.len() + piece.len() > MAX_LINE {
            line.clear();
            return Err(Error::Oversized);
        }
        line.push_str(piece);
        Ok(last.then(|| std::mem::take(line)))
    }

    /// Forgets the pieces of a session that ended.
    pub fn forget(&mut self, key: &K) {
        self.partial.remove(key);
    }
}

/// Cuts text into pieces that each fit a message, on character boundaries.
pub fn chunks(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    let mut first = true;
    std::iter::from_fn(move || {
        if rest.is_empty() && !std::mem::take(&mut first) {
            return None;
        }
        first = false;
        let mut end = rest.len().min(MAX_CHUNK);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (piece, after) = rest.split_at(end);
        rest = after;
        Some(piece)
    })
}

/// Bumped with any change to the messages below, or to their framing: postcard isn't
/// self-describing, so both ends must agree on every type.
pub const PROTOCOL: u32 = 84;

/// A window's key for a process it shows, new for each one, so that what an earlier process
/// still says is dropped.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Generation(u64);

impl Generation {
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// The daemon's id for a session it runs, which a window attaches to.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct HostedId(u64);

impl HostedId {
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

impl std::fmt::Display for HostedId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::str::FromStr for HostedId {
    type Err = std::num::ParseIntError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let id = text.parse::<u64>()?;
        Ok(Self(id))
    }
}

/// A window's id for an [`Act`] it asked for, which the daemon's answer carries.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct ActId(u64);

impl ActId {
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// What the window asks of the daemon. Every field is checked where it is taken.
#[cfg_attr(test, derive(PartialEq, Eq, bolero::TypeGenerator))]
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ToDaemon {
    /// The first message, sent once.
    Hello {
        protocol: u32,
    },
    /// Starts a session's program, known by `key` from then on.
    Start {
        key: Generation,
        launch: Launch,
    },
    /// Starts a session without attaching a window to it, optionally sending a first prompt;
    /// answered by [`FromDaemon::Spawned`] with the same `request`.
    Spawn {
        request: ActId,
        launch: Launch,
        prompt: Option<String>,
    },
    /// A piece of a serialized [`crate::agent::Command`] for the session; the last piece ends it.
    Command {
        key: Generation,
        text: String,
        last: bool,
    },
    /// Ends the session's process: its input closes, and it is killed if it doesn't end.
    End {
        key: Generation,
    },
    /// Shows a session the daemon runs in this window, known by `key` from then on. What it
    /// asked and wasn't answered comes again, then what it says.
    Attach {
        key: Generation,
        hosted: HostedId,
    },
    /// Stops showing the session, which runs on, as when the window closes.
    Detach {
        key: Generation,
    },
    /// Ends a session the daemon runs, in whichever window shows it, as `End` does.
    EndHosted {
        hosted: HostedId,
    },
    /// Answers a pending tool approval of a hosted session from any window without attaching
    /// to it. `digest` binds the answer to the exact pending call shown to the user.
    AnswerHosted {
        hosted: HostedId,
        request_id: crate::ids::RequestId,
        digest: ApprovalDigest,
        decision: ApprovalDecision,
    },
    /// Reads the recent conversation steps of a hosted session for read-only peeking.
    PeekHosted {
        request: ActId,
        hosted: HostedId,
    },
    /// Tells the program's id for the session, as its process told the window, for the list.
    Identify {
        key: Generation,
        session: SessionId,
    },
    /// Asks the daemon to act on its machine; answered with the same `request`.
    Act {
        request: ActId,
        act: Act,
    },
    /// Reads the programs' or Warte's files, which a page can't read itself; answered by
    /// `Answer` with the same `request`, after a transcript's `Lines`.
    Read {
        request: ActId,
        read: Read,
    },
    /// What only a window on wartend's own machine may ask.
    Local(Local),
    /// Tells the window, as `Changed`, when what `target` names changes, until `Unwatch`.
    Watch {
        watched: Watched,
        target: Target,
    },
    Unwatch(Watched),
    /// Sets the wake of the session shown under `key`, or clears it with `None`: the daemon
    /// writes its line to the session once its time has come, whether a window shows the
    /// session then or not. A prompt written to the session clears it.
    Wake {
        key: Generation,
        wake: Option<Wake>,
    },
}

/// What only a window on wartend's own machine may ask. wartend refuses all of it from a device,
/// as [`FromDaemon::Refused`]: a device drives the agents, and changes nothing else on wartend's
/// machine.
#[cfg_attr(test, derive(PartialEq, Eq, bolero::TypeGenerator))]
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Local {
    /// Ends every session the daemon runs, in every window, and then the daemon, so that the
    /// next window starts the Warte installed now.
    ShutDown,
    /// Makes one change to the config (`~/.config/warte/config.toml`) or state
    /// (`~/.local/state/warte/state.json`) as they are on disk now; answered by
    /// `SettingsNotKept` only if it couldn't be kept.
    ChangeSettings(crate::settings::Change),
    /// Acts on wartend's machine; answered with the same `request`.
    Act { request: ActId, act: LocalAct },
    /// Reads on wartend's machine; answered by `Answer` with the same `request`.
    Read { request: ActId, read: LocalRead },
}

/// A line the daemon writes to a session at a time: the session goes on by itself, without a
/// window to start it. One per session; a later one replaces it.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wake {
    /// By the wall clock, which goes on while the machine sleeps: a wake due during sleep comes
    /// soon after it.
    #[cfg_attr(test, generator(crate::ipc::generate::system_time()))]
    pub at: SystemTime,
    /// An encoded [`crate::agent::Command::Prompt`], as a window sends one.
    pub line: String,
    pub why: WakeReason,
}

/// What a wake is for, which a window shows while it waits and says once it came.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WakeReason {
    /// The plan's usage limit stopped a turn: it goes on once the limit resets.
    UsageLimit,
}

/// A watch, named by the window that asked for it.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Watched(#[cfg_attr(test, generator(crate::ipc::generate::uuid()))] uuid::Uuid);

impl Watched {
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4())
    }
}

impl Default for Watched {
    fn default() -> Self {
        Self::new()
    }
}

/// What a window watches.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Target {
    /// The records of the sessions running (`~/.claude/sessions`).
    Records,
    /// A transcript being written, or the folders it will be in while it isn't there yet.
    Transcript(Place),
}

/// Where a transcript is, as a window knows it.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Place {
    /// Found already.
    Path(#[cfg_attr(test, generator(crate::ipc::generate::path()))] PathBuf),
    /// A session's, wherever it is, as a worktree the session entered may have moved it.
    Session {
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        cwd: PathBuf,
        id: SessionId,
    },
    /// A subagent's, beside its session's.
    Subagent {
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        cwd: PathBuf,
        id: SessionId,
        task: SubagentTask,
    },
}

/// What a window reads through the daemon.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Read {
    /// The sessions running now: `Answer::Live`.
    Live,
    /// The folders Claude Code worked in: `Answer::Projects`.
    Projects,
    /// Every project with its recent sessions, and the `open` ones however old, for the start
    /// page: `Answer::Overview`.
    Overview {
        open: Vec<crate::settings::OpenSession>,
    },
    /// A folder's sessions, newest first: `Answer::Sessions`. Those `known` are summed up
    /// again only if their transcript changed.
    Sessions {
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        cwd: PathBuf,
        limit: usize,
        known: Vec<SessionInfo>,
    },
    /// A transcript's whole lines from `from` on: `Lines`, then `Answer::Transcript`.
    Transcript { place: Place, from: u64 },
    /// The worktree a session's transcript says it entered: `Answer::Worktree`.
    WorktreeOf {
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        cwd: PathBuf,
        id: SessionId,
    },
    /// `cwd` as a git worktree, if it is a linked one: `Answer::Worktree`.
    LinkedWorktree {
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        cwd: PathBuf,
    },
    /// The folder at a path, such as the picker's or a worktree's, resolved: `Answer::Folder`.
    Folder(#[cfg_attr(test, generator(crate::ipc::generate::path()))] PathBuf),
    /// What a session changed in its folder, in `scope`: `Answer::Changes`.
    Changes {
        session: SessionId,
        scope: crate::changes::Scope,
    },
    /// The diff of a file a session changed, in `scope`: `Answer::Diff`.
    Diff {
        session: SessionId,
        scope: crate::changes::Scope,
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        root: PathBuf,
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        path: PathBuf,
    },
    /// A program's usage and plan limits: `Answer::ProviderUsage`.
    ProviderUsage {
        backend: crate::provider::Backend,
        #[cfg_attr(test, generator(crate::ipc::generate::optional_path()))]
        cwd: Option<PathBuf>,
    },
    /// A program's own default model and mode and the choices it offers: `Answer::ProgramDefaults`.
    ProgramDefaults { backend: crate::provider::Backend },
    /// Where a session's transcript is kept, and the folder it was started in: `Answer::Saved`.
    /// The Android app asks this to open a session before it knows the folder.
    Saved(SessionId),
    /// What wartend finds on its machine, for Settings' Doctor: `Answer::Doctor`.
    Doctor,
    /// Reads a Markdown file (`.md` / `.markdown`) for the review workbench:
    /// `Answer::MarkdownFile`.
    MarkdownFile {
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        root: PathBuf,
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        path: PathBuf,
    },
    /// What wartend serves besides the windows on its machine: `Answer::Serving`.
    Serving,
}

/// What only a window on wartend's own machine reads.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum LocalRead {
    /// The folder a typed path names, resolved, with a leading `~` as the home folder:
    /// `Answer::Folder`.
    TypedFolder(String),
    /// The devices that joined wartend: `Answer::Devices`.
    Devices,
}

/// What wartend finds on its machine: itself, the programs, and where the settings are kept.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Doctor {
    /// Each program, and whether wartend finds it.
    pub programs: Vec<FoundProgram>,
    /// Where wartend and its files are: told only to a window on wartend's machine.
    pub files: Option<DaemonFiles>,
}

/// Where wartend and its files are on its machine.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DaemonFiles {
    /// The wartend that runs, or why it can't tell.
    #[cfg_attr(test, generator(crate::ipc::generate::path_result()))]
    pub daemon: Result<PathBuf, String>,
    /// `config.toml`, or why there is no folder for it.
    #[cfg_attr(test, generator(crate::ipc::generate::path_result()))]
    pub config: Result<PathBuf, String>,
    /// `state.json`, or why there is no folder for it.
    #[cfg_attr(test, generator(crate::ipc::generate::path_result()))]
    pub state: Result<PathBuf, String>,
}

/// A program and what wartend found of it.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FoundProgram {
    pub backend: crate::provider::Backend,
    pub found: ProgramFound,
}

/// Whether wartend found a program.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ProgramFound {
    At(#[cfg_attr(test, generator(crate::ipc::generate::path()))] PathBuf),
    /// Found, as a device is told: without where.
    Installed,
    NotOnPath,
}

/// Why a session's changes weren't read: the daemon's words.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{0}")]
pub struct Unkept(pub String);

/// A project with its recent sessions, for the start page.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectOverview {
    #[cfg_attr(test, generator(crate::ipc::generate::path()))]
    pub path: PathBuf,
    #[cfg_attr(test, generator(crate::ipc::generate::optional_system_time()))]
    pub modified: Option<SystemTime>,
    pub sessions: Vec<SessionInfo>,
}

/// A program's usage, as the usage panel asked for it. `report` holds at most one report; a
/// `Vec` keeps `Answer` and `FromDaemon` small without a `Box`.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ProviderUsage {
    Available {
        report: Vec<crate::external::wire::UsageReport>,
        note: Option<String>,
    },
    Unavailable,
}

impl ProviderUsage {
    pub fn reported(report: crate::external::wire::UsageReport) -> Self {
        Self::Available {
            report: vec![report],
            note: None,
        }
    }

    pub fn noted(note: impl Into<String>) -> Self {
        Self::Available {
            report: Vec::new(),
            note: Some(note.into()),
        }
    }
}

/// What the daemon read for a window.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Answer {
    Live(Vec<LiveSession>),
    Projects(Vec<ProjectInfo>),
    Overview(Vec<ProjectOverview>),
    Sessions(Vec<SessionInfo>),
    /// Ends a transcript's lines: where it was found, and the offset after its last whole
    /// line or why it couldn't be read.
    Transcript {
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        path: PathBuf,
        read: Result<u64, Unread>,
    },
    Worktree(Option<Worktree>),
    Folder(
        #[cfg_attr(test, generator(crate::ipc::generate::path_result()))] Result<PathBuf, String>,
    ),
    Changes(Result<crate::changes::ChangeSet, Unkept>),
    Diff(Result<crate::changes::Diff, Unkept>),
    ProviderUsage(ProviderUsage),
    ProgramDefaults(ProgramDefaults),
    Saved(Saved),
    Doctor(Doctor),
    MarkdownFile(Result<String, MarkdownUnread>),
    Devices(Result<Vec<Device>, DevicesRefused>),
    Serving(Serving),
}

/// What wartend was started to serve besides the windows on its machine.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Serving {
    /// Where it listens for the windows of devices that joined it, and serves its page.
    pub network: Option<std::net::SocketAddr>,
    /// Whether it serves the windows of devices that joined it over Bluetooth.
    pub bluetooth: bool,
}

/// A choice offered for a program's default model or mode.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefaultOption {
    /// The value written to the program's own settings file.
    pub value: String,
    /// What the window shows.
    pub label: String,
    /// Extra detail shown beside or under the label.
    pub detail: String,
}

/// A program's own default model and mode, read from its settings file, with the choices the
/// program offers at runtime.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramDefaults {
    pub backend: crate::provider::Backend,
    pub available: bool,
    /// Whether Warte writes the defaults you pick to the program's file; a program that keeps
    /// them in a form of its own (Cursor's CLI) is shown, not changed.
    pub writable: bool,
    pub model: Option<String>,
    pub models: Vec<DefaultOption>,
    pub mode: Option<String>,
    pub modes: Vec<DefaultOption>,
    pub note: Option<String>,
}

/// Which default of a program you changed in Settings.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ProgramDefaultChange {
    /// `None` clears the key so the program uses its own default.
    Model(Option<String>),
    /// `None` clears the key so the program uses its own default.
    Mode(Option<String>),
}

/// What the daemon tells the window.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum FromDaemon {
    /// The first message, with the settings and the sessions running now. `Hosted` follows
    /// before anything else.
    Hello {
        protocol: u32,
        settings: Result<Settings, String>,
        live: Vec<LiveSession>,
        /// The programs on PATH.
        backends: Vec<crate::provider::Backend>,
        /// The daemon's user's home folder; `None` where `$HOME` isn't set.
        #[cfg_attr(test, generator(crate::ipc::generate::optional_path()))]
        home: Option<PathBuf>,
    },
    /// The process runs, started for the window or already running as it attaches.
    Started {
        key: Generation,
        pid: u32,
        /// The turns under way.
        turns: crate::turns::Turns,
    },
    Failed {
        key: Generation,
        failure: StartFailure,
    },
    /// A piece of a line the process wrote; the last piece ends the line.
    Output {
        key: Generation,
        stream: Stream,
        text: String,
        last: bool,
    },
    /// The process ended, with its exit code if it exited on its own.
    Ended { key: Generation, code: Option<i32> },
    Done {
        request: ActId,
        result: Result<(), ActFailure>,
    },
    /// Whether the terminal's trust dialog was accepted for the folder asked about.
    Trusted { request: ActId, trust: FolderTrust },
    /// Whether Claude Code counts the folder as trusted, or why that wasn't read; answers
    /// `Act::CheckClaudeTrust`.
    ClaudeTrust {
        request: ActId,
        trusted: Result<bool, ActFailure>,
    },
    /// The sessions the daemon runs, sent again whenever they change.
    Hosted(Vec<Hosted>),
    /// A window asked the daemon to shut down; its sessions end, and then the daemon.
    ShuttingDown,
    /// Refused what a device asked, and why; a session's start is refused as `Failed`.
    Refused { asked: Asked, why: Refused },
    /// What was read; answers `Read`.
    Answer { request: ActId, answer: Answer },
    /// Part of a large `Overview` answer, sent before `Answer::Overview`.
    OverviewChunk {
        request: ActId,
        projects: Vec<ProjectOverview>,
    },
    /// A piece of a transcript's text, for `Read::Transcript`. Pieces fit a message and don't
    /// end at lines; the `Answer` follows the last.
    Lines { request: ActId, text: String },
    /// What a watch names changed.
    Changed(Watched),
    /// Why a `ChangeSettings` couldn't be kept, for you to put right.
    SettingsNotKept(String),
    /// The settings read anew after their files changed, or why they can't be read now.
    SettingsRead(Result<Settings, String>),
    /// Whether the keyring holds an Anthropic API key, or why that couldn't be told.
    ApiKeyStored {
        request: ActId,
        stored: Result<bool, ActFailure>,
    },
    /// The new project's folder, or why it wasn't made; answers `Act::CreateProject`.
    Created {
        request: ActId,
        #[cfg_attr(test, generator(crate::ipc::generate::created_result()))]
        result: Result<PathBuf, CreateProjectError>,
    },
    /// What the turn that just ended changed in the folder of the session shown under `key`.
    TurnChanged {
        key: Generation,
        summary: crate::changes::Summary,
    },
    /// A detached session started, or why it didn't; answers [`ToDaemon::Spawn`].
    Spawned {
        request: ActId,
        result: Result<SpawnedSession, StartFailure>,
    },
    /// Recent steps of a hosted session; answers [`ToDaemon::PeekHosted`].
    HostedPeek {
        request: ActId,
        hosted: HostedId,
        steps: Vec<HostedStep>,
    },
    /// The session shown under `key` has a wake set, told to a window as it attaches.
    Waking {
        key: Generation,
        #[cfg_attr(test, generator(crate::ipc::generate::system_time()))]
        at: SystemTime,
        why: WakeReason,
    },
    /// The session shown under `key` woke: its wake's line, the prompt `prompt`, was written,
    /// which started a turn.
    Woke {
        key: Generation,
        why: WakeReason,
        prompt: crate::ids::PromptId,
    },
    /// A new join code, or why there is none; answers [`LocalAct::Invite`].
    Invited {
        request: ActId,
        result: Result<Invited, DevicesRefused>,
    },
}

/// One step of a hosted session's work, for read-only peeking from its parent window.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostedStepKind {
    Asked,
    Said,
    Called,
}

/// What a hosted session was asked, said, or called, shown read-only in the peek panel.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostedStep {
    pub kind: HostedStepKind,
    pub title: String,
    pub text: String,
}

/// A session started in the daemon with no window attached yet.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpawnedSession {
    pub hosted: HostedId,
    pub session: SessionId,
    /// The name other sessions message it by.
    pub name: String,
}

/// The clipboard's image, decoded, or why there is none.
pub type Pasted = Result<Picture, PasteFailure>;

/// Whether a folder may run Claude Code with its own configuration, as the daemon tells.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum FolderTrust {
    /// The terminal's trust dialog was accepted for it.
    Accepted,
    /// Not trusted yet, with what its configuration would have Claude Code run there.
    Untrusted(Vec<Runs>),
}

/// Something a folder's own configuration (`.claude/settings.json`, `settings.local.json`,
/// `.mcp.json`) would have Claude Code run or set there, read before you trust the folder. The
/// text is cut short and has no control characters (see [`crate::trust`]).
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Runs {
    /// What a hook does on one of Claude Code's events, for the tools `matcher` names, or all
    /// if it is empty.
    Hook {
        event: String,
        matcher: String,
        action: HookAction,
    },
    /// An MCP server, with the command line it starts or the URL it reaches.
    McpServer { name: String, runs: String },
    /// A command whose output is used as the API key.
    ApiKeyHelper(String),
    /// A command run to draw the status line.
    StatusLine(String),
    /// A plugin turned on, which brings hooks and MCP servers of its own.
    Plugin(String),
    /// Environment variables set, by name; their values aren't shown.
    Environment(Vec<String>),
    /// Permission rules that let tools run without asking.
    Allows(Vec<String>),
    /// Folders beyond this one that the session may read and write.
    Directories(Vec<String>),
    /// The permission mode sessions start in.
    DefaultMode(String),
    /// Plugin marketplaces added, by name.
    Marketplaces(Vec<String>),
    /// Settings the window doesn't read, by key; only that they're set is shown.
    AlsoSets(Vec<String>),
    /// How many more entries there were than are listed.
    More(usize),
    /// A file that couldn't be read, so what it would run is unknown.
    Unreadable { file: String, reason: String },
}

/// What a hook does when its event comes.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum HookAction {
    /// Runs a command line.
    Command(String),
    /// Sends the event to a URL.
    Url(String),
    /// Calls an MCP server's tool.
    McpTool { server: String, tool: String },
    /// Asks a model or an agent with a prompt, running no command of its own.
    Prompt,
}

/// Why the clipboard gave no image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum PasteFailure {
    /// The clipboard holds something else, such as text; not worth telling.
    #[error("the clipboard holds no PNG, JPEG, GIF or WebP image")]
    NoImage,
    #[error("couldn't read the clipboard: {0}")]
    Clipboard(String),
    #[error("the image wasn't taken: {0}")]
    Refused(Refusal),
    #[error("{0}")]
    Decoder(String),
}

/// How a window answers a waiting tool approval directly from the "Needs you" popover.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalDecision {
    AllowOnce,
    AllowAlways,
    Reject,
}

/// One button offered by a pending tool approval in the "need you" popover.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalChoice {
    pub decision: ApprovalDecision,
    pub label: String,
}

/// Why a [`PendingApproval`] could not be constructed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidApproval {
    #[error("a pending approval must offer at least one choice")]
    NoChoices,
    #[error("an approval choice label cannot be empty")]
    EmptyChoiceLabel,
    #[error("a pending approval must carry an attestation digest")]
    MissingDigest,
}

/// The SHA-256 of a [`PendingApproval`] as shown, its session and the call the daemon will
/// answer. An answer carries it back, so that it answers the call that was shown and not one
/// that has since taken the same request's place. Anyone can compute it: it proves nothing about
/// who answers.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct ApprovalDigest([u8; 32]);

impl ApprovalDigest {
    /// Unbound sentinel rejected by [`PendingApproval::new`].
    pub(crate) const ZERO: Self = Self([0u8; 32]);

    #[cfg(test)]
    pub(crate) const fn from_bytes_for_test(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
    /// Computes the SHA-256 attestation digest binding `hosted`, every displayed field of `draft`,
    /// and the exact daemon `execution` payload under a domain separator.
    #[must_use]
    pub fn compute(hosted: HostedId, draft: &PendingApprovalDraft, execution: &[u8]) -> Self {
        use sha2::{Digest as _, Sha256};

        fn feed(hasher: &mut Sha256, bytes: &[u8]) {
            let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            hasher.update(len.to_le_bytes());
            hasher.update(bytes);
        }

        let mut hasher = Sha256::new();
        hasher.update(b"warte.approval.v1\0");
        hasher.update(hosted.0.to_le_bytes());
        feed(&mut hasher, draft.request_id.as_str().as_bytes());
        feed(&mut hasher, draft.title.as_bytes());
        feed(&mut hasher, draft.detail.as_bytes());
        match &draft.preview {
            ApprovalPreview::None => hasher.update([0u8]),
            ApprovalPreview::Code(text) => {
                hasher.update([1u8]);
                feed(&mut hasher, text.as_bytes());
            }
            ApprovalPreview::Prose(text) => {
                hasher.update([2u8]);
                feed(&mut hasher, text.as_bytes());
            }
            ApprovalPreview::Diff(lines) => {
                hasher.update([3u8]);
                let count = u64::try_from(lines.len()).unwrap_or(u64::MAX);
                hasher.update(count.to_le_bytes());
                for (kind, text) in lines {
                    let tag = match kind {
                        crate::tools::DiffKind::Context => 0u8,
                        crate::tools::DiffKind::Added => 1u8,
                        crate::tools::DiffKind::Removed => 2u8,
                        crate::tools::DiffKind::Hunk => 3u8,
                    };
                    hasher.update([tag]);
                    feed(&mut hasher, text.as_bytes());
                }
            }
        }
        let choices_len = u64::try_from(draft.choices.len()).unwrap_or(u64::MAX);
        hasher.update(choices_len.to_le_bytes());
        for choice in &draft.choices {
            let tag = match choice.decision {
                ApprovalDecision::AllowOnce => 0u8,
                ApprovalDecision::AllowAlways => 1u8,
                ApprovalDecision::Reject => 2u8,
            };
            hasher.update([tag]);
            feed(&mut hasher, choice.label.as_bytes());
        }
        feed(&mut hasher, execution);
        Self(hasher.finalize().into())
    }
}

impl PartialEq for ApprovalDigest {
    fn eq(&self, other: &Self) -> bool {
        use subtle::ConstantTimeEq as _;
        self.0.ct_eq(&other.0).into()
    }
}

impl Eq for ApprovalDigest {}

impl std::fmt::Display for ApprovalDigest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0
            .iter()
            .try_for_each(|byte| write!(formatter, "{byte:02x}"))
    }
}

impl std::fmt::Debug for ApprovalDigest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "ApprovalDigest({self})")
    }
}

/// Why a string is not a valid [`ApprovalDigest`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid approval digest")]
pub struct NotAnApprovalDigest;

impl std::str::FromStr for ApprovalDigest {
    type Err = NotAnApprovalDigest;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        fn nibble(byte: u8) -> Result<u8, NotAnApprovalDigest> {
            match byte {
                b'0'..=b'9' => Ok(byte - b'0'),
                b'a'..=b'f' => Ok(byte - b'a' + 10),
                b'A'..=b'F' => Ok(byte - b'A' + 10),
                _ => Err(NotAnApprovalDigest),
            }
        }

        let bytes = text.as_bytes();
        if bytes.len() != 64 {
            return Err(NotAnApprovalDigest);
        }
        let mut out = [0u8; 32];
        let (pairs, _) = bytes.as_chunks::<2>();
        for (slot, &[high, low]) in out.iter_mut().zip(pairs) {
            *slot = (nibble(high)? << 4) | nibble(low)?;
        }
        Ok(Self(out))
    }
}

/// What a pending approval previews in the "need you" popover: code/command text, prose, or a diff.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ApprovalPreview {
    #[default]
    None,
    Code(String),
    Prose(String),
    Diff(Vec<(crate::tools::DiffKind, String)>),
}

/// Inputs for constructing a validated [`PendingApproval`].
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingApprovalDraft {
    pub request_id: crate::ids::RequestId,
    /// Attestation digest binding this approval to its session, displayed fields, and execution
    /// payload.
    #[cfg_attr(test, generator(crate::ipc::generate::non_zero_digest()))]
    pub digest: ApprovalDigest,
    pub title: String,
    pub detail: String,
    pub preview: ApprovalPreview,
    /// The choices offered by the session's program (Allow, optional Always allow, Reject).
    #[cfg_attr(test, generator(crate::ipc::generate::approval_choices()))]
    pub choices: Vec<ApprovalChoice>,
}

/// Full details of a pending tool approval carried in [`HostedState::Waiting`] so any window
/// can review and answer it without switching away from its current session. Guaranteed to
/// carry at least one choice with a non-empty label.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "PendingApprovalDraft")]
pub struct PendingApproval(PendingApprovalDraft);

impl TryFrom<PendingApprovalDraft> for PendingApproval {
    type Error = InvalidApproval;

    fn try_from(draft: PendingApprovalDraft) -> Result<Self, Self::Error> {
        if draft.digest == ApprovalDigest::ZERO {
            return Err(InvalidApproval::MissingDigest);
        }
        if draft.choices.is_empty() {
            return Err(InvalidApproval::NoChoices);
        }
        if draft
            .choices
            .iter()
            .any(|choice| choice.label.trim().is_empty())
        {
            return Err(InvalidApproval::EmptyChoiceLabel);
        }
        Ok(Self(draft))
    }
}

impl PendingApproval {
    /// Builds a validated [`PendingApproval`], refusing empty choice lists or blank labels.
    ///
    /// # Errors
    /// Returns [`InvalidApproval`] if `choices` is empty or any choice label is blank.
    pub fn new(draft: PendingApprovalDraft) -> Result<Self, InvalidApproval> {
        Self::try_from(draft)
    }

    /// Computes and binds the [`ApprovalDigest`] for `hosted` and `execution`, then validates
    /// and builds the [`PendingApproval`].
    ///
    /// # Errors
    /// Returns [`InvalidApproval`] if `choices` is empty or any choice label is blank.
    pub fn attested(
        mut draft: PendingApprovalDraft,
        hosted: HostedId,
        execution: &[u8],
    ) -> Result<Self, InvalidApproval> {
        draft.digest = ApprovalDigest::compute(hosted, &draft, execution);
        Self::try_from(draft)
    }

    pub fn request_id(&self) -> &crate::ids::RequestId {
        &self.0.request_id
    }

    pub fn digest(&self) -> ApprovalDigest {
        self.0.digest
    }

    pub fn title(&self) -> &str {
        &self.0.title
    }

    pub fn summary(&self) -> &str {
        match &self.0.preview {
            ApprovalPreview::Code(text) | ApprovalPreview::Prose(text) => text,
            ApprovalPreview::None | ApprovalPreview::Diff(_) => "",
        }
    }

    pub fn summary_prose(&self) -> bool {
        matches!(self.0.preview, ApprovalPreview::Prose(_))
    }

    pub fn detail(&self) -> &str {
        &self.0.detail
    }

    pub fn diff(&self) -> &[(crate::tools::DiffKind, String)] {
        match &self.0.preview {
            ApprovalPreview::Diff(lines) => lines,
            ApprovalPreview::None | ApprovalPreview::Code(_) | ApprovalPreview::Prose(_) => &[],
        }
    }

    pub fn choices(&self) -> &[ApprovalChoice] {
        &self.0.choices
    }
}

/// What a session the daemon runs is doing now.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum HostedState {
    #[default]
    Idle,
    Busy,
    Waiting {
        question: String,
        #[cfg_attr(test, generator(crate::ipc::generate::system_time()))]
        since: SystemTime,
        approval: Option<PendingApproval>,
    },
}

/// A session the daemon runs.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hosted {
    pub id: HostedId,
    /// The program's id for the session: chosen at the start (`--session-id`), or the one it
    /// continues, and updated when the program moves it to another. Its transcript may not be
    /// written yet.
    pub session: SessionId,
    #[cfg_attr(test, generator(crate::ipc::generate::path()))]
    pub cwd: PathBuf,
    pub backend: crate::provider::Backend,
    /// What it was started signed in with.
    pub sign_in: crate::provider::SignInWith,
    /// Set while a window shows it.
    pub attached: bool,
    /// Messaging name of the session that started this one via `start_session`, if any.
    pub parent: Option<String>,
    /// One-line summary of what the session is doing right now (e.g. a running tool call).
    pub doing: String,
    /// Number of conversation steps seen for this session, for live peek refreshes.
    pub steps: u32,
    pub state: HostedState,
}

/// Why a Markdown file wasn't read for the review workbench.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(deny_unknown_fields)]
pub enum MarkdownUnread {
    /// The file is neither in the session's folder nor in its program's own folder for it.
    #[error("{} is outside this session's folder, so Warte doesn't open it here.", .0.display())]
    Outside(#[cfg_attr(test, generator(crate::ipc::generate::path()))] PathBuf),
    /// The system's words, or why the file isn't Markdown that can be shown.
    #[error("{0}")]
    Failed(String),
}

/// Why a transcript wasn't read.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(deny_unknown_fields)]
pub enum Unread {
    /// No file there yet; a session's first turn writes it.
    #[error("it isn't written yet")]
    NotWritten,
    /// The system's words.
    #[error("{0}")]
    Failed(String),
}

impl From<std::io::Error> for Unread {
    fn from(error: std::io::Error) -> Self {
        if error.kind() == std::io::ErrorKind::NotFound {
            Self::NotWritten
        } else {
            Self::Failed(error.to_string())
        }
    }
}

/// The name of a new project's folder: one folder, not a path, trimmed of spaces.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(try_from = "String")]
pub struct ProjectName(
    #[cfg_attr(test, generator(crate::ipc::generate::project_name_text()))] String,
);

/// Why a name can't be a new project's folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NotAProjectName {
    #[error("Enter a folder name.")]
    Empty,
    #[error("Use a folder name without slashes.")]
    Slash,
    #[error("“.” and “..” name folders that are there already. Choose another name.")]
    Dots,
}

impl TryFrom<String> for ProjectName {
    type Error = NotAProjectName;

    fn try_from(typed: String) -> Result<Self, Self::Error> {
        let name = typed.trim();
        if name.is_empty() {
            Err(NotAProjectName::Empty)
        } else if name.contains('/') {
            Err(NotAProjectName::Slash)
        } else if name == "." || name == ".." {
            Err(NotAProjectName::Dots)
        } else {
            Ok(Self(name.to_owned()))
        }
    }
}

impl ProjectName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Why the daemon didn't make a new project's folder, in the system's words.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(deny_unknown_fields)]
pub enum CreateProjectError {
    #[error("{0} isn't an existing folder.")]
    NoParent(#[cfg_attr(test, generator(crate::ipc::generate::path()))] PathBuf),
    #[error("There is already a folder named {0}.")]
    AlreadyExists(#[cfg_attr(test, generator(crate::ipc::generate::path()))] PathBuf),
    #[error("Couldn't make {folder}: {reason}")]
    Create {
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        folder: PathBuf,
        reason: String,
    },
    #[error("The daemon failed making the folder.")]
    Crashed,
    #[error("The browser demo makes no folders.")]
    InBrowser,
}

/// Why a session's process didn't start, or its input was refused.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum StartFailure {
    #[error("{0} isn't a folder to work in")]
    NoFolder(#[cfg_attr(test, generator(crate::ipc::generate::path()))] PathBuf),
    #[error("{0:?} isn't a model's name")]
    NoModel(String),
    #[error(
        "couldn't start claude: {0}. Is Claude Code installed and `claude` on PATH? CLAUDE_BIN can name it."
    )]
    Start(String),
    #[error("a session with that key runs already")]
    KeyInUse,
    #[error("a line too long for claude's input")]
    LineTooLong,
    #[error("that session isn't run here, or is shown in another window")]
    NotHosted,
    #[error("the daemon failed starting it")]
    Crashed,
    #[error("{0}")]
    Acp(String),
    #[error("{0}")]
    ApiKey(String),
    #[error(transparent)]
    Refused(#[from] Refused),
}

/// What a refusal answers.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Asked {
    ShutDown,
    Settings,
    /// A read or an act, by its `request`.
    Request(ActId),
    Watch(Watched),
}

/// Why wartend refused a device.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(deny_unknown_fields)]
pub enum Refused {
    #[error("only a window on wartend's own machine can do that")]
    NotThisMachine,
    #[error("wartend offers a device only the projects its machine has worked in")]
    FolderNotOffered,
    #[error("wartend couldn't list the projects its machine has worked in")]
    ProjectsUnlisted,
    #[error("a device names a transcript by its session, not by its path")]
    TranscriptByPath,
    #[error(
        "wartend's machine doesn't trust this folder, and this program reads its settings \
         whatever it is told"
    )]
    FolderNotTrusted,
}

/// Why the daemon didn't do what it was asked.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(deny_unknown_fields)]
pub enum ActFailure {
    #[error("the daemon failed doing it")]
    Crashed,
    #[error("the keyring: {0}")]
    Keyring(String),
    #[error("Claude Code was saving its settings the whole while; try again in a moment")]
    ClaudeCodeBusy,
    /// Claude Code's settings couldn't be read or written, in the daemon's words.
    #[error("couldn't record the folder as trusted for Claude Code: {0}")]
    ClaudeCodeTrust(String),
    /// A program's own settings file couldn't be read or written.
    #[error("{0}")]
    ProgramDefault(String),
    /// A saved session couldn't be deleted through its program.
    #[error("couldn't delete the session: {0}")]
    DeleteSession(String),
    #[error(transparent)]
    Devices(#[from] DevicesRefused),
    #[error(transparent)]
    Refused(#[from] Refused),
}

#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Stream {
    Out,
    Err,
}

/// An Anthropic API key, on its way to the keyring or to the process that signs in with it.
/// It is cleared from memory when dropped, and `Debug` leaves it out.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiKey(
    #[cfg_attr(test, generator(crate::ipc::generate::api_key_text()))] zeroize::Zeroizing<String>,
);

impl ApiKey {
    /// Reads a pasted key, trimmed of spaces and line breaks; `None` if nothing is left or
    /// spaces or control characters are inside it.
    pub fn parse(text: &str) -> Option<Self> {
        let key = text.trim();
        let fits = !key.is_empty()
            && key.len() <= 512
            && !key
                .chars()
                .any(|character| character.is_whitespace() || character.is_control());
        fits.then(|| Self(zeroize::Zeroizing::new(key.to_owned())))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ApiKey(…)")
    }
}

/// What the window asks the daemon to do on its machine.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Act {
    /// Asks whether the terminal's trust dialog was accepted for the folder or one it is in
    /// (see [`crate::trust`]); answered by [`FromDaemon::Trusted`].
    CheckTrust {
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        folder: PathBuf,
    },
    /// Asks whether Claude Code applies the folder's own permission rules, which it does if
    /// `~/.claude.json` records the folder as trusted; answered by [`FromDaemon::ClaudeTrust`].
    CheckClaudeTrust {
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        folder: PathBuf,
    },
    /// Asks whether the keyring holds a key; answered by `ApiKeyStored`.
    CheckApiKey,
    /// Records that you looked at a session's changes, so "since you last looked" starts now.
    /// Not answered.
    ChangesLooked { session: SessionId },
    /// Marks a file a session changed as reviewed with what it holds `now`, `None` if it was
    /// deleted. Not answered.
    MarkReviewed {
        session: SessionId,
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        path: PathBuf,
        now: Option<crate::changes::ContentId>,
    },
    /// Takes the reviewed mark off a file a session changed. Not answered.
    UnmarkReviewed {
        session: SessionId,
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        path: PathBuf,
    },
}

/// What only a window on wartend's own machine asks it to do there.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum LocalAct {
    /// Records the folder as trusted for Claude Code too, in `~/.claude.json`, as its trust
    /// dialog would; answered by `Done`.
    TrustForClaudeCode {
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        folder: PathBuf,
    },
    /// Keeps the key in the desktop's keyring, in place of one kept before.
    StoreApiKey(ApiKey),
    RemoveApiKey,
    /// Creates a new project folder inside `parent`; answered by `FromDaemon::Created`.
    CreateProject {
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        parent: PathBuf,
        name: ProjectName,
    },
    /// Updates a program's own default model or mode in its settings file; answered by `Done`.
    SetProgramDefault {
        backend: crate::provider::Backend,
        change: ProgramDefaultChange,
    },
    /// Deletes a saved session through its program's own clean deletion path (agy CLI or
    /// opencode ACP `session/delete`) and removes Warte's change snapshots for it; answered by
    /// `Done`.
    DeleteSession {
        backend: crate::provider::Backend,
        session: SessionId,
    },
    /// Makes a join code for a new device; answered by [`FromDaemon::Invited`].
    Invite,
    /// Forgets a device that joined: its token lets it in no more, and its lines are cut;
    /// answered by `Done`.
    ForgetDevice(DeviceId),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_name_is_one_folder() {
        let name = |typed: &str| ProjectName::try_from(typed.to_owned());
        assert_eq!(
            name("  my app ").map(|name| name.to_string()),
            Ok("my app".to_owned())
        );
        assert_eq!(name(" \t"), Err(NotAProjectName::Empty));
        assert_eq!(name("a/b"), Err(NotAProjectName::Slash));
        assert_eq!(name("/"), Err(NotAProjectName::Slash));
        assert_eq!(name(".."), Err(NotAProjectName::Dots));
        assert_eq!(name("."), Err(NotAProjectName::Dots));
        assert_eq!(name("..."), Ok(ProjectName("...".to_owned())));
        let arrived: Result<ProjectName, _> = serde_json::from_str("\"..\"");
        assert!(arrived.is_err());
    }

    #[test]
    fn an_api_key_is_taken_clean_and_never_written_out() {
        let key = ApiKey::parse("  sk-ant-api03-abc_DEF-123\n").expect("a key");
        assert_eq!(key.as_str(), "sk-ant-api03-abc_DEF-123");
        assert!(!format!("{key:?}").contains("abc_DEF"));
        assert!(!format!("{:?}", LocalAct::StoreApiKey(key)).contains("abc_DEF"));
        assert!(ApiKey::parse("sk-ant api03").is_none());
        assert!(ApiKey::parse(" \n").is_none());
    }

    #[test]
    fn long_text_goes_in_pieces_that_fit() {
        let text = "é".repeat(MAX_CHUNK);
        let pieces: Vec<&str> = chunks(&text).collect();
        assert!(pieces.iter().all(|piece| piece.len() <= MAX_CHUNK));
        assert_eq!(pieces.concat(), text);
        assert_eq!(chunks("").collect::<Vec<_>>(), [""]);
    }

    #[test]
    fn every_message_to_the_daemon_round_trips() {
        bolero::check!()
            .with_type::<ToDaemon>()
            .for_each(|sent: &ToDaemon| {
                let received: ToDaemon = deframe(&frame(sent).expect("framed")).expect("deframed");
                assert_eq!(&received, sent);
            });
    }

    #[test]
    fn every_message_from_the_daemon_round_trips() {
        bolero::check!()
            .with_type::<FromDaemon>()
            .for_each(|sent: &FromDaemon| {
                let received: FromDaemon =
                    deframe(&frame(sent).expect("framed")).expect("deframed");
                assert_eq!(&received, sent);
            });
    }

    #[test]
    fn a_usage_report_reaches_the_window_as_claude_code_gave_it() {
        let report: crate::external::wire::UsageReport = serde_json::from_str(
            r#"{
                "rate_limits": { "limits": [
                    { "kind": "session", "percent": 12.0, "resets_at": "2026-11-25T03:00:00Z", "scope": null },
                    { "kind": "weekly_scoped", "percent": 40.0, "resets_at": null,
                      "scope": { "model": { "display_name": "Opus" } }, "label": "Opus, week" }
                ] },
                "behaviors": { "day": { "request_count": 3, "session_count": 1 }, "week": null }
            }"#,
        )
        .expect("Claude Code's answer");
        let sent = FromDaemon::Answer {
            request: ActId(7),
            answer: Answer::ProviderUsage(ProviderUsage::reported(report)),
        };
        let received: FromDaemon = deframe(&frame(&sent).expect("framed")).expect("deframed");
        assert_eq!(received, sent);
    }

    #[test]
    fn pending_approval_rejects_empty_choices_or_blank_labels_and_round_trips() {
        let req = crate::ids::RequestId::local(crate::ids::RequestKind::Gui, 1);
        let hosted = HostedId::default();
        let non_zero = ApprovalDigest([1u8; 32]);
        let empty = PendingApprovalDraft {
            request_id: req,
            digest: non_zero,
            title: "Allow Bash?".to_owned(),
            preview: ApprovalPreview::Code("cargo test".to_owned()),
            detail: String::new(),
            choices: Vec::new(),
        };
        assert_eq!(
            PendingApproval::new(empty.clone()),
            Err(InvalidApproval::NoChoices)
        );
        let from_empty_wire: Result<PendingApproval, _> =
            serde_json::from_value(serde_json::to_value(&empty).expect("draft json"));
        assert!(from_empty_wire.is_err());

        let blank_label = PendingApprovalDraft {
            choices: vec![ApprovalChoice {
                decision: ApprovalDecision::AllowOnce,
                label: "   ".to_owned(),
            }],
            ..empty.clone()
        };
        assert_eq!(
            PendingApproval::new(blank_label.clone()),
            Err(InvalidApproval::EmptyChoiceLabel)
        );
        let from_blank_wire: Result<PendingApproval, _> =
            serde_json::from_value(serde_json::to_value(&blank_label).expect("draft json"));
        assert!(from_blank_wire.is_err());

        let unbound = PendingApprovalDraft {
            digest: ApprovalDigest::ZERO,
            choices: vec![
                ApprovalChoice {
                    decision: ApprovalDecision::AllowOnce,
                    label: "Allow once".to_owned(),
                },
                ApprovalChoice {
                    decision: ApprovalDecision::Reject,
                    label: "Reject".to_owned(),
                },
            ],
            ..empty
        };
        assert_eq!(
            PendingApproval::new(unbound.clone()),
            Err(InvalidApproval::MissingDigest)
        );
        let from_unbound_wire: Result<PendingApproval, _> =
            serde_json::from_value(serde_json::to_value(&unbound).expect("draft json"));
        assert!(from_unbound_wire.is_err());

        let valid =
            PendingApproval::attested(unbound.clone(), hosted, b"{\"command\":\"cargo test\"}")
                .expect("valid attested approval");
        let different_execution =
            PendingApproval::attested(unbound.clone(), hosted, b"{\"command\":\"rm -rf /\"}")
                .expect("valid attested approval");
        let different_hosted =
            PendingApproval::attested(unbound, hosted.next(), b"{\"command\":\"cargo test\"}")
                .expect("valid attested approval");
        assert_ne!(valid.digest(), ApprovalDigest::ZERO);
        assert_ne!(valid.digest(), different_execution.digest());
        assert_ne!(valid.digest(), different_hosted.digest());
        assert_eq!(
            valid.digest().to_string().parse::<ApprovalDigest>().ok(),
            Some(valid.digest())
        );

        let msg = FromDaemon::Hosted(vec![Hosted {
            id: hosted,
            session: SessionId::new_random(),
            cwd: PathBuf::from("/tmp/proj"),
            backend: crate::provider::Backend::Claude,
            sign_in: crate::provider::SignInWith::Account,
            attached: false,
            parent: None,
            doing: String::new(),
            steps: 0,
            state: HostedState::Waiting {
                question: "cargo test".to_owned(),
                since: SystemTime::UNIX_EPOCH,
                approval: Some(valid),
            },
        }]);
        let received: FromDaemon = deframe(&frame(&msg).expect("framed")).expect("deframed");
        assert_eq!(received, msg);
    }
}
