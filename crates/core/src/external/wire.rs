//! What Claude Code says and takes in stream-json, and what its transcripts hold, as types.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::app::{Mode, PermissionMode};
use crate::ids::{MessageId, PromptId, RequestId, SessionId, ToolUseId};
use crate::warte_tool::WarteTool;

/// A task Claude Code runs (a subagent, a shell command, a monitor), the same on every event
/// about it and in its background list. Always non-blank and free of control characters; when
/// naming a subagent transcript file it narrows to [`SubagentTask`].
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, derive_more::Display,
)]
#[serde(try_from = "String")]
pub struct TaskId(String);

#[derive(Debug, thiserror::Error)]
#[error("{0:?} isn't a task id")]
pub struct NotATaskId(String);

impl TryFrom<String> for TaskId {
    type Error = NotATaskId;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        if !id.trim().is_empty() && !id.chars().any(char::is_control) {
            Ok(Self(id))
        } else {
            Err(NotATaskId(id))
        }
    }
}

/// A plain task name (ASCII letters, digits, `-`, `_`, non-empty) used to build subagent
/// transcript paths (`agent-<task>.jsonl`) and cross IPC in [`crate::ipc::Place::Subagent`].
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, derive_more::Display,
)]
#[serde(try_from = "String")]
pub struct SubagentTask(
    #[cfg_attr(test, generator(crate::ipc::generate::subagent_task_text()))] String,
);

#[derive(Debug, thiserror::Error)]
#[error("{0:?} isn't a subagent task name")]
pub struct NotASubagentTask(String);

impl TryFrom<String> for SubagentTask {
    type Error = NotASubagentTask;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        if !id.is_empty()
            && id
                .chars()
                .all(|letter| letter.is_ascii_alphanumeric() || matches!(letter, '-' | '_'))
        {
            Ok(Self(id))
        } else {
            Err(NotASubagentTask(id))
        }
    }
}

impl TryFrom<&TaskId> for SubagentTask {
    type Error = NotASubagentTask;

    fn try_from(task: &TaskId) -> Result<Self, Self::Error> {
        Self::try_from(task.0.clone())
    }
}

impl From<SubagentTask> for TaskId {
    fn from(task: SubagentTask) -> Self {
        Self(task.0)
    }
}

impl SubagentTask {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    /// Builds a subagent task name from a validated [`SessionId`] and a plain ASCII prefix
    /// (`"agy-"` or `"agy-board-"`).
    pub(crate) fn for_session(prefix: &str, id: &SessionId) -> Self {
        Self(format!("{prefix}{}", id.as_str()))
    }
}

/// One of an agent program's own modes (agy's `accept-edits`), by the program's name for it.
#[derive(
    Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display, derive_more::From,
)]
#[serde(transparent)]
pub struct ModeId(String);

/// A mode an agent program offers, as its adapter reports it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ProgramMode {
    pub id: ModeId,
    pub name: String,
    #[serde(default)]
    pub description: String,
}

/// The modes an agent program offers and the one it is in, as its adapter reports them in
/// its `initialize` answer.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ProgramModes {
    pub offered: Vec<ProgramMode>,
    #[serde(default)]
    pub current: Option<ModeId>,
}

/// How Claude Code 2.1.316 begins a denied call's result, as saved transcripts show. The window
/// shows such a call as denied, and the ACP adapter writes it for an agent's denied call.
pub const DENIED: &str = "The user doesn't want to proceed with this tool use.";

/// What Claude Code 2.1.331 tells Claude for a call denied with nothing said.
pub const DENIED_STOP: &str = "The user doesn't want to proceed with this tool use. The tool use \
     was rejected (eg. if it was a file edit, the new_string was NOT written to the file). STOP \
     what you are doing and wait for the user to tell you how to proceed.";

/// How Claude Code 2.1.331 begins what it tells Claude for a call denied with words; the words
/// follow.
pub const DENIED_SAYING: &str = "The user doesn't want to proceed with this tool use. The tool \
     use was rejected (eg. if it was a file edit, the new_string was NOT written to the file). To \
     tell you how to proceed, the user said:\n";

/// A tool Claude calls, as the CLI names it; an MCP tool (`mcp__<server>__<tool>`) or one this
/// window doesn't know keeps its name.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, strum::EnumString)]
#[cfg_attr(test, derive(strum::EnumIter))]
#[serde(from = "String", into = "String")]
pub enum ToolName {
    Bash,
    BashOutput,
    KillShell,
    Monitor,
    Read,
    NotebookRead,
    Write,
    Edit,
    MultiEdit,
    NotebookEdit,
    Glob,
    Grep,
    #[strum(serialize = "LS")]
    Ls,
    WebFetch,
    WebSearch,
    Task,
    Agent,
    Skill,
    TodoWrite,
    AskUserQuestion,
    ExitPlanMode,
    /// Claude Code's own message to another session, by name or by its inbox's address, or to
    /// one of its subagents.
    SendMessage,
    /// One of Warte's own tools, by the name the program calls it; [`ToolName::from`] reads
    /// those names.
    #[strum(disabled)]
    Warte(WarteTool),
    #[strum(default)]
    Other(String),
}

impl From<String> for ToolName {
    fn from(name: String) -> Self {
        match name.parse::<WarteTool>() {
            Ok(tool) => Self::Warte(tool),
            Err(_) => name.parse().unwrap_or(Self::Other(name)),
        }
    }
}

// strum's Display can't show a variant its parse leaves out, so the names are written here, as
// the CLI gives them; a test reads each back.
impl std::fmt::Display for ToolName {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Self::Warte(tool) => return tool.fmt(formatter),
            Self::Other(name) => name,
            Self::Bash => "Bash",
            Self::BashOutput => "BashOutput",
            Self::KillShell => "KillShell",
            Self::Monitor => "Monitor",
            Self::Read => "Read",
            Self::NotebookRead => "NotebookRead",
            Self::Write => "Write",
            Self::Edit => "Edit",
            Self::MultiEdit => "MultiEdit",
            Self::NotebookEdit => "NotebookEdit",
            Self::Glob => "Glob",
            Self::Grep => "Grep",
            Self::Ls => "LS",
            Self::WebFetch => "WebFetch",
            Self::WebSearch => "WebSearch",
            Self::Task => "Task",
            Self::Agent => "Agent",
            Self::Skill => "Skill",
            Self::TodoWrite => "TodoWrite",
            Self::AskUserQuestion => "AskUserQuestion",
            Self::ExitPlanMode => "ExitPlanMode",
            Self::SendMessage => "SendMessage",
        };
        formatter.write_str(name)
    }
}

impl From<ToolName> for String {
    fn from(name: ToolName) -> Self {
        name.to_string()
    }
}

/// What a call does, as a run of calls sums it up and a permission prompt asks about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Read,
    Edit,
    Write,
    Command,
    Search,
    Web,
    Agent,
    Other,
}

impl ToolName {
    pub fn kind(&self) -> ToolKind {
        match self {
            Self::Read | Self::NotebookRead => ToolKind::Read,
            Self::Edit | Self::MultiEdit | Self::NotebookEdit => ToolKind::Edit,
            Self::Write => ToolKind::Write,
            Self::Bash | Self::BashOutput | Self::KillShell | Self::Monitor => ToolKind::Command,
            Self::Glob | Self::Grep | Self::Ls => ToolKind::Search,
            Self::WebFetch | Self::WebSearch => ToolKind::Web,
            Self::Task | Self::Agent => ToolKind::Agent,
            Self::Skill
            | Self::TodoWrite
            | Self::AskUserQuestion
            | Self::ExitPlanMode
            | Self::SendMessage
            | Self::Warte(_)
            | Self::Other(_) => ToolKind::Other,
        }
    }

    /// Returns whether the call's card opens without a click: it changes files, or is a plan
    /// to approve.
    pub fn opens_expanded(&self) -> bool {
        match self {
            Self::Write
            | Self::Edit
            | Self::MultiEdit
            | Self::NotebookEdit
            | Self::ExitPlanMode => true,
            Self::Bash
            | Self::BashOutput
            | Self::KillShell
            | Self::Monitor
            | Self::Read
            | Self::NotebookRead
            | Self::Glob
            | Self::Grep
            | Self::Ls
            | Self::WebFetch
            | Self::WebSearch
            | Self::Task
            | Self::Agent
            | Self::Skill
            | Self::TodoWrite
            | Self::AskUserQuestion
            | Self::SendMessage
            | Self::Warte(_)
            | Self::Other(_) => false,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    StreamEvent {
        event: StreamEvent,
        parent_tool_use_id: Option<ToolUseId>,
    },
    Assistant {
        message: ApiMessage,
        parent_tool_use_id: Option<ToolUseId>,
        /// Set where Claude Code wrote the message itself, as a turn could not be answered.
        #[serde(default)]
        error: Option<AssistantError>,
    },
    User(UserLine),
    System(System),
    Result(TurnResult),
    RateLimitEvent {
        rate_limit_info: RateLimits,
    },
    ControlRequest {
        request_id: RequestId,
        request: IncomingRequest,
    },
    ControlResponse {
        response: ControlResponse,
    },
    ControlCancelRequest {
        request_id: RequestId,
    },
    /// How far a prompt got that was sent with a `uuid`; others it folds in tell none.
    CommandLifecycle {
        #[serde(default)]
        command_uuid: Option<PromptId>,
        state: CommandState,
    },
    #[serde(other)]
    Other,
}

/// How far a prompt got, as Claude Code 2.1.329 tells it: waiting for a turn, taken into one
/// (its own, or the one under way), done with, or dropped by an interrupt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandState {
    Queued,
    Started,
    Completed,
    Cancelled,
    #[serde(other)]
    Other,
}

/// A raw API stream event.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    MessageStart {
        message: MessageStart,
    },
    ContentBlockStart {
        index: u64,
        content_block: ContentBlock,
    },
    ContentBlockDelta {
        index: u64,
        delta: Delta,
    },
    ContentBlockStop {
        index: u64,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct MessageStart {
    pub id: MessageId,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Delta {
    #[serde(rename = "text_delta")]
    Text { text: String },
    #[serde(rename = "thinking_delta")]
    Thinking { thinking: String },
    #[serde(rename = "input_json_delta")]
    InputJson { partial_json: String },
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Thinking {
        #[serde(default)]
        thinking: String,
    },
    ToolUse {
        id: ToolUseId,
        name: ToolName,
        #[serde(default)]
        input: Value,
    },
    ServerToolUse {
        id: ToolUseId,
        name: ToolName,
        #[serde(default)]
        input: Value,
    },
    ToolResult {
        tool_use_id: ToolUseId,
        content: Option<UserContent>,
        #[serde(default)]
        is_error: bool,
    },
    /// An image the user sent, or a tool returned (a file read, a screenshot).
    Image {
        #[serde(default)]
        source: Option<ReceivedImage>,
    },
    #[serde(other)]
    Other,
}

/// Where an image in a message has its bytes. Its media type isn't taken: the decoder tells
/// from the bytes.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReceivedImage {
    Base64 {
        data: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ApiMessage {
    #[serde(default)]
    pub id: MessageId,
    #[serde(default)]
    pub content: Vec<ContentBlock>,
    #[serde(default)]
    pub usage: Usage,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
}

impl Usage {
    /// Returns the context the request took: everything sent and what came back.
    pub fn context(self) -> u64 {
        self.input_tokens
            + self.cache_creation_input_tokens
            + self.cache_read_input_tokens
            + self.output_tokens
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UserMessage {
    pub content: UserContent,
}

/// Why Claude Code wrote an assistant message itself, as far as the window tells them apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistantError {
    /// Not signed in, or the API refused the sign-in.
    AuthenticationFailed,
    /// The plan's usage limit is reached ("You've hit your 5-hour limit · resets 7:30pm").
    RateLimit,
    #[serde(other)]
    Other,
}

/// A user-role message on the stream: a tool's result, a command's output, or (asked for with
/// `--replay-user-messages`) Claude Code's echo of a message it took in.
#[derive(Debug, Deserialize, Serialize)]
pub struct UserLine {
    pub message: UserMessage,
    #[serde(default, rename = "isReplay")]
    is_replay: bool,
    /// Set on text Claude Code wrote in the user's place, which its own app doesn't show as
    /// theirs.
    #[serde(default, rename = "isSynthetic")]
    is_synthetic: bool,
    #[serde(default)]
    origin: Option<MessageOrigin>,
}

impl UserLine {
    /// Makes a line of the session's own, such as a tool's result.
    pub fn of_session(content: UserContent) -> Self {
        Self {
            message: UserMessage { content },
            is_replay: false,
            is_synthetic: false,
            origin: None,
        }
    }

    /// Makes a line echoed as Claude Code echoes what it took in, as it does a `!` command's rows.
    pub fn replayed(content: UserContent) -> Self {
        Self {
            message: UserMessage { content },
            is_replay: true,
            is_synthetic: false,
            origin: None,
        }
    }

    /// Makes another session's message: `content` in its envelope, the sender's `name`, and
    /// the `body` without the envelope.
    pub fn from_peer(content: String, name: Option<String>, body: Option<String>) -> Self {
        Self {
            message: UserMessage {
                content: UserContent::Text(content),
            },
            is_replay: true,
            is_synthetic: false,
            origin: Some(MessageOrigin::Peer { name, body }),
        }
    }
}

/// Where a user-role message came from (`SDKMessageOrigin`), as far as the window tells them
/// apart.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum MessageOrigin {
    /// Another session, through this one's inbox. `name` is what the sender calls itself, and
    /// `body` the message without its envelope; Claude Code gives both only for a message that
    /// came in one envelope, as its SendMessage sends them.
    Peer {
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        body: Option<String>,
    },
    #[serde(other)]
    Other,
}

/// Who a user-role message on the stream is from, for showing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sender<'a> {
    /// Another session: see `MessageOrigin::Peer`.
    Peer {
        name: Option<&'a str>,
        body: Option<&'a str>,
    },
    /// A message Claude Code took in, echoed: the window's own, shown as it was sent, or a
    /// background task's notice, which the task list shows.
    Replayed,
    /// Text Claude Code wrote in the user's place and sent unechoed: a compaction's summary
    /// (2.1.329 marks nothing else about it on the stream), or instructions for the model.
    Synthetic(&'a str),
    /// Claude Code itself: tool results, what commands print.
    Session,
}

impl UserLine {
    pub fn sender(&self) -> Sender<'_> {
        match (&self.origin, self.is_replay) {
            (Some(MessageOrigin::Peer { name, body }), _) => Sender::Peer {
                name: name.as_deref(),
                body: body.as_deref(),
            },
            // A `!` command's rows come marked as replays, but nothing else shows them.
            (Some(MessageOrigin::Other) | None, true) if !self.is_shell_row() => Sender::Replayed,
            (Some(MessageOrigin::Other) | None, false) if self.is_synthetic => {
                match &self.message.content {
                    UserContent::Text(text) if !self.is_shell_row() => Sender::Synthetic(text),
                    UserContent::Text(_) | UserContent::Blocks(_) => Sender::Session,
                }
            }
            (Some(MessageOrigin::Other) | None, _) => Sender::Session,
        }
    }

    /// Returns whether this is a `!` command's echo or output, as Claude Code 2.1.316 writes
    /// them.
    fn is_shell_row(&self) -> bool {
        matches!(&self.message.content, UserContent::Text(text) if text.starts_with("<bash-"))
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum UserContent {
    Text(String),
    Blocks(Vec<ContentBlock>),
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum System {
    /// Sent at the start of every turn.
    Init {
        session_id: SessionId,
        model: String,
        #[serde(rename = "permissionMode")]
        permission_mode: Mode,
        /// Where the session works now: a worktree, once it entered one.
        cwd: PathBuf,
    },
    /// A long control request of ours (a side question) is under way.
    ControlRequestProgress {
        request_id: RequestId,
        status: Progress,
    },
    Status {
        status: Option<Activity>,
    },
    ThinkingTokens {
        estimated_tokens: u64,
    },
    CompactBoundary,
    /// Denied by a rule or the mode, without asking.
    PermissionDenied {
        tool_use_id: ToolUseId,
    },
    /// Another session's message that Claude Code held rather than let in, and what became of
    /// it (2.1.323). A host can't approve a held message: it comes in only if the policy
    /// changes, and expires otherwise.
    PeerMessageHold {
        state: HoldState,
        /// The sender's name, as it gave one.
        #[serde(default)]
        from_name: Option<String>,
        #[serde(default)]
        cause: Option<HoldCause>,
        #[serde(default)]
        outcome: Option<HoldOutcome>,
    },
    /// An agent program is in another of its own modes now.
    ProgramMode {
        mode: ModeId,
    },
    /// How much of the model's context window an agent program's session uses, and the
    /// window's size, in tokens, as its adapter reports them.
    ContextUsed {
        used: u64,
        size: u64,
    },
    /// The slash commands an agent program offers (ACP `available_commands_update`), sent after
    /// the session opens or when they change.
    Commands {
        commands: Vec<CommandInfo>,
    },
    /// The session's title, updated live (ACP `session_info_update`).
    SessionTitle {
        title: String,
    },
    /// What runs in the background now (subagents, shell commands, monitors), all of it,
    /// whenever that changes. Their tool calls are done by then, so nothing else shows them.
    BackgroundTasksChanged {
        tasks: Vec<BackgroundTask>,
    },
    /// A task began: in the background, or in the foreground with its tool call waiting for it.
    /// Foreground tasks are in no background list until they are moved there.
    TaskStarted {
        task_id: TaskId,
        #[serde(default)]
        task_type: Option<TaskKind>,
        #[serde(default)]
        subagent_type: Option<String>,
        #[serde(default)]
        description: String,
        /// Told for agents and shell commands only.
        #[serde(default)]
        is_backgrounded: Option<bool>,
        #[serde(default)]
        ambient: bool,
    },
    TaskUpdated {
        task_id: TaskId,
        patch: TaskPatch,
    },
    /// A task ended, however it did.
    TaskNotification {
        task_id: TaskId,
    },
    /// How far a task got, now and then while it runs.
    TaskProgress {
        task_id: TaskId,
        usage: TaskUsage,
        #[serde(default)]
        last_tool_name: Option<ToolName>,
        /// A line on what it does now, where Claude Code makes one.
        #[serde(default)]
        summary: Option<String>,
    },
    /// A request to the API failed; Claude Code tries it again after a while.
    ApiRetry {
        attempt: u32,
        max_retries: u32,
        #[serde(default)]
        error_status: Option<u16>,
        #[serde(default)]
        error: RetryCause,
    },
    #[serde(other)]
    Other,
}

/// Why Claude Code tries a request to the API again, as it sorts the failure.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryCause {
    Overloaded,
    RateLimit,
    AuthenticationFailed,
    ServerError,
    CloudCredentialError,
    /// No HTTP status: the connection failed, or something Claude Code doesn't sort.
    #[default]
    #[serde(other)]
    Unknown,
}

/// What a task used so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct TaskUsage {
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub tool_uses: u64,
    #[serde(default)]
    pub duration_ms: u64,
}

/// What `GetTaskOutput` answers: the end of what the command printed, escape sequences and all.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct TaskOutput {
    pub output: String,
    /// The size of all it printed.
    pub total_bytes: u64,
    /// `output` is only the end of it.
    #[serde(default)]
    pub truncated: bool,
}

/// What changed about a task.
#[derive(Debug, Deserialize, Serialize)]
pub struct TaskPatch {
    #[serde(default)]
    pub status: Option<TaskStatus>,
    /// Moved to the background (true).
    #[serde(default)]
    pub is_backgrounded: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Running,
    Paused,
    Completed,
    Failed,
    Killed,
    #[serde(other)]
    Other,
}

impl TaskStatus {
    pub fn ended(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Killed)
    }
}

/// A task Claude Code runs in the background, as its list names it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct BackgroundTask {
    pub task_id: TaskId,
    pub task_type: TaskKind,
    /// An agent's kind ("general-purpose", "Explore").
    #[serde(default)]
    pub subagent_type: Option<String>,
    #[serde(default)]
    pub description: String,
    /// Run for Claude Code itself, not for the conversation; its own list leaves these out.
    #[serde(default)]
    pub ambient: bool,
}

/// Where a held message from another session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldState {
    Held,
    /// It came in after all.
    Released,
    /// It never will.
    Dropped,
    #[serde(other)]
    Other,
}

/// Why Claude Code held another session's message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HoldCause {
    /// The sender runs in the other permission class: it bypasses permissions and this
    /// session asks, or the other way round.
    ModeMismatch,
    /// The sender didn't say how it runs, and this session bypasses permissions.
    NoModeAsserted,
    ModeUnknown,
    /// A `crossSessionInbound` setting of `hold`.
    ExplicitSetting,
    ManagedSetting,
    RepoSetting,
    InvalidSetting,
    BypassDefault,
    #[serde(other)]
    Other,
}

/// Why a held message was dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldOutcome {
    /// Nobody let it in in time, which a session run by Warte can't.
    Expired,
    Refused,
    Dropped,
    /// The session ended with it still held.
    Discarded,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    LocalAgent,
    RemoteAgent,
    /// An agent team's member.
    InProcessTeammate,
    LocalBash,
    LocalWorkflow,
    MonitorMcp,
    MonitorWs,
    #[serde(other)]
    Other,
}

impl TaskKind {
    /// Returns whether this is a subagent: on this machine, in the cloud, or in an agent team.
    pub fn is_agent(self) -> bool {
        matches!(
            self,
            Self::LocalAgent | Self::RemoteAgent | Self::InProcessTeammate
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Progress {
    Started,
    ApiRetry,
    #[serde(other)]
    Other,
}

/// The answer to a `side_question` (the CLI's `/btw`).
#[derive(Debug, Deserialize, Serialize)]
pub struct SideAnswer {
    pub response: String,
    /// Made up by the CLI rather than the model, e.g. "No answer available".
    #[serde(default)]
    pub synthetic: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    Requesting,
    Compacting,
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct TurnResult {
    pub subtype: ResultKind,
    #[serde(default)]
    pub is_error: bool,
    pub result: Option<String>,
    #[serde(default)]
    pub errors: Vec<Value>,
    pub total_cost_usd: Option<f64>,
    #[serde(default, rename = "modelUsage")]
    pub model_usage: HashMap<String, ModelUsage>,
    /// The HTTP status of the API's answer a failed turn ended on; read through
    /// [`TurnResult::sign_in_refused`].
    #[serde(default)]
    pub api_error_status: Option<u16>,
    /// How long the turn took, from the prompt to this.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// What the turn's requests took and gave, over all of them.
    #[serde(default)]
    pub usage: Usage,
}

impl TurnResult {
    /// Returns whether the turn failed because the API refused the sign-in (401), after Claude
    /// Code's retries.
    pub fn sign_in_refused(&self) -> bool {
        self.is_error && self.api_error_status == Some(401)
    }

    /// Returns whether a model answered the turn. A command Claude Code answers itself says
    /// nothing about the sign-in.
    pub fn reached_a_model(&self) -> bool {
        !self.is_error && !self.model_usage.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultKind {
    Success,
    /// Interrupted, among others.
    ErrorDuringExecution,
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ModelUsage {
    #[serde(rename = "contextWindow")]
    pub context_window: Option<u64>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct RateLimits {
    #[serde(default, rename = "unifiedWindows")]
    pub windows: LimitWindows,
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct LimitWindows {
    pub five_hour: Option<LimitWindow>,
    pub seven_day: Option<LimitWindow>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct LimitWindow {
    /// Used, from 0 to 1 (as Slint takes it, for a bar).
    pub utilization: Option<f32>,
    /// When the window starts over (sent in seconds since the epoch).
    #[serde(
        default,
        rename = "resetsAt",
        with = "jiff::fmt::serde::timestamp::second::optional"
    )]
    pub resets_at: Option<jiff::Timestamp>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum IncomingRequest {
    CanUseTool {
        tool_name: ToolName,
        #[serde(default)]
        input: Value,
        /// Rules the CLI offers to remember, which it wants back as they are.
        #[serde(default)]
        permission_suggestions: Vec<Value>,
        #[serde(default)]
        description: String,
        tool_use_id: Option<ToolUseId>,
        /// Claude Code asks that no rule be offered to remember: the one it would save is
        /// broader than this request, or nothing is saved from the answer.
        #[serde(default)]
        suppress_always_allow_rule: bool,
    },
    #[serde(other)]
    Other,
}

impl IncomingRequest {
    /// Makes Warte's question whether another session's message may come in, `from` the
    /// sender of that name, with the message without its envelope. A named sender is offered
    /// to be let in for the session (see [`sender_let_in`]).
    pub fn incoming_message(from: Option<&str>, message: String) -> serde_json::Result<Self> {
        let offered = from
            .map(|from| {
                serde_json::to_value(Suggestion::AddRules {
                    rules: vec![Rule {
                        tool_name: WarteTool::IncomingMessage.to_string(),
                        rule_content: Some(from.to_owned()),
                    }],
                    destination: RuleDestination::Session,
                })
            })
            .transpose()?;
        let input = crate::external::tool_input::IncomingMessageInput {
            from: from.unwrap_or("another session").to_owned(),
            message,
        };
        Ok(Self::CanUseTool {
            tool_name: ToolName::Warte(WarteTool::IncomingMessage),
            input: serde_json::to_value(input)?,
            permission_suggestions: offered.into_iter().collect(),
            description: String::new(),
            tool_use_id: None,
            suppress_always_allow_rule: false,
        })
    }
}

/// Returns the sender you let in for the session when answering an
/// [`IncomingRequest::incoming_message`], if you took that offer.
pub fn sender_let_in(updates: &[PermissionUpdate]) -> Option<String> {
    let incoming = ToolName::Warte(WarteTool::IncomingMessage).to_string();
    updates.iter().find_map(|update| match update {
        PermissionUpdate::Offered(offered) => {
            match serde_json::from_value::<Suggestion>(offered.clone()) {
                Ok(Suggestion::AddRules { rules, .. }) => rules
                    .into_iter()
                    .find(|rule| rule.tool_name == incoming)
                    .and_then(|rule| rule.rule_content),
                Ok(
                    Suggestion::SetMode { .. }
                    | Suggestion::AddDirectories { .. }
                    | Suggestion::Other,
                )
                | Err(_) => None,
            }
        }
        PermissionUpdate::SetMode { .. } => None,
    })
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum ControlResponse {
    Success {
        request_id: RequestId,
        #[serde(default)]
        response: Value,
    },
    Error {
        request_id: RequestId,
        #[serde(default)]
        error: String,
    },
}

/// The answer to `initialize`: what the CLI offers.
#[derive(Debug, Default, Deserialize, Serialize)]
pub struct Initialized {
    #[serde(default)]
    pub models: Vec<ModelInfo>,
    #[serde(default)]
    pub commands: Vec<CommandInfo>,
    #[serde(default)]
    pub account: Account,
    #[serde(default)]
    pub claude_code_version: String,
    /// An agent program's own modes; Claude Code's answer has none, its modes are
    /// [`PermissionMode`]'s.
    #[serde(default, rename = "programModes")]
    pub program_modes: Option<ProgramModes>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ModelInfo {
    pub value: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
    #[serde(default, rename = "resolvedModel")]
    pub resolved_model: String,
    #[serde(default)]
    pub description: String,
    /// The effort levels the model takes, lowest first; none for a model without effort.
    #[serde(default, rename = "supportedEffortLevels")]
    pub effort_levels: Vec<EffortLevel>,
}

/// How hard Claude Code's model works on a turn, as `--effort` and `/effort` name it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, strum::Display, strum::EnumString,
)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::Xhigh => "Extra high",
            Self::Max => "Max",
        }
    }

    /// Returns what the level does, in Claude Code 2.1.329's words for `/effort`.
    pub fn description(self) -> &'static str {
        match self {
            Self::Low => "Quick, straightforward implementation",
            Self::Medium => "Balanced approach with standard testing",
            Self::High => "Comprehensive implementation with extensive testing",
            Self::Xhigh => "Extended reasoning with thorough analysis",
            Self::Max => "Maximum capability with deepest reasoning",
        }
    }
}

/// An effort level as Claude Code reports it: one the menu knows, or a later one named as
/// Claude Code names it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum EffortLevel {
    Known(Effort),
    Unknown(String),
}

impl EffortLevel {
    pub fn label(&self) -> &str {
        match self {
            Self::Known(effort) => effort.label(),
            Self::Unknown(name) => name,
        }
    }

    pub fn description(&self) -> &str {
        match self {
            Self::Known(effort) => effort.description(),
            Self::Unknown(_) => "As the program names it",
        }
    }
}

impl std::fmt::Display for EffortLevel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Known(effort) => effort.fmt(formatter),
            Self::Unknown(name) => formatter.write_str(name),
        }
    }
}

/// Settings set for the session alone, over those of the settings files (`apply_flag_settings`).
#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct FlagSettings {
    #[serde(rename = "effortLevel")]
    pub effort: EffortLevel,
}

/// Who chose a session's name (`rename_session`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RenameSource {
    /// You, in the window: Claude Code counts it as your own rename.
    Host,
}

/// What `get_settings` answers, as far as the window reads it.
#[derive(Debug, Deserialize, Serialize)]
pub struct SettingsAnswer {
    pub applied: AppliedSettings,
}

/// The settings in force for the session's next turn.
#[derive(Debug, Deserialize, Serialize)]
pub struct AppliedSettings {
    /// The model, resolved ("claude-opus-5-5"); told before the first turn, which `init`
    /// isn't.
    #[serde(default)]
    pub model: Option<String>,
    /// `None` while the model takes no effort.
    #[serde(default)]
    pub effort: Option<EffortLevel>,
    /// The effort levels the active model takes, when the program reports them dynamically per
    /// model (ACP `configOptions` `thought_level`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "effortLevels"
    )]
    pub effort_levels: Option<Vec<EffortLevel>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CommandInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "argumentHint")]
    pub argument_hint: String,
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct Account {
    #[serde(default)]
    pub email: String,
    #[serde(default, rename = "subscriptionType")]
    pub subscription_type: String,
    #[serde(default)]
    pub organization: String,
    #[serde(default, rename = "apiProvider")]
    pub api_provider: String,
}

/// The answer to `get_usage` (the CLI's `/usage`), as far as the window shows it.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Default, Clone, PartialEq, Deserialize, Serialize)]
pub struct UsageReport {
    /// None where the program doesn't count the session's cost and time: Warte's ACP adapter
    /// sends none.
    #[serde(default)]
    pub session: Option<SessionUsage>,
    /// Null where the sign-in is a token handed to Claude Code, which may not ask for them
    /// (Claude Code 2.1.316).
    #[serde(
        default,
        deserialize_with = "null_as_default",
        serialize_with = "present"
    )]
    pub rate_limits: RateLimitReport,
    /// Null where nobody is signed in (Claude Code 2.1.316).
    #[serde(
        default,
        deserialize_with = "null_as_default",
        serialize_with = "present"
    )]
    pub behaviors: Behaviors,
}

#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Default, Clone, PartialEq, Deserialize, Serialize)]
pub struct RateLimitReport {
    #[serde(default)]
    pub limits: Vec<PlanLimit>,
}

#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Default, Clone, PartialEq, Deserialize, Serialize)]
pub struct SessionUsage {
    #[serde(default)]
    #[cfg_attr(test, generator(crate::ipc::generate::float64()))]
    pub total_cost_usd: f64,
    #[serde(default)]
    pub total_api_duration_ms: u64,
    #[serde(default)]
    pub total_duration_ms: u64,
    #[serde(default)]
    pub total_lines_added: u64,
    #[serde(default)]
    pub total_lines_removed: u64,
    #[serde(default)]
    pub model_usage: HashMap<String, ModelTokens>,
}

/// A model's share of the session, as `modelUsage` names it (camelCase) or snake_case.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Default, Clone, PartialEq, Deserialize, Serialize)]
pub struct ModelTokens {
    #[serde(default, alias = "inputTokens")]
    pub input_tokens: u64,
    #[serde(default, alias = "outputTokens")]
    pub output_tokens: u64,
    #[serde(default, alias = "cacheReadInputTokens")]
    pub cache_read_input_tokens: u64,
    #[serde(default, alias = "cacheCreationInputTokens")]
    pub cache_creation_input_tokens: u64,
    #[serde(default, alias = "costUSD")]
    #[cfg_attr(test, generator(crate::ipc::generate::float64()))]
    pub cost_usd: f64,
}

/// A limit of the plan: the session's five hours, the week's, the week's for one model.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct PlanLimit {
    pub kind: LimitKind,
    #[serde(default)]
    #[cfg_attr(test, generator(crate::ipc::generate::float32()))]
    pub percent: f32,
    #[cfg_attr(test, generator(crate::ipc::generate::optional_timestamp()))]
    pub resets_at: Option<jiff::Timestamp>,
    pub scope: Option<LimitScope>,
    /// What the limit is called, where its kind doesn't say: Warte's ACP adapter names agy's
    /// quotas so. Claude Code sends none.
    #[serde(default)]
    pub label: Option<String>,
}

#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitKind {
    /// The five hours a session window lasts.
    Session,
    WeeklyAll,
    /// The week's, for one model.
    WeeklyScoped,
    #[serde(other)]
    Other,
}

#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct LimitScope {
    pub model: Option<ScopeModel>,
}

#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ScopeModel {
    pub display_name: Option<String>,
}

/// How the account was used over the last day and week, with what the CLI recommends.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Default, Clone, PartialEq, Deserialize, Serialize)]
pub struct Behaviors {
    pub day: Option<Period>,
    pub week: Option<Period>,
}

#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Period {
    #[serde(default)]
    pub request_count: u64,
    #[serde(default)]
    pub session_count: u64,
    #[serde(default)]
    pub recommendations: Vec<Recommendation>,
    #[serde(default)]
    pub agents: Vec<Share>,
    #[serde(default)]
    pub skills: Vec<Share>,
}

#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Recommendation {
    pub title: String,
    #[serde(default)]
    pub detail: String,
    /// Of the period's requests, in percent, that it is about.
    #[serde(default)]
    #[cfg_attr(test, generator(crate::ipc::generate::float32()))]
    pub pct: f32,
}

#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Share {
    pub name: String,
    #[serde(default)]
    #[cfg_attr(test, generator(crate::ipc::generate::float32()))]
    pub pct: f32,
}

/// The answer to `get_context_usage` (the CLI's `/context`).
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextReport {
    #[serde(default)]
    pub categories: Vec<ContextCategory>,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub max_tokens: u64,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ContextCategory {
    pub name: String,
    #[serde(default)]
    pub tokens: u64,
    #[serde(default)]
    pub kind: ContextKind,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextKind {
    #[default]
    Used,
    /// Loaded only when needed (tools and skills held back).
    Deferred,
    /// Kept free for compacting.
    Buffer,
    Free,
    #[serde(other)]
    Other,
}

/// A rule the CLI suggests remembering, as far as the window names it.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Suggestion {
    AddRules {
        rules: Vec<Rule>,
        #[serde(default)]
        destination: RuleDestination,
    },
    SetMode {
        mode: Mode,
    },
    AddDirectories {
        directories: Vec<String>,
        #[serde(default)]
        destination: RuleDestination,
    },
    #[serde(other)]
    Other,
}

/// Where a remembered rule is kept, and so for how long it holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RuleDestination {
    #[default]
    Session,
    /// `.claude/settings.local.json` in the project.
    LocalSettings,
    /// `.claude/settings.json` in the project, shared with everyone who checks it out.
    ProjectSettings,
    /// `~/.claude/settings.json`: every project.
    UserSettings,
    #[serde(other)]
    Other,
}

/// A rule the CLI offers to remember: read once, and given back as it came.
#[derive(Debug, Clone)]
pub struct Offered {
    /// What the window understood of it; `None` when it didn't, and offers it not.
    pub rule: Option<Suggestion>,
    pub raw: Value,
}

impl Offered {
    pub fn read(raw: Value) -> Self {
        let rule = match Suggestion::deserialize(&raw) {
            Ok(Suggestion::Other) => None,
            Ok(rule) => Some(rule),
            Err(error) => {
                tracing::debug!(%error, "a suggested rule that doesn't parse");
                None
            }
        };
        Self { rule, raw }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Rule {
    #[serde(rename = "toolName")]
    pub tool_name: String,
    #[serde(rename = "ruleContent")]
    pub rule_content: Option<String>,
}

/// AskUserQuestion's input, given back with the user's answers (by question). What else Claude
/// sent goes back as it came.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Questions {
    pub questions: Vec<Question>,
    /// The user's alone: answers Claude puts in its input are dropped, not taken as theirs.
    #[serde(
        default,
        deserialize_with = "dropped",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub answers: BTreeMap<String, String>,
    /// The user's notes, and the preview of the option they picked, by question: theirs alone,
    /// as the answers are.
    #[serde(
        default,
        deserialize_with = "dropped",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub annotations: BTreeMap<String, Annotation>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// The answers in AskUserQuestion's input as the window gives it back, by question: as Claude
/// Code reads them, and the browser demo's Claude.
#[derive(Debug, Default, Deserialize)]
pub struct GivenAnswers {
    #[serde(default)]
    pub answers: BTreeMap<String, String>,
}

/// What the user adds to an answer, as AskUserQuestion takes it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Annotation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub question: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub header: String,
    #[serde(default)]
    pub options: Vec<QuestionOption>,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct QuestionOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// What the option would look like (code, a mockup), shown beside the options in a
    /// monospace box.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preview: String,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// Reads a field's value and drops it, so that it isn't kept as an unknown field either.
fn dropped<'de, D: serde::Deserializer<'de>, T: Default>(deserializer: D) -> Result<T, D::Error> {
    serde::de::IgnoredAny::deserialize(deserializer).map(|_| T::default())
}

/// Reads a field given as null as one left out, which `#[serde(default)]` alone doesn't cover.
fn null_as_default<'de, D: serde::Deserializer<'de>, T: Default + Deserialize<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    Option::<T>::deserialize(deserializer).map(Option::unwrap_or_default)
}

/// Writes a [`null_as_default`] field as the `Option` it reads: JSON gets the bare value, and
/// postcard, which isn't self-describing, the `Some` it reads back.
fn present<S: serde::Serializer, T: Serialize>(
    value: &T,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    Some(value).serialize(serializer)
}

/// ExitPlanMode's input, given back with the plan as the user annotated it.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PlanInput {
    pub plan: String,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// A line of a saved transcript (`~/.claude/projects/<project>/<id>.jsonl`).
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum TranscriptLine {
    User {
        message: UserMessage,
        #[serde(default, rename = "isMeta")]
        is_meta: bool,
        #[serde(default, rename = "isSidechain")]
        is_sidechain: bool,
        /// Set on the summary of the conversation that `/compact` left in its place.
        #[serde(default, rename = "isCompactSummary")]
        is_compact_summary: bool,
        /// Set on a message another session sent (which is also `isMeta`).
        #[serde(default)]
        origin: Option<MessageOrigin>,
    },
    Assistant {
        message: ApiMessage,
        #[serde(default, rename = "isSidechain")]
        is_sidechain: bool,
    },
    System(System),
    CustomTitle {
        #[serde(rename = "customTitle")]
        custom_title: String,
    },
    AiTitle {
        #[serde(rename = "aiTitle")]
        ai_title: String,
    },
    Summary {
        summary: String,
    },
    /// The worktree the session works in, written as it goes; `None` once it left it.
    WorktreeState {
        #[serde(rename = "worktreeSession")]
        worktree: Option<WorktreeSession>,
    },
    #[serde(other)]
    Other,
}

/// A transcript line as it is written: the line, and the session, folder and time it is of.
#[derive(Debug, Serialize)]
pub struct TranscriptEntry<'a> {
    #[serde(flatten)]
    pub line: &'a TranscriptLine,
    #[serde(rename = "sessionId")]
    pub session_id: &'a SessionId,
    pub cwd: &'a std::path::Path,
    pub timestamp: jiff::Timestamp,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WorktreeSession {
    #[serde(rename = "worktreePath")]
    pub path: PathBuf,
    #[serde(rename = "worktreeName", default)]
    pub name: String,
    #[serde(rename = "worktreeBranch", default)]
    pub branch: String,
}

/// The folder a transcript line says the session worked in, read from its first lines.
#[derive(Debug, Deserialize, Serialize)]
pub struct TranscriptCwd {
    pub cwd: PathBuf,
}

/// Enough of a line to or from the process to tell its `init`, permission requests and their
/// answers apart. The daemon passes the line itself on unchanged.
#[derive(Debug, Deserialize, Serialize)]
pub struct ControlPeek {
    #[serde(rename = "type")]
    pub kind: PeekedKind,
    #[serde(default)]
    pub subtype: Option<PeekedSubtype>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub response: Option<PeekedResponse>,
    #[serde(default)]
    pub task_id: Option<TaskId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PeekedKind {
    System,
    ControlRequest,
    ControlCancelRequest,
    ControlResponse,
    /// From the window, a prompt: a turn starts.
    User,
    /// From the process, a turn's end.
    Result,
    /// From the process, what Claude says, whole or streamed. With no prompt of ours under
    /// way, it is a turn the session started itself, for another session's message.
    Assistant,
    StreamEvent,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PeekedSubtype {
    Init,
    BackgroundTasksChanged,
    TaskStarted,
    TaskUpdated,
    TaskNotification,
    TaskProgress,
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PeekedResponse {
    #[serde(default)]
    pub request_id: Option<String>,
}

/// A line to the CLI's input. The ACP adapter reads it too, standing in for the CLI.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Input {
    /// A prompt, as the user wrote it.
    User {
        message: Prompt,
        /// Only a subagent's prompts have one.
        parent_tool_use_id: Option<String>,
        session_id: String,
        /// What Claude Code's `command_lifecycle` names the prompt by.
        uuid: PromptId,
    },
    ControlRequest {
        request_id: RequestId,
        request: ControlRequest,
    },
    /// The answer to one of the CLI's control requests.
    ControlResponse { response: Reply },
    /// A `!` command, which the CLI runs in a shell beside the conversation without the model
    /// seeing it, answering with replayed user rows: its echo (`<bash-input>`), then its output.
    /// One runs at a time; an interrupt stops it. Undocumented: the SDK's schema marks it
    /// internal (Claude Code 2.1.316).
    BashCommand {
        command: String,
        /// A repeat of an id is skipped.
        uuid: uuid::Uuid,
    },
}

impl Input {
    /// Makes a prompt: the `!` command rows since the last prompt, as the terminal gives them
    /// to the model, then the images, then the text. A prompt of text alone stays a plain
    /// string.
    pub fn prompt_with(
        prompt: PromptId,
        shell: &[String],
        images: Vec<ImageBlock>,
        text: &str,
    ) -> Self {
        if shell.is_empty() && images.is_empty() {
            return Self::user(prompt, Content::Text(text.to_owned()));
        }
        let mut blocks: Vec<Block> = shell
            .iter()
            .map(|row| Block::Text { text: row.clone() })
            .collect();
        blocks.extend(images.into_iter().map(Block::Image));
        if !text.is_empty() {
            blocks.push(Block::Text {
                text: text.to_owned(),
            });
        }
        Self::user(prompt, Content::Blocks(blocks))
    }

    pub fn bash_command(command: &str) -> Self {
        Self::BashCommand {
            command: command.to_owned(),
            uuid: uuid::Uuid::new_v4(),
        }
    }

    fn user(prompt: PromptId, content: Content) -> Self {
        Self::User {
            message: Prompt {
                role: Role::User,
                content,
            },
            parent_tool_use_id: None,
            session_id: "default".to_owned(),
            uuid: prompt,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Prompt {
    role: Role,
    pub content: Content,
}

/// A prompt's content: its text alone, or blocks of images and text. Untagged is safe here, as
/// one is a string and the other an array.
#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Content {
    Text(String),
    Blocks(Vec<Block>),
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    Image(ImageBlock),
    Text { text: String },
}

// A transcript keeps an image without its media type (see `ReceivedImage`).
impl From<Content> for UserContent {
    fn from(content: Content) -> Self {
        match content {
            Content::Text(text) => Self::Text(text),
            Content::Blocks(blocks) => Self::Blocks(
                blocks
                    .into_iter()
                    .map(|block| match block {
                        Block::Image(image) => ContentBlock::Image {
                            source: Some(ReceivedImage::Base64 {
                                data: image.source.data,
                            }),
                        },
                        Block::Text { text } => ContentBlock::Text { text },
                    })
                    .collect(),
            ),
        }
    }
}

/// An image in a prompt, its bytes base64-encoded.
#[derive(Debug, Deserialize, Serialize)]
pub struct ImageBlock {
    source: ImageSource,
}

impl ImageBlock {
    pub fn base64(media_type: MediaType, data: String) -> Self {
        Self {
            source: ImageSource {
                kind: SourceKind::Base64,
                media_type,
                data,
            },
        }
    }

    pub fn media_type(&self) -> MediaType {
        self.source.media_type
    }

    /// Returns the image's bytes, base64-encoded.
    pub fn data(&self) -> &str {
        &self.source.data
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct ImageSource {
    #[serde(rename = "type")]
    kind: SourceKind,
    media_type: MediaType,
    data: String,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum SourceKind {
    Base64,
}

/// The image formats Warte sends: Anthropic's vision docs, "Claude supports JPEG, PNG, GIF,
/// and WebP images (`image/jpeg`, `image/png`, `image/gif`, `image/webp`)". Named so in JSON;
/// postcard, between Warte's processes, writes only the variant.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    strum::AsRefStr,
    strum::Display,
    strum::EnumString,
)]
pub enum MediaType {
    #[serde(rename = "image/png")]
    #[strum(serialize = "image/png")]
    Png,
    #[serde(rename = "image/jpeg")]
    #[strum(serialize = "image/jpeg")]
    Jpeg,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    User,
}

/// What the window asks of the CLI.
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum ControlRequest {
    Initialize {
        /// Set when the window stops tasks one by one (`StopTask`), so an interrupt ends only
        /// the turn and background tasks run on. The first window to initialize a process
        /// decides it.
        #[serde(rename = "perTaskStopAffordance")]
        per_task_stop_affordance: bool,
    },
    Interrupt,
    /// Stops one task (a subagent, a command, a monitor).
    StopTask {
        task_id: TaskId,
    },
    /// Asks for the last 8 KiB a background command printed, as the terminal's `/tasks`
    /// shows it.
    GetTaskOutput {
        task_id: TaskId,
    },
    SetModel {
        model: String,
    },
    SetPermissionMode {
        mode: PermissionMode,
    },
    /// Sets settings for the session alone: the effort, as `/effort` does.
    ApplyFlagSettings {
        settings: FlagSettings,
    },
    /// Asks for the settings in force, answered as [`SettingsAnswer`].
    GetSettings,
    /// Names the session, as `/rename` does: its title in the session lists, and the name
    /// other sessions know it by.
    RenameSession {
        title: String,
        source: RenameSource,
        /// Refused if the process has moved on to another session meanwhile.
        session_id: SessionId,
    },
    /// One of an agent program's own modes, which only its adapter takes.
    SetProgramMode {
        mode: ModeId,
    },
    /// `/btw`: a question on the side, with the side questions answered so far.
    SideQuestion {
        question: String,
        history: Vec<SideTurn>,
    },
    /// `/usage`.
    GetUsage,
    /// `/context`.
    GetContextUsage,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct SideTurn {
    pub question: String,
    pub response: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum Reply {
    Success {
        request_id: RequestId,
        response: PermissionResult,
    },
    /// Turns down a request the window doesn't handle.
    Error {
        request_id: RequestId,
        error: String,
    },
}

/// The answer to a permission request (`can_use_tool`).
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "behavior", rename_all = "snake_case")]
pub enum PermissionResult {
    #[serde(rename_all = "camelCase")]
    Allow {
        updated_input: ToolInput,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        updated_permissions: Vec<PermissionUpdate>,
    },
    Deny {
        message: String,
        /// Ends the turn, as denying with nothing said does in the terminal.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        interrupt: bool,
    },
}

/// What an allowed tool runs with: as Claude asked, or with your part in it. It reads back as
/// [`ToolInput::AsAsked`], since the JSON doesn't say which part was yours.
#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged, from = "Value")]
pub enum ToolInput {
    AsAsked(Value),
    Plan(PlanInput),
    Answered(Questions),
}

impl From<Value> for ToolInput {
    fn from(input: Value) -> Self {
        Self::AsAsked(input)
    }
}

/// A rule to remember along with an answer. Read back as it was written,
/// [`PermissionUpdate::Offered`].
#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "camelCase", from = "Value")]
pub enum PermissionUpdate {
    SetMode {
        mode: PermissionMode,
        destination: Destination,
    },
    /// One the CLI offered, as it wants it back.
    #[serde(untagged)]
    Offered(Value),
}

impl From<Value> for PermissionUpdate {
    fn from(update: Value) -> Self {
        Self::Offered(update)
    }
}

/// For how long a remembered rule holds.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Destination {
    Session,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn each_tool_reads_back_by_the_name_it_shows() {
        for tool in <ToolName as strum::IntoEnumIterator>::iter() {
            if matches!(tool, ToolName::Other(_)) {
                continue;
            }
            assert_eq!(ToolName::from(tool.to_string()), tool, "{tool}");
        }
        assert_eq!(ToolName::Ls.to_string(), "LS");
        let unknown = ToolName::from("mcp__github__create_issue".to_owned());
        assert_eq!(unknown.to_string(), "mcp__github__create_issue");
    }

    #[test]
    fn a_transcript_entry_carries_its_session_folder_and_time() {
        let line = TranscriptLine::AiTitle {
            ai_title: "Listing files".to_owned(),
        };
        let session = SessionId::try_from("11111111-2222-4333-8444-555555555555".to_owned())
            .expect("a session id");
        let written = serde_json::to_value(TranscriptEntry {
            line: &line,
            session_id: &session,
            cwd: std::path::Path::new("/work"),
            timestamp: jiff::Timestamp::UNIX_EPOCH,
        })
        .expect("a written entry");
        assert_eq!(
            written,
            json!({
                "type": "ai-title",
                "aiTitle": "Listing files",
                "sessionId": "11111111-2222-4333-8444-555555555555",
                "cwd": "/work",
                "timestamp": "1970-01-01T00:00:00Z",
            })
        );
        let read: TranscriptLine = serde_json::from_value(written).expect("a line read back");
        assert!(
            matches!(read, TranscriptLine::AiTitle { ai_title } if ai_title == "Listing files")
        );
    }

    #[test]
    fn a_refused_sign_in_is_told_apart() {
        let result = |line: Value| match serde_json::from_value(line) {
            Ok(Message::Result(result)) => result,
            other => panic!("a result, not {other:?}"),
        };
        let refused = result(json!({
            "type": "result", "subtype": "success", "is_error": true,
            "result": "Failed to authenticate. API Error: 401 OAuth access token is invalid.",
            "terminal_reason": "api_error", "api_error_status": 401, "duration_api_ms": 0,
            "total_cost_usd": 0, "modelUsage": {}, "permission_denials": [],
        }));
        assert!(refused.sign_in_refused());
        let overloaded = result(json!({
            "type": "result", "subtype": "success", "is_error": true,
            "result": "API Error: 529 Overloaded", "api_error_status": 529,
        }));
        assert!(!overloaded.sign_in_refused());
        let done = result(json!({
            "type": "result", "subtype": "success", "is_error": false, "result": "ok",
            "total_cost_usd": 0.001,
        }));
        assert!(!done.sign_in_refused());
    }

    #[test]
    fn being_signed_out_is_told_apart() {
        let said = serde_json::from_value::<Message>(json!({
            "type": "assistant",
            "message": { "role": "assistant", "content": [
                { "type": "text", "text": "Not logged in · Please run /login" }
            ] },
            "parent_tool_use_id": null,
            "error": "authentication_failed",
        }))
        .expect("Claude Code's own line");
        assert!(matches!(
            said,
            Message::Assistant {
                error: Some(AssistantError::AuthenticationFailed),
                ..
            }
        ));
        let answer = serde_json::from_value::<Message>(json!({
            "type": "assistant",
            "message": { "role": "assistant", "content": [] },
            "parent_tool_use_id": null,
        }))
        .expect("a model's line");
        assert!(matches!(answer, Message::Assistant { error: None, .. }));
        let unknown = serde_json::from_value::<Message>(json!({
            "type": "assistant",
            "message": { "role": "assistant", "content": [] },
            "parent_tool_use_id": null,
            "error": "something_new",
        }))
        .expect("an error this window doesn't know");
        assert!(matches!(
            unknown,
            Message::Assistant {
                error: Some(AssistantError::Other),
                ..
            }
        ));
    }

    #[test]
    fn reaching_the_usage_limit_is_told_apart() {
        let said = serde_json::from_value::<Message>(json!({
            "type": "assistant",
            "message": { "role": "assistant", "content": [
                { "type": "text", "text": "You've hit your 5-hour limit · resets 7:30pm (Europe/Berlin)" }
            ] },
            "parent_tool_use_id": null,
            "error": "rate_limit",
        }))
        .expect("Claude Code's own line");
        assert!(matches!(
            said,
            Message::Assistant {
                error: Some(AssistantError::RateLimit),
                ..
            }
        ));
    }

    #[test]
    fn a_command_answered_by_claude_code_says_nothing_of_the_sign_in() {
        let result = |line: Value| {
            serde_json::from_value::<TurnResult>(line)
                .expect("a result")
                .reached_a_model()
        };
        assert!(result(json!({
            "subtype": "success", "is_error": false,
            "modelUsage": { "claude-haiku": { "inputTokens": 1, "contextWindow": 1000 } },
        })));
        assert!(!result(json!({
            "subtype": "success", "is_error": false, "modelUsage": {},
        })));
        assert!(!result(json!({ "subtype": "success", "is_error": true })));
    }

    #[test]
    fn usage_given_as_null_reads_as_no_usage() {
        let report: UsageReport = serde_json::from_value(json!({
            "session": null,
            "rate_limits": null,
            "behaviors": null,
        }))
        .expect("nothing known yet is no error");
        assert!(report.rate_limits.limits.is_empty());
        assert!(report.behaviors.day.is_none());

        let report: UsageReport = serde_json::from_value(json!({
            "rate_limits": { "limits": [{ "kind": "session", "percent": 8.0, "resets_at": null, "scope": null }] },
        }))
        .expect("a report");
        assert_eq!(report.rate_limits.limits.len(), 1);
    }

    #[test]
    fn user_lines_say_who_sent_them() {
        let user_line = |line: Value| match serde_json::from_value(line) {
            Ok(Message::User(line)) => line,
            other => panic!("a user line, not {other:?}"),
        };
        let enveloped = user_line(json!({
            "type": "user",
            "message": { "role": "user", "content": "Another Claude session sent a message:\n<cross-session-message from=\"uds:/s.sock\" from-name=\"replay-tester\">\nReply with pong\n</cross-session-message>" },
            "parent_tool_use_id": null,
            "isReplay": true,
            "isSynthetic": true,
            "origin": { "kind": "peer", "from": "unknown", "verifiedPeerPid": 238_858,
                        "name": "replay-tester", "body": "Reply with pong" },
        }));
        assert_eq!(
            enveloped.sender(),
            Sender::Peer {
                name: Some("replay-tester"),
                body: Some("Reply with pong"),
            }
        );
        let bare = user_line(json!({
            "type": "user",
            "message": { "role": "user", "content": "[A message from b]\n\nhello" },
            "isReplay": true,
            "origin": { "kind": "peer", "from": "unknown" },
        }));
        assert_eq!(
            bare.sender(),
            Sender::Peer {
                name: None,
                body: None,
            }
        );
        let own = user_line(json!({
            "type": "user",
            "message": { "role": "user", "content": "Hi" },
            "isReplay": true,
        }));
        assert_eq!(own.sender(), Sender::Replayed);
        let notice = user_line(json!({
            "type": "user",
            "message": { "role": "user", "content": "<task-notification>done</task-notification>" },
            "isReplay": true,
            "origin": { "kind": "task-notification" },
        }));
        assert_eq!(notice.sender(), Sender::Replayed);
        for shell_row in [
            "<bash-input>echo hi</bash-input>",
            "<bash-stdout>hi</bash-stdout><bash-stderr></bash-stderr><bash-exit-code>0</bash-exit-code>",
        ] {
            let row = user_line(json!({
                "type": "user",
                "message": { "role": "user", "content": shell_row },
                "parent_tool_use_id": null,
                "isReplay": true,
            }));
            assert_eq!(row.sender(), Sender::Session, "{shell_row}");
        }
        let result = user_line(json!({
            "type": "user",
            "message": { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": "t1", "content": "a.txt" },
            ] },
        }));
        assert_eq!(result.sender(), Sender::Session);
        // As Claude Code 2.1.329 sends the summary `/compact` leaves.
        let summary = user_line(json!({
            "type": "user",
            "message": { "role": "user", "content": "This session is being continued…" },
            "parent_tool_use_id": null,
            "isReplay": false,
            "isSynthetic": true,
        }));
        assert_eq!(
            summary.sender(),
            Sender::Synthetic("This session is being continued…")
        );
    }

    #[test]
    fn messages_parse_as_the_cli_sends_them() {
        let line = json!({
            "type": "control_request",
            "request_id": "r1",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Write",
                "input": { "file_path": "/a" },
                "permission_suggestions": [
                    { "type": "setMode", "mode": "acceptEdits", "destination": "session" },
                ],
                "tool_use_id": "t1",
            },
        });
        let Ok(Message::ControlRequest {
            request:
                IncomingRequest::CanUseTool {
                    tool_name,
                    permission_suggestions,
                    ..
                },
            ..
        }) = serde_json::from_value(line)
        else {
            panic!("a permission request");
        };
        assert_eq!(tool_name, ToolName::Write);
        assert_eq!(permission_suggestions.len(), 1);

        let line = json!({ "type": "system", "subtype": "hook_started", "session_id": "s" });
        assert!(matches!(
            serde_json::from_value(line),
            Ok(Message::System(System::Other))
        ));

        // As Claude Code 2.1.316's code writes it: a failed connection has no status, and a
        // cause it may name later is taken as unknown.
        let retry = |error_status: Value, error: &str| {
            let line = json!({
                "type": "system",
                "subtype": "api_retry",
                "attempt": 2,
                "max_retries": 10,
                "retry_delay_ms": 1200,
                "error_status": error_status,
                "error": error,
                "no_response": { "waited_ms": 30000, "retry_wait_ms": 1200 },
                "uuid": "u",
                "session_id": "s",
            });
            match serde_json::from_value(line) {
                Ok(Message::System(System::ApiRetry {
                    attempt: 2,
                    max_retries: 10,
                    error_status,
                    error,
                })) => (error_status, error),
                other => panic!("a retry, not {other:?}"),
            }
        };
        assert_eq!(retry(Value::Null, "unknown"), (None, RetryCause::Unknown));
        assert_eq!(
            retry(json!(529), "overloaded"),
            (Some(529), RetryCause::Overloaded)
        );
        assert_eq!(
            retry(json!(500), "a_cause_to_come"),
            (Some(500), RetryCause::Unknown)
        );

        // As Claude Code 2.1.316 wrote it, with a background agent and a command running.
        let line = json!({
            "type": "system",
            "subtype": "background_tasks_changed",
            "tasks": [
                { "task_id": "abd53f17ea727bd1f", "run_id": "0mvy7o1km-7d6f4be0", "task_type": "local_agent", "subagent_type": "general-purpose", "description": "Count to three" },
                { "task_id": "bd2gnyclv", "run_id": "0mvy7o1vc-5d0c7ae5", "task_type": "local_bash", "description": "Sleep three seconds" },
                { "task_id": "x", "task_type": "a_kind_to_come", "description": "Something new", "ambient": true },
            ],
            "uuid": "u",
            "session_id": "s",
        });
        let Ok(Message::System(System::BackgroundTasksChanged { tasks })) =
            serde_json::from_value(line)
        else {
            panic!("the background tasks");
        };
        assert_eq!(
            tasks,
            [
                BackgroundTask {
                    task_id: TaskId("abd53f17ea727bd1f".to_owned()),
                    task_type: TaskKind::LocalAgent,
                    subagent_type: Some("general-purpose".to_owned()),
                    description: "Count to three".to_owned(),
                    ambient: false,
                },
                BackgroundTask {
                    task_id: TaskId("bd2gnyclv".to_owned()),
                    task_type: TaskKind::LocalBash,
                    subagent_type: None,
                    description: "Sleep three seconds".to_owned(),
                    ambient: false,
                },
                BackgroundTask {
                    task_id: TaskId("x".to_owned()),
                    task_type: TaskKind::Other,
                    subagent_type: None,
                    description: "Something new".to_owned(),
                    ambient: true,
                },
            ]
        );
        let line = json!({ "type": "keep_alive" });
        assert!(matches!(serde_json::from_value(line), Ok(Message::Other)));
    }

    #[test]
    fn task_events_name_their_task() {
        let parse = |line: Value| serde_json::from_value::<Message>(line).ok();
        let started = parse(json!({
            "type": "system",
            "subtype": "task_started",
            "task_id": "a1",
            "tool_use_id": "toolu_1",
            "description": "Find the parser",
            "subagent_type": "Explore",
            "is_backgrounded": false,
            "task_type": "local_agent",
            "uuid": "u",
            "session_id": "s",
        }));
        let Some(Message::System(System::TaskStarted {
            task_id,
            task_type,
            subagent_type,
            is_backgrounded,
            ambient,
            ..
        })) = started
        else {
            panic!("a task's start");
        };
        assert_eq!(task_id, TaskId("a1".to_owned()));
        assert_eq!(task_type, Some(TaskKind::LocalAgent));
        assert_eq!(subagent_type.as_deref(), Some("Explore"));
        assert_eq!((is_backgrounded, ambient), (Some(false), false));

        let updated = parse(json!({
            "type": "system",
            "subtype": "task_updated",
            "task_id": "a1",
            "patch": { "is_backgrounded": true, "status": "running" },
            "uuid": "u",
            "session_id": "s",
        }));
        let Some(Message::System(System::TaskUpdated { patch, .. })) = updated else {
            panic!("a task's change");
        };
        assert_eq!(patch.is_backgrounded, Some(true));
        assert!(patch.status.is_some_and(|status| !status.ended()));

        let ended = parse(json!({
            "type": "system",
            "subtype": "task_notification",
            "task_id": "a1",
            "status": "completed",
            "output_file": "/tmp/x",
            "summary": "Found it",
            "uuid": "u",
            "session_id": "s",
        }));
        assert!(matches!(
            ended,
            Some(Message::System(System::TaskNotification { task_id })) if task_id == TaskId("a1".to_owned())
        ));
    }

    #[test]
    fn transcripts_say_where_the_worktree_is() {
        let line = json!({
            "type": "worktree-state",
            "worktreeSession": {
                "originalCwd": "/r",
                "worktreePath": "/r/.claude/worktrees/w",
                "worktreeName": "w",
                "worktreeBranch": "w",
            },
            "sessionId": "s",
        });
        let Ok(TranscriptLine::WorktreeState {
            worktree: Some(worktree),
        }) = serde_json::from_value(line)
        else {
            panic!("a worktree");
        };
        assert_eq!(worktree.name, "w");
        let line = json!({ "type": "worktree-state", "worktreeSession": null });
        assert!(matches!(
            serde_json::from_value(line),
            Ok(TranscriptLine::WorktreeState { worktree: None })
        ));
    }

    #[test]
    fn usage_reports_parse() {
        let answer = json!({
            "session": { "total_cost_usd": 0.5, "model_usage": {} },
            "rate_limits": {
                "five_hour": { "utilization": 2 },
                "limits": [{
                    "kind": "session",
                    "percent": 2,
                    "severity": "normal",
                    "resets_at": "2026-11-01T07:00:00.913778+00:00",
                    "scope": null,
                    "is_active": false,
                }],
            },
            "behaviors": {
                "day": {
                    "request_count": 3,
                    "session_count": 1,
                    "recommendations": [{ "key": "k", "pct": 83, "title": "Start fresh" }],
                    "agents": [],
                    "skills": [],
                },
            },
        });
        let usage: UsageReport = serde_json::from_value(answer).expect("a usage report");
        assert_eq!(usage.rate_limits.limits.len(), 1);
        assert!(
            usage
                .rate_limits
                .limits
                .first()
                .is_some_and(|limit| limit.resets_at.is_some())
        );
    }

    #[test]
    fn input_is_written_as_the_cli_reads_it() {
        let encoded = |input: &Input| serde_json::to_value(input).expect("encodable");
        let prompt = PromptId::new_random();
        assert_eq!(
            encoded(&Input::prompt_with(prompt, &[], Vec::new(), "Hi")),
            json!({
                "type": "user",
                "message": { "role": "user", "content": "Hi" },
                "parent_tool_use_id": null,
                "session_id": "default",
                "uuid": prompt.to_string(),
            })
        );
        let id = RequestId::try_from("gui_1".to_owned()).expect("request id");
        let asked = |request: ControlRequest| {
            encoded(&Input::ControlRequest {
                request_id: id.clone(),
                request,
            })
        };
        assert_eq!(
            asked(ControlRequest::SetPermissionMode {
                mode: PermissionMode::AcceptEdits,
            }),
            json!({
                "type": "control_request",
                "request_id": "gui_1",
                "request": { "subtype": "set_permission_mode", "mode": "acceptEdits" },
            })
        );
        assert_eq!(
            asked(ControlRequest::GetContextUsage),
            json!({
                "type": "control_request",
                "request_id": "gui_1",
                "request": { "subtype": "get_context_usage" },
            })
        );
        // As the SDK's types for 2.1.316 name them.
        assert_eq!(
            asked(ControlRequest::Initialize {
                per_task_stop_affordance: true,
            })
            .get("request"),
            Some(&json!({ "subtype": "initialize", "perTaskStopAffordance": true }))
        );
        assert_eq!(
            asked(ControlRequest::StopTask {
                task_id: TaskId::try_from("a1b2".to_owned()).expect("task id"),
            })
            .get("request"),
            Some(&json!({ "subtype": "stop_task", "task_id": "a1b2" }))
        );
        assert_eq!(
            asked(ControlRequest::GetTaskOutput {
                task_id: TaskId::try_from("b3p6".to_owned()).expect("task id"),
            })
            .get("request"),
            Some(&json!({ "subtype": "get_task_output", "task_id": "b3p6" }))
        );
        let offered = json!({ "type": "addRules", "rules": [], "behavior": "allow" });
        let allow = PermissionResult::Allow {
            updated_input: ToolInput::AsAsked(json!({ "command": "ls" })),
            updated_permissions: vec![
                PermissionUpdate::SetMode {
                    mode: PermissionMode::Default,
                    destination: Destination::Session,
                },
                PermissionUpdate::Offered(offered.clone()),
            ],
        };
        assert_eq!(
            encoded(&Input::ControlResponse {
                response: Reply::Success {
                    request_id: id.clone(),
                    response: allow,
                },
            }),
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": "gui_1",
                    "response": {
                        "behavior": "allow",
                        "updatedInput": { "command": "ls" },
                        "updatedPermissions": [
                            { "type": "setMode", "mode": "default", "destination": "session" },
                            offered,
                        ],
                    },
                },
            })
        );
        let deny = PermissionResult::Deny {
            message: "No".into(),
            interrupt: false,
        };
        assert_eq!(
            serde_json::to_value(&deny).expect("encodable"),
            json!({ "behavior": "deny", "message": "No" })
        );
    }

    #[test]
    fn every_line_the_window_writes_reads_back() {
        let id = || RequestId::try_from("gui_7".to_owned()).expect("request id");
        let asked = |request| Input::ControlRequest {
            request_id: id(),
            request,
        };
        let answered = |response| Input::ControlResponse {
            response: Reply::Success {
                request_id: id(),
                response,
            },
        };
        let task = || TaskId::try_from("a1b2".to_owned()).expect("task id");
        let written = [
            Input::prompt_with(PromptId::new_random(), &[], Vec::new(), "Hi"),
            Input::prompt_with(
                PromptId::new_random(),
                &["<bash-input>ls</bash-input>".to_owned()],
                vec![ImageBlock::base64(MediaType::Png, "QUJD".to_owned())],
                "Describe this image.",
            ),
            Input::bash_command("ls -a"),
            asked(ControlRequest::Initialize {
                per_task_stop_affordance: true,
            }),
            asked(ControlRequest::Interrupt),
            asked(ControlRequest::StopTask { task_id: task() }),
            asked(ControlRequest::GetTaskOutput { task_id: task() }),
            asked(ControlRequest::SetModel {
                model: "opus".to_owned(),
            }),
            asked(ControlRequest::SetPermissionMode {
                mode: PermissionMode::Plan,
            }),
            asked(ControlRequest::SetProgramMode {
                mode: ModeId::from("accept-edits".to_owned()),
            }),
            asked(ControlRequest::SideQuestion {
                question: "Why?".to_owned(),
                history: vec![SideTurn {
                    question: "What?".to_owned(),
                    response: "This.".to_owned(),
                }],
            }),
            asked(ControlRequest::GetUsage),
            asked(ControlRequest::GetContextUsage),
            answered(PermissionResult::Allow {
                updated_input: ToolInput::AsAsked(json!({ "command": "ls" })),
                updated_permissions: Vec::new(),
            }),
            answered(PermissionResult::Allow {
                updated_input: ToolInput::AsAsked(json!({ "plan": "Look first." })),
                updated_permissions: vec![
                    PermissionUpdate::SetMode {
                        mode: PermissionMode::AcceptEdits,
                        destination: Destination::Session,
                    },
                    PermissionUpdate::Offered(json!({ "type": "addRules", "rules": [] })),
                ],
            }),
            answered(PermissionResult::Deny {
                message: "Not that one.".to_owned(),
                interrupt: false,
            }),
            answered(PermissionResult::Deny {
                message: "Stop.".to_owned(),
                interrupt: true,
            }),
            Input::ControlResponse {
                response: Reply::Error {
                    request_id: id(),
                    error: "not supported by this client".to_owned(),
                },
            },
        ];
        for line in written {
            let json = serde_json::to_value(&line).expect("encodable");
            let read: Input = serde_json::from_value(json.clone()).expect("read back");
            assert_eq!(serde_json::to_value(&read).expect("encodable"), json);
        }
    }

    #[test]
    fn only_uuids_are_session_ids() {
        let id = |text: &str| SessionId::try_from(text.to_owned()).is_ok();
        assert!(id("ee79c043-bfa7-44c0-82b6-509839a05c22"));
        assert!(!id("--dangerously-skip-permissions"));
        assert!(!id("../../../etc/passwd"));
        assert!(!id("ee79c043-bfa7-44c0-82b6-509839a05c2"));
        let record = json!({ "sessionId": "--settings={}" });
        assert!(serde_json::from_value::<HashMap<String, SessionId>>(record).is_err());
    }

    #[test]
    fn unknown_tools_keep_their_names() {
        assert_eq!(ToolName::from("LS".to_owned()), ToolName::Ls);
        let mcp = ToolName::from("mcp__github__create_issue".to_owned());
        assert_eq!(mcp.to_string(), "mcp__github__create_issue");
        assert_eq!(ToolName::Edit.to_string(), "Edit");
    }

    #[test]
    fn a_prompt_with_images_is_written_as_the_vision_docs_show() {
        let prompt = PromptId::new_random();
        let image = ImageBlock::base64(MediaType::Jpeg, "QUJD".into());
        assert_eq!(
            serde_json::to_value(Input::prompt_with(
                prompt,
                &[],
                vec![image],
                "Describe this image."
            ))
            .expect("encodable"),
            json!({
                "type": "user",
                "message": { "role": "user", "content": [
                    { "type": "image", "source": {
                        "type": "base64", "media_type": "image/jpeg", "data": "QUJD" } },
                    { "type": "text", "text": "Describe this image." },
                ] },
                "parent_tool_use_id": null,
                "session_id": "default",
                "uuid": prompt.to_string(),
            })
        );
        let plain = serde_json::to_value(Input::prompt_with(
            PromptId::new_random(),
            &[],
            Vec::new(),
            "Hi",
        ))
        .expect("encodable");
        assert_eq!(plain.pointer("/message/content"), Some(&json!("Hi")));
    }

    #[test]
    fn a_shell_command_and_its_rows_are_written_as_the_cli_reads_them() {
        let command = serde_json::to_value(Input::bash_command("ls -a")).expect("encodable");
        assert_eq!(command.pointer("/type"), Some(&json!("bash_command")));
        assert_eq!(command.pointer("/command"), Some(&json!("ls -a")));
        let uuid = |input: &Value| {
            input
                .pointer("/uuid")
                .and_then(Value::as_str)
                .and_then(|text| uuid::Uuid::parse_str(text).ok())
        };
        let again = serde_json::to_value(Input::bash_command("ls -a")).expect("encodable");
        assert!(uuid(&command).is_some());
        assert_ne!(uuid(&command), uuid(&again), "a repeat is run again");

        let shell = [
            "<bash-input>ls -a</bash-input>".to_owned(),
            "<bash-stdout>.\n..</bash-stdout><bash-stderr></bash-stderr>".to_owned(),
        ];
        let image = ImageBlock::base64(MediaType::Png, "QUJD".into());
        assert_eq!(
            serde_json::to_value(Input::prompt_with(
                PromptId::new_random(),
                &shell,
                vec![image],
                "Why two?"
            ))
            .expect("encodable")
            .pointer("/message/content"),
            Some(&json!([
                { "type": "text", "text": "<bash-input>ls -a</bash-input>" },
                { "type": "text",
                  "text": "<bash-stdout>.\n..</bash-stdout><bash-stderr></bash-stderr>" },
                { "type": "image", "source": {
                    "type": "base64", "media_type": "image/png", "data": "QUJD" } },
                { "type": "text", "text": "Why two?" },
            ]))
        );
    }

    #[test]
    fn tool_input_goes_back_whole() {
        let asked = json!({
            "questions": [{
                "question": "Which?",
                "header": "Pick",
                "options": [{ "label": "A", "description": "First", "preview": "a" }],
                "multiSelect": false,
            }],
            "metadata": { "source": "x" },
            "answers": { "Which?": "Claude's own pick" },
            "annotations": { "Which?": { "notes": "Claude's own note" } },
        });
        let mut questions: Questions = serde_json::from_value(asked.clone()).expect("questions");
        questions.answers.insert("Which?".into(), "A".into());
        questions.annotations.insert(
            "Which?".into(),
            Annotation {
                notes: Some("but faster".into()),
                preview: Some("a".into()),
            },
        );
        // The answers and notes are the user's: what Claude filled in is replaced.
        let mut expected = asked;
        if let Some(fields) = expected.as_object_mut() {
            fields.insert("answers".into(), json!({ "Which?": "A" }));
            fields.insert(
                "annotations".into(),
                json!({ "Which?": { "notes": "but faster", "preview": "a" } }),
            );
        }
        assert_eq!(
            serde_json::to_value(ToolInput::Answered(questions)).expect("encodable"),
            expected
        );

        let mut plan: PlanInput =
            serde_json::from_value(json!({ "plan": "Do it", "allowedPrompts": [] }))
                .expect("a plan");
        plan.plan = "Do it carefully".into();
        assert_eq!(
            serde_json::to_value(ToolInput::Plan(plan)).expect("encodable"),
            json!({ "plan": "Do it carefully", "allowedPrompts": [] })
        );
    }

    #[test]
    fn task_ids_accept_opaque_event_names_while_subagent_tasks_stay_plain() {
        for opaque in ["task:1", "bg.42", "monitor/3", "abd53f17ea727bd1f"] {
            let line = json!({
                "type": "system",
                "subtype": "task_notification",
                "task_id": opaque,
                "status": "completed",
                "uuid": "u",
                "session_id": "s",
            });
            let parsed = serde_json::from_value::<Message>(line).expect("opaque task id parses");
            assert!(matches!(
                parsed,
                Message::System(System::TaskNotification { task_id }) if task_id.0 == opaque
            ));
        }
        for invalid in ["", "   ", "a\0b", "a\nb", "a\tb"] {
            assert!(TaskId::try_from(invalid.to_owned()).is_err(), "{invalid:?}");
            assert!(
                serde_json::from_str::<TaskId>(&serde_json::to_string(invalid).expect("json"))
                    .is_err(),
                "{invalid:?}"
            );
        }
        let plain = TaskId::try_from("abd53f17ea727bd1f".to_owned()).expect("plain task id");
        let subagent = SubagentTask::try_from(&plain).expect("narrows to subagent task");
        assert_eq!(TaskId::from(subagent), plain);

        for non_plain in ["task:1", "bg.42", "x/../y", "..\\notes", ""] {
            assert!(
                SubagentTask::try_from(non_plain.to_owned()).is_err(),
                "{non_plain:?}"
            );
            if let Ok(task) = TaskId::try_from(non_plain.to_owned()) {
                assert!(SubagentTask::try_from(&task).is_err(), "{non_plain:?}");
            }
        }
    }
}
