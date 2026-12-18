//! The one owner of everything the window shows: [`Event`]s reach it on one channel, and it
//! draws what changed once per batch.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_channel::{Receiver, Sender};

use crate::agent::{Agent, Output};
use crate::chat::{Change, Chat, ImageKey};
use crate::decode::{Picture, Pixels};
use crate::editor;
use crate::external::wire::{self, ControlRequest, ToolName, TranscriptLine};
use crate::folder::Folder;
use crate::ids::{PromptId, RequestId, SessionId};
use crate::ipc::{
    self, Act, ActFailure, ActId, CreateProjectError, Generation, Hosted, Local, LocalAct,
    LocalRead, PasteFailure, Pasted, ProjectOverview, Read, Target, ToDaemon, Watched,
};
use crate::link::{self, Link};
use crate::overview;
use crate::present::model::PlaceView;
use crate::present::{Command, Frontend, OverviewView, Presenter, Seat};
use crate::provider;
use crate::repeat::Repeat;
use crate::sessions::{
    self, ClaudeHome, LiveSession, LiveStatus, MessagingName, ProjectInfo, SessionInfo, Worktree,
};
use crate::settings::{self, Settings, Zoom};
use crate::sidebar;
use crate::stt;
use crate::tts;

mod api_key;
mod asks;
mod changes;
mod composer;
mod devices;
pub use devices::{FoundBluetooth, PairedMachine, ResolvedAddress};
mod doctor;
mod folder_trust;
#[cfg_attr(target_arch = "wasm32", path = "app/web_images.rs")]
mod images;
mod limits;
pub(crate) mod markdown_preview;
mod modes;
mod open_in;
mod peek;
mod places;
mod process;
mod program_defaults;
mod protocol;
mod session;
mod side;
mod speech;
mod tasks;
mod usage;
mod worktree;

pub use asks::{AnswerError, Ask, AskKind, answer_as};
pub use changes::{ChangesView, LineComment, Listed, Picked, comments_on, rows as diff_rows};
pub use modes::{ChosenMode, Mode, Modes, PermissionMode};
pub use peek::{
    CommandOutput, Conversation, Followed, HostedPeek, Peek, PeekTarget, PeekView, Step, StepKind,
};
pub use process::SignIn;
pub(crate) use program_defaults::ProgramDefaultState;
pub(crate) use program_defaults::ProgramDefaultsPanel;
pub use side::{Answer, SideChat, SideView};
pub use tasks::{Place, Running, TaskProgress, Tasks};

use composer::Recall;
use folder_trust::{ClaudeTrustAsk, TrustGate};

#[derive(Debug)]
pub enum Event {
    Action(Action),
    Agent {
        generation: Generation,
        output: Output,
    },
    SessionsListed {
        cwd: PathBuf,
        sessions: Vec<SessionInfo>,
    },
    ProjectsListed(Vec<ProjectInfo>),
    /// A saved session read from its start, with where its transcript is and how far it was
    /// read.
    SessionLoaded {
        id: SessionId,
        path: PathBuf,
        result: Result<(Chat, u64), ipc::Unread>,
    },
    /// What a watched session's transcript says after what is shown.
    TranscriptGrew {
        id: SessionId,
        result: Result<(Vec<TranscriptLine>, u64), ipc::Unread>,
    },
    /// What the transcript of the subagent peeked into says after what is shown.
    PeekGrew {
        task: wire::TaskId,
        result: Result<(Vec<TranscriptLine>, u64), ipc::Unread>,
    },
    /// What the daemon read for `App::read`, with a transcript's lines parsed.
    Answered {
        request: ActId,
        answer: ipc::Answer,
        lines: Vec<TranscriptLine>,
    },
    /// Whether `cwd` is a linked git worktree. `replace` is set when the process said it works
    /// there, which overrides what was known.
    LinkedWorktreeRead {
        cwd: PathBuf,
        worktree: Option<Worktree>,
        replace: bool,
    },
    /// The folder to open as the daemon resolved it, or why it isn't one. `typed` is set when it
    /// was typed into the folder list, which then shows the problem.
    FolderRead {
        typed: bool,
        result: Result<PathBuf, String>,
    },
    LiveListed(Vec<LiveSession>),
    /// The daemon's answer to an `Act`.
    Acted {
        request: ActId,
        result: Result<(), ActFailure>,
    },
    /// The folder picked in the desktop's folder picker, if one was.
    Picked {
        request: ActId,
        folder: Option<PathBuf>,
    },
    /// Whether the terminal's trust dialog was accepted for the folder asked about.
    Trusted {
        request: ActId,
        trust: crate::ipc::FolderTrust,
    },
    /// Whether Claude Code trusts the folder, as asked by `Act::CheckClaudeTrust`.
    ClaudeTrustRead {
        request: ActId,
        trusted: Result<bool, ActFailure>,
    },
    /// The clipboard's image, decoded in the confined helper, or why there is none.
    Pasted {
        request: ActId,
        pasted: Pasted,
    },
    /// An image of the conversation, decoded in the confined helper to show, or why it isn't.
    ImageShown {
        key: ImageKey,
        shown: Result<Pixels, images::ShowError>,
    },
    /// Code was coloured on its own thread and is ready to draw (`Command::DrawColouredCode`).
    CodeColoured,
    /// Why the frontend couldn't do something on its desktop (see `present::Seat`).
    SeatFailed(String),
    /// Speech playback for utterance `id` started producing audio.
    SpeechPlaying(crate::ids::SpeechId),
    /// Speech playback for utterance `id` finished or was stopped.
    SpeechEnded(crate::ids::SpeechId),
    /// Live microphone waveform levels (`0.0..=1.0`) while dictation `id` is recording.
    DictationLevels {
        id: crate::ids::DictationId,
        levels: Vec<f32>,
    },
    /// Speech-to-text dictation `id` finished with transcribed text or an error.
    DictationFinished {
        id: crate::ids::DictationId,
        result: Result<String, String>,
    },
    /// A built-in speech model download or removal finished on the desktop seat.
    SpeechModelChanged {
        model: crate::present::SpeechModel,
        installed: bool,
        error: Option<String>,
    },
    /// The daemon is gone, and with it the sessions it ran for this window.
    DaemonLost,
    /// A window asked the daemon to shut down; its sessions end, then the daemon.
    DaemonShuttingDown,
    /// The daemon runs on another machine, which refused what this window asked.
    Refused {
        asked: ipc::Asked,
        why: ipc::Refused,
    },
    /// The sessions the daemon runs, sent again whenever they change.
    Hosted(Vec<Hosted>),
    /// Recent conversation steps of a hosted session being peeked into.
    HostedPeek {
        hosted: ipc::HostedId,
        steps: Vec<ipc::HostedStep>,
    },
    /// The worktree a session's transcript says it works in.
    WorktreeRead {
        id: SessionId,
        worktree: Option<Worktree>,
    },
    /// What a session changed in `scope`, or why it wasn't read.
    ChangesRead {
        session: SessionId,
        scope: crate::changes::Scope,
        result: Result<crate::changes::ChangeSet, String>,
    },
    /// A changed file's diff, or why it wasn't read.
    DiffRead {
        session: SessionId,
        root: PathBuf,
        path: PathBuf,
        result: Result<crate::changes::Diff, String>,
    },
    /// Something watched changed: the running sessions' records, or a followed transcript.
    Changed(Watched),
    /// Sent now and then, to let go of sessions whose process ended without saying so.
    Tick,
    /// Sent during a turn, to check whether Claude Code has gone quiet.
    Listen,
    /// Sent every second while a command is followed, to read what it printed since.
    PollOutput,
    /// A usage limit of the plan started over (see [`limits`]).
    LimitReset,
    /// Whether the keyring keeps an Anthropic API key, or why that couldn't be told.
    ApiKeyStored(Result<bool, ActFailure>),
    /// Known projects and their recent sessions, for the start page and switcher.
    OverviewListed(Vec<ProjectOverview>),
    /// The daemon's answer to `Act::CreateProject`.
    ProjectCreated {
        request: ActId,
        result: Result<PathBuf, CreateProjectError>,
    },
    /// A change to the settings wasn't kept, and why.
    SettingsNotKept(String),
    /// wartend read its settings anew, or couldn't.
    DaemonSettingsRead(Result<Settings, String>),
    /// The window's machine's settings were read anew after `config.toml` changed, or couldn't
    /// be.
    WindowSettingsRead(Result<Settings, String>),
    /// A program's usage, as the usage panel asked for it.
    ProviderUsageRead {
        backend: provider::Backend,
        usage: ipc::ProviderUsage,
    },
    /// A program's own default model and mode and runtime choices, for Settings.
    ProgramDefaultsRead(ipc::ProgramDefaults),
    /// What wartend finds, for Settings' Doctor.
    DoctorRead(ipc::Doctor),
    /// The devices paired with wartend, or why wartend doesn't list them.
    DevicesRead(Result<Vec<ipc::Device>, ipc::DevicesRefused>),
    /// What wartend serves besides this machine's windows.
    ServingRead(ipc::Serving),
    /// A join code made by wartend, or why none was made.
    Invited(Result<ipc::Invited, ipc::DevicesRefused>),
    /// The full join addresses built for an active invitation.
    InviteResolved {
        invited: ipc::Invited,
        addresses: Result<Vec<ResolvedAddress>, String>,
    },
    /// One second elapsed on an active pairing invitation.
    InviteTick,
    /// Paired wartends loaded from this machine's `pairings.json`.
    MachinesLoaded(Result<Vec<PairedMachine>, String>),
    /// A paired wartend was renamed in `pairings.json`.
    MachineRenamed {
        from: String,
        to: String,
    },
    /// A note or error from managing paired wartends.
    MachineNote(String),
    /// OS-paired Bluetooth machines found offering wartend's RFCOMM service.
    BluetoothScanned(Result<Vec<FoundBluetooth>, String>),
    /// Result of pairing with another machine (`Ok(name)` connects in-place).
    MachinePaired(Result<String, String>),
    /// Switching this window in-place to another wartend failed.
    SwitchFailed(String),
    /// A Markdown file read from wartend for the Markdown review workbench.
    MarkdownFileRead {
        display_path: String,
        fallback: Option<String>,
        result: Result<String, String>,
    },
    /// The network line to wartend was lost and is being reached again. What was asked on it
    /// goes unanswered; the sessions it ran for this window run on there.
    LineLost,
    /// The line to wartend is back, with the sessions it runs and those running now.
    Reconnected {
        hosted: Vec<Hosted>,
        live: Vec<LiveSession>,
    },
}

/// A prompt as sent, to send again once the sign-in works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentPrompt {
    text: String,
    images: Vec<Picture>,
}

/// What the window knows of its daemon's life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Daemon {
    Running,
    /// A window asked it to shut down, so its end isn't reported as a loss.
    ShuttingDown,
}

/// Where the window is: the start page, a project's session list, a session, or Machines.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Location {
    Start,
    Project(PathBuf),
    Session(PathBuf),
    Machines,
}

impl Location {
    fn cwd(&self) -> Option<&Path> {
        match self {
            Self::Start | Self::Machines => None,
            Self::Project(path) | Self::Session(path) => Some(path.as_path()),
        }
    }

    fn view(&self) -> PlaceView {
        match self {
            Self::Start => PlaceView::Start,
            Self::Project(_) => PlaceView::Project,
            Self::Session(_) => PlaceView::Session,
            Self::Machines => PlaceView::Machines,
        }
    }
}

/// Which field a folder picker answer updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickingTarget {
    OpenFolder,
    NewProjectParent,
    DefaultProjectsDir,
}

/// A session to open from the start page or quick switcher, with its project's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTarget {
    pub folder: PathBuf,
    pub opens: overview::SessionRef,
}

/// What a request to the daemon was for.
#[derive(Debug)]
enum Acting {
    /// Something the user asked of the daemon; only its failure is told.
    Desktop,
    /// The folder picker, for opening a folder or choosing a projects directory.
    Picking(PickingTarget),
    CreatingProject,
    /// Storing or removing the Anthropic API key in the keyring.
    ApiKey,
    /// Writing a program's default model or mode to its own settings file.
    ProgramDefault(provider::Backend),
    /// Deleting a saved session through its program.
    DeleteSession(SessionId),
    /// Forgetting a device paired with wartend.
    ForgetDevice,
    /// Asking wartend for a join code for a new device.
    Invite,
}

/// A saved session waiting for confirmation before deletion.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingDelete {
    id: SessionId,
    title: String,
    backend: provider::Backend,
}

/// Where deleting a saved session from the project page stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Deleting {
    #[default]
    Not,
    /// Waiting for you to confirm.
    Confirming(PendingDelete),
    /// Why the last deletion failed, shown on the project page.
    Failed(String),
}

/// An API key as the user pasted it, not yet checked: cleared from memory once dropped, and
/// left out of what `Debug` writes, as [`crate::ipc::ApiKey`] is.
pub struct PastedKey(zeroize::Zeroizing<String>);

impl PastedKey {
    pub fn new(text: &str) -> Self {
        Self(zeroize::Zeroizing::new(text.to_owned()))
    }
}

impl std::fmt::Debug for PastedKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PastedKey(…)")
    }
}

/// What the user did in the window.
#[derive(Debug)]
pub enum Action {
    Send(String),
    Interrupt,
    /// Starts a new session of this program, signed in this way if it is Claude Code.
    NewSession(provider::Backend, provider::SignInWith),
    /// Starts a new session of this program from the project page.
    NewSessionInProject(provider::Backend, provider::SignInWith),
    /// Starts a Claude Code session with the API key, with this model (an alias Claude Code
    /// takes) or the model menu's.
    NewApiKeySession(Option<String>),
    /// Continues the session waiting for it, signed in this way; `None` doesn't continue it.
    ContinueWith(Option<provider::SignInWith>),
    /// Keeps an Anthropic API key, as pasted, in the keyring.
    StoreApiKey(PastedKey),
    RemoveApiKey,
    OpenSession(SessionId),
    /// Opens the folder a session works in, its worktree if it has one, in the file manager.
    OpenSessionFolder(SessionId),
    /// Opens the folder a session works in, its worktree if it has one, in your editor.
    OpenSessionInEditor(SessionId),
    /// Opens the folder the session shown works in, its worktree if it has one, in your editor.
    OpenInEditor,
    /// Ends a session Warte's daemon runs, here or in another window.
    EndSession(SessionId),
    /// Takes a session off the open ones on the start page.
    CloseSession(SessionId),
    /// Moves the session shown to a window of its own.
    PopOut,
    /// Unfolds or folds older earlier sessions on the project page.
    ToggleOlderSessions,
    /// Starts a provider self-cleanup session in the current project.
    CleanUpSessions(provider::Backend),
    /// Asks for confirmation before deleting a saved agy or opencode session.
    RequestDeleteSession(SessionId),
    /// Confirms deleting the session waiting for confirmation.
    ConfirmDeleteSession,
    /// Cancels a pending session deletion.
    CancelDeleteSession,
    /// Goes to the start page.
    OpenStart,
    /// Opens a project's session list without starting a session.
    EnterProject(PathBuf),
    /// Opens or attaches to a session in any project.
    JumpTo(SessionTarget),
    /// Goes to the next session waiting for you.
    NextWaiting,
    /// Answers a pending tool approval for a hosted session from the "need you" popover.
    AnswerWaiting {
        hosted: ipc::HostedId,
        request_id: RequestId,
        digest: ipc::ApprovalDigest,
        decision: ipc::ApprovalDecision,
    },
    /// Goes back one level: from a session to its project, from a project to the start page.
    Back,
    /// Picks the New project dialog's parent folder in the desktop's picker.
    BrowseNewProjectParent,
    /// Makes a project folder, trusts it, and opens a session in it.
    CreateProject {
        parent: String,
        name: String,
    },
    ClearNewProjectError,
    /// Opens a folder typed into the folder list.
    OpenProject(String),
    BrowseProject,
    ListProjects,
    ChooseModel(usize),
    ChooseMode(usize),
    /// Picks an effort level, by its place among the levels the model takes.
    ChooseEffort(usize),
    /// Names the session shown: its title here and in the program's own lists.
    RenameSession(String),
    DraftEdited(String),
    /// Puts a command from the list matching the draft into the draft.
    PickCommand(usize),
    /// Shows the prompt before the one shown, or the newest (Up on the first line).
    RecallOlder,
    /// Shows the next prompt, or the draft again (Down on the last line).
    RecallNewer,
    /// Sends a command from the list matching the draft as it is.
    RunCommand(usize),
    Toggle(usize),
    CopyEntry(usize),
    /// Opens a `.md` file or agent Plan (`ExitPlanMode`) tool call in the Markdown review
    /// workbench.
    PreviewEntry(usize),
    /// Opens the currently selected `.md` file in the Changes panel in the Markdown review
    /// workbench.
    PreviewChangedMarkdown,
    /// Closes the Markdown review workbench.
    CloseMarkdownPreview,
    /// Shows the Markdown review workbench over the window, beside the chat, or over the whole
    /// window.
    SetPreviewLayout(crate::present::model::PreviewLayout),
    /// Switches between Rendered, Source, and Diff views.
    SetPreviewMode(crate::present::model::PreviewMode),
    /// Selects a section in the preview, or extends a contiguous range when `extend` is set.
    SelectPreviewSection {
        index: usize,
        extend: bool,
    },
    /// Selects an entire AST heading section from the outline (optionally starting an annotation).
    SelectPreviewHeadingSection {
        section_index: usize,
        start_kind: Option<crate::plan::AnnotationKind>,
    },
    /// Annotates an exact text selection captured from a rendered block in the Markdown preview.
    AnnotatePreviewSelection {
        owner: String,
        selected: String,
        kind: crate::plan::AnnotationKind,
    },
    /// Annotates an exact UTF-8 byte selection in the Markdown Source view.
    AnnotatePreviewSourceSelection {
        anchor: usize,
        cursor: usize,
        kind: crate::plan::AnnotationKind,
    },
    /// Clears the active multi-section selection range.
    ClearPreviewRange,
    /// Starts adding a typed annotation on `section` (or active range when `None`).
    StartPreviewAnnotation {
        section: Option<usize>,
        kind: crate::plan::AnnotationKind,
    },
    /// Changes the intent of the new-annotation draft currently being composed.
    SetPreviewDraftKind(crate::plan::AnnotationKind),
    /// Saves the new annotation currently being composed.
    SaveNewPreviewAnnotation(String),
    /// Cancels whichever annotation editor is open in the Markdown review workbench.
    CancelPreviewAnnotation,
    /// Opens editing on an existing annotation in the review rail.
    EditPreviewAnnotation(usize),
    /// Updates an existing annotation's intent and text.
    UpdatePreviewAnnotation {
        index: usize,
        kind: crate::plan::AnnotationKind,
        text: String,
    },
    /// Removes an existing annotation from the review rail.
    RemovePreviewAnnotation(usize),
    /// Sends (or inserts) a prompt listing every altered verbatim Keep/Lock section.
    FlagPreviewLockViolations,
    /// Inserts formatted Markdown review annotations into the composer draft.
    InsertPreviewComments,
    /// Sends formatted Markdown review annotations directly as the next prompt.
    SendPreviewComments,
    /// Reads an assistant message aloud, or stops if that message is already being read.
    SpeakEntry(usize),
    /// Stops any utterance currently being read aloud.
    StopSpeaking,
    /// Starts or stops microphone dictation into the composer.
    ToggleDictation,
    /// Opens inline editing on a queued ACP user message before the agent picks it up.
    EditQueuedPrompt(PromptId),
    /// Opens inline editing on the newest editable queued ACP message (Up on an empty composer).
    EditLastQueuedPrompt,
    /// Saves the edited text for a queued ACP user message.
    SaveQueuedPrompt(PromptId, String),
    /// Closes the inline queued-prompt editor without changing the message.
    CancelEditQueuedPrompt,
    /// Cancels a queued ACP user message (or dismisses a not-sent message) from the dock.
    CancelQueuedPrompt(PromptId),
    /// Restores a queued or not-sent message (and any attached images) back into the composer.
    RestoreQueuedPrompt(PromptId),
    Copy(String),
    OpenUrl(String),
    Allow(RequestId),
    AllowAlways(RequestId),
    Deny {
        request: RequestId,
        feedback: String,
    },
    ToggleOption {
        question: usize,
        option: usize,
    },
    SetOther {
        question: usize,
        text: String,
    },
    SetNotes {
        question: usize,
        text: String,
    },
    AnswerQuestions(RequestId),
    ApprovePlan {
        request: RequestId,
        mode: PermissionMode,
        overall: String,
    },
    EditComment(usize),
    SetComment {
        section: usize,
        text: String,
    },
    CancelComment,
    ContinueHere,
    GoToWindow,
    AskSide(String),
    ToggleSide,
    DismissSide,
    CopySide(usize),
    ShowChanges,
    CloseChanges,
    ChangesScope(crate::changes::Scope),
    ChangesLayout(crate::changes::Layout),
    SelectChangedFile(usize),
    ToggleReviewed,
    EditLineComment(usize),
    SetLineComment(usize, String),
    CancelLineComment,
    SendLineComments,
    /// Follows a subagent's conversation in the side panel.
    OpenPeek(wire::TaskId),
    /// Follows a child session started by this session in the read-only peek panel.
    OpenHostedPeek(ipc::HostedId),
    /// Jumps from the peek panel into the child session in full.
    OpenPeekedSession,
    /// Ends a hosted child session by its daemon id.
    EndHosted(ipc::HostedId),
    ClosePeek,
    StopTask(wire::TaskId),
    StopAllTasks,
    SideToConversation,
    BranchSide,
    /// Opens the session's worktree in this window.
    OpenWorktree,
    Zoom(Zoom),
    /// Sets the window's colour theme; in a window on a paired machine, that machine's.
    ChooseLook(settings::Look),
    /// Gives a window on a paired machine the colours of every other window again.
    UseUsualLook,
    /// Takes away what wartend refused, shown a moment.
    DismissNotice,
    /// Sets whether dark/light follows the desktop or stays dark or light.
    ChooseAppearance(settings::Appearance),
    /// Colours the code again, after the look or the desktop's dark or light changed.
    RecolourCode,
    /// Sets the key that sends the draft.
    SendWith(settings::SendKey),
    /// Sets how messages from other sessions come in.
    PeerMessages(settings::PeerMessages),
    /// Turns desktop notifications when another session waits for you on or off.
    Notifications(bool),
    /// Sets the editor folders open in, by its place among those offered.
    ChooseEditor(usize),
    /// Turns opt-in speech output (TTS) on or off.
    TtsEnabled(bool),
    /// Turns automatic speech for finished assistant answers on or off.
    TtsAutoRead(bool),
    TtsReplyInLanguage(bool),
    /// Sets the language hint for speech output, by its place among those offered for the engine.
    ChooseTtsLanguage(usize),
    /// Sets the optional voice or speaker name for speech output.
    SetTtsVoice(String),
    /// Sets the speech engine messages are read with, by its place among those offered.
    ChooseTtsEngine(usize),
    /// Sets the custom speech command that reads spoken text from standard input.
    SetTtsCommand(String),
    /// Turns opt-in speech input (STT) on or off.
    SttEnabled(bool),
    /// Sets the language hint for speech input.
    ChooseSttLanguage(tts::SpeechLanguage),
    /// Sets the domain preset priming Whisper's decoder prompt.
    ChooseSttDomain(stt::SttDomain),
    /// Sets the optional per-project topic/lingo hint for the active project.
    SetSttProjectTopic(String),
    /// Sets the speech-to-text engine dictation uses, by its place among those offered.
    ChooseSttEngine(usize),
    /// Sets the custom speech-to-text command (`WARTE_STT_AUDIO`, `WARTE_STT_LANG`).
    SetSttCommand(String),
    /// Explicitly downloads built-in speech model weights.
    DownloadSpeechModel(crate::present::SpeechModel),
    /// Removes locally downloaded built-in speech model weights.
    RemoveSpeechModel(crate::present::SpeechModel),
    /// Asks wartend what it finds, for Settings' Doctor.
    LoadDoctor,
    /// Opens `config.toml` in the editor chosen.
    OpenConfig,
    /// Asks wartend which devices are paired with it, for Machines.
    LoadDevices,
    /// Forgets the device at this place among those shown.
    ForgetDevice(usize),
    /// Opens the Machines page.
    OpenMachines,
    /// Switches this window in-place to the paired wartend named here.
    ConnectMachine(String),
    /// Switches this window in-place to this machine's local wartend.
    ConnectLocalMachine,
    /// Renames a paired wartend in `pairings.json`.
    RenameMachine {
        from: String,
        to: String,
    },
    /// Forgets a paired wartend in `pairings.json`.
    ForgetMachine(String),
    /// Scans OS-paired Bluetooth machines offering wartend's RFCOMM service.
    ScanBluetooth,
    /// Opens Windows' Bluetooth settings.
    OpenBluetoothSettings,
    /// Pairs with another machine and connects to it.
    PairMachine {
        target: String,
        code: String,
        name: String,
    },
    /// Asks this machine's wartend for a pairing code and QR code.
    RequestInvite,
    /// Dismisses the active pairing invitation card.
    ClearInvite,
    /// Copies a join address to the clipboard.
    CopyAddress(String),
    /// Refreshes the Machines page.
    RefreshMachines,
    /// Reads each program's own default model and mode and asks each program for its options.
    LoadProgramDefaults,
    /// Writes a program's default model to its own settings file (`0` clears to program default).
    SetProgramDefaultModel {
        backend: provider::Backend,
        index: usize,
    },
    /// Writes a program's default mode to its own settings file (`0` clears to program default).
    SetProgramDefaultMode {
        backend: provider::Backend,
        index: usize,
    },
    /// Sets the language of text in Han characters alone.
    HanLanguage(crate::cjk::CjkLanguage),
    /// Sets the composer's height in logical pixels; `None` fits it to its text.
    ComposerHeight(Option<u16>),
    /// Sets the folder new projects are made in.
    SetNewProjectsIn(String),
    BrowseNewProjectsIn,
    /// Attaches the clipboard's image, if it holds one, to the next message (Ctrl+V).
    PasteImage,
    /// Takes the image at this place off the next message.
    RemoveImage(usize),
    /// Turns the draft into a shell command, or back into a message (the `>_` button).
    ToggleShell,
    FilterSessions(String),
    /// Opens or folds the run of tool calls whose first call is at this place.
    ToggleRun(usize),
    ShowUsage,
    RefreshUsage,
    SelectUsageTab(usize),
    HideUsage,
    TogglePinProject(PathBuf),
    ToggleHideProject(PathBuf),
    RemoveProject(PathBuf),
    SetProjectSort(settings::ProjectSort),
    ToggleShowHiddenProjects,
    ToggleShowAllProjects,
    FilterStartProjects(String),
    /// Starts Claude Code again after you signed in elsewhere, and sends again what failed.
    TrySignInAgain,
    /// Hides the sign-in help.
    DismissSignIn,
    /// Trusts the folder shown, here and for Claude Code, and starts Claude Code in it.
    TrustFolder,
    /// Trusts the folder shown, already trusted here, for Claude Code too.
    TrustForClaudeCode,
    NotForClaudeCode,
    /// Starts Claude Code in the folder shown this once, without its configuration.
    StartWithoutFolderSettings,
    /// Ends every session the daemon runs, in every window, and then the daemon.
    ShutDown,
    Quit,
}

/// A model picked for one program: the other program doesn't know its name.
#[derive(Debug)]
pub struct ModelChoice {
    backend: provider::Backend,
    model: String,
}

/// What the header, the status bar and the menus show about the process and its session.
#[derive(Debug, Default)]
pub struct Status {
    pub session_id: Option<SessionId>,
    pub title: Option<String>,
    /// The program the session runs: the one picked for a new session, or the transcript's for
    /// one continued.
    pub backend: provider::Backend,
    /// What a Claude Code session signs in with, as picked when it was started or continued.
    pub sign_in_with: provider::SignInWith,
    /// The model in use, as the CLI resolved it.
    pub model: String,
    pub models: Vec<wire::ModelInfo>,
    /// The model picked in the menu or on the command line, kept for later processes of the
    /// same program.
    pub model_choice: Option<ModelChoice>,
    pub modes: Modes,
    /// The mode picked for this session, applied again if its process restarts.
    pub mode_choice: Option<ChosenMode>,
    /// The effort in force, as the process last said; `None` before it has, or while the
    /// model takes none.
    pub effort: Option<wire::EffortLevel>,
    /// Effort levels reported dynamically for the active model (ACP `configOptions`
    /// `thought_level`); `None` when the program reports static per-model lists instead.
    pub dynamic_effort_levels: Option<Vec<wire::EffortLevel>>,
    /// The effort picked for this session, applied again if its process restarts.
    pub effort_choice: Option<wire::EffortLevel>,
    /// The effort menu opens once the process says which levels there are: `/effort` asked for
    /// it before.
    pub effort_menu_asked: bool,
    /// An `/effort` the process handles itself was sent: the effort is asked again as its turn
    /// ends.
    pub effort_stale: bool,
    pub commands: Vec<wire::CommandInfo>,
    pub account: wire::Account,
    pub sign_in: SignIn,
    /// Claude Code's version, as it told at `initialize`.
    pub version: String,
    /// Prompts sent and not answered yet.
    pub turns: crate::turns::Turns,
    /// Set when you stopped the turn, with Stop or by denying a call without saying why. The
    /// turn then ends as failed, but isn't shown as a failure.
    pub stop_asked: bool,
    pub doing: Doing,
    /// What runs besides the turn's own steps: subagents, commands, workflows.
    pub tasks: Tasks,
    /// Set when you stopped a turn and its tasks ran on; their list says so until the next
    /// prompt.
    pub tasks_left_running: bool,
    pub context_tokens: u64,
    pub context_window: u64,
    pub cost_usd: f64,
    /// What the session used, as its process last answered `/usage`.
    pub session_usage: Option<wire::SessionUsage>,
    /// What fills the context, as the process last answered `/context`.
    pub context_usage: Option<wire::ContextReport>,
    pub limit_wait: LimitWait,
    pub worktree: Option<Worktree>,
    /// What the last turn changed in the folder, from the daemon's snapshots.
    pub turn_changed: Option<crate::changes::Summary>,
}

impl Status {
    /// Returns whether a turn is under way, prompted here or started by the session itself
    /// (for a message from another session, which only its output shows).
    pub(crate) fn in_turn(&self) -> bool {
        self.turns.under_way() || self.doing != Doing::Nothing
    }

    /// Returns what the session's program supports with its sign-in.
    pub(crate) fn capabilities(&self) -> crate::provider::Capabilities {
        self.backend.capabilities(self.sign_in_with)
    }

    /// Returns the model picked for the session's program; `None` if it was picked for another.
    pub(crate) fn chosen_model(&self) -> Option<&str> {
        self.model_choice
            .as_ref()
            .filter(|choice| choice.backend == self.backend)
            .map(|choice| choice.model.as_str())
    }

    /// Returns where the model in use is among those the program offers: the one picked, or
    /// the one the program resolved, the default first.
    pub(crate) fn model_position(&self) -> Option<usize> {
        self.chosen_model()
            .and_then(|choice| self.models.iter().position(|model| model.value == choice))
            .or_else(|| {
                self.models.iter().position(|model| {
                    model.value == "default" && model.resolved_model == self.model
                })
            })
            .or_else(|| {
                self.models.iter().position(|model| {
                    model.resolved_model == self.model || model.value == self.model
                })
            })
    }

    /// Returns the effort levels the model in use takes, lowest first; none for a program or a
    /// model without them.
    pub(crate) fn effort_levels(&self) -> &[wire::EffortLevel] {
        if !self.capabilities().effort {
            return &[];
        }
        if let Some(levels) = &self.dynamic_effort_levels {
            return levels.as_slice();
        }
        self.model_position()
            .and_then(|position| self.models.get(position))
            .map_or(&[], |model| model.effort_levels.as_slice())
    }
}

/// What Claude is doing, for the status bar. That it waits for the user is told by what it
/// asks.
#[derive(Debug, Clone, Default, PartialEq, Eq, derive_more::Display)]
pub enum Doing {
    #[default]
    #[display("")]
    Nothing,
    #[display("Starting")]
    Starting,
    #[display("Thinking")]
    Thinking,
    #[display("Thinking  ~{}", crate::present::short_count(*_0))]
    ThinkingTokens(u64),
    #[display("Writing")]
    Writing,
    #[display("Preparing {_0}")]
    Preparing(ToolName),
    #[display("Running {_0}")]
    Running(ToolName),
    /// An ACP agent's call runs, named as the agent names it.
    #[display("{_0}")]
    Calling(String),
    /// Going on after the user answered.
    #[display("Working")]
    Working,
    #[display("Compacting the conversation")]
    Compacting,
    /// A request to the API failed, and is tried again.
    #[display("{_0}")]
    Retrying(Retry),
    /// Waiting on the API, and nothing heard from Claude Code for this long.
    #[display("No answer for {}", crate::present::short_duration(*_0))]
    Silent(Duration),
}

/// Claude Code tries a request to the API again: which time, of how many, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retry {
    pub attempt: u32,
    pub most: u32,
    pub status: Option<u16>,
    pub cause: wire::RetryCause,
}

impl std::fmt::Display for Retry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Retrying {}/{} · ", self.attempt, self.most)?;
        match (self.cause, self.status) {
            (wire::RetryCause::Overloaded, _) => formatter.write_str("the API is overloaded"),
            (wire::RetryCause::RateLimit, _) => formatter.write_str("rate limited"),
            (wire::RetryCause::AuthenticationFailed, _) => formatter.write_str("sign-in refused"),
            (wire::RetryCause::CloudCredentialError, _) => {
                formatter.write_str("the cloud's credentials failed")
            }
            (wire::RetryCause::ServerError | wire::RetryCause::Unknown, Some(status)) => {
                write!(formatter, "the API answered {status}")
            }
            (wire::RetryCause::ServerError | wire::RetryCause::Unknown, None) => {
                formatter.write_str("no connection to the API")
            }
        }
    }
}

/// A turn the plan's usage limit stopped, continued once the limit resets. Claude Code's
/// terminal does this; behind a pipe it doesn't.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum LimitWait {
    #[default]
    Idle,
    /// Asked Claude Code when the limit resets.
    Asking,
    /// The turn goes on at this time.
    Until(jiff::Timestamp),
}

/// Whether the desktop's keyring keeps an Anthropic API key for Claude Code sessions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ApiKeyKept {
    /// The daemon wasn't asked yet, or hasn't answered.
    #[default]
    Unknown,
    Kept,
    Absent,
}

/// Why Claude Code refused the turn under way, said before its result ends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// Nobody is signed in, or the API refused the sign-in.
    SignIn,
    /// The plan's usage limit is reached.
    UsageLimit,
}

/// How much of the plan's usage limits is used, as far as the CLI said.
#[derive(Debug, Default, Clone, Copy)]
pub struct Limits {
    pub five_hour: Option<LimitUse>,
    pub seven_day: Option<LimitUse>,
}

#[derive(Debug, Clone, Copy)]
pub struct LimitUse {
    /// The share used, from 0 to 1.
    pub used: f32,
    pub resets_at: Option<jiff::Timestamp>,
}

impl From<&wire::PlanLimit> for LimitUse {
    fn from(limit: &wire::PlanLimit) -> Self {
        Self {
            used: (limit.percent / 100.0).clamp(0.0, 1.0),
            resets_at: limit.resets_at,
        }
    }
}

/// What the window knows of one program's plan, and its tab in the usage panel. The plan is
/// the account's, the same for each session of the program.
#[derive(Debug, Default)]
pub struct ProviderUsageState {
    /// The plan's `/usage`, without the session's part, which is the session's own
    /// ([`Status::session_usage`]).
    pub report: Option<wire::UsageReport>,
    /// How much of the plan's limits is used, as the program last said.
    pub limits: Limits,
    /// The plan's name as the program last told it ("max", "pro").
    pub plan: String,
    /// Answers still owed.
    pub waiting: usize,
    pub error: Option<String>,
    pub available: bool,
}

/// The usage panel, and what the window knows of each program's plan.
#[derive(Debug, Default)]
pub struct UsagePanel {
    pub open: bool,
    pub active_backend: provider::Backend,
    /// The programs given a tab, in tab order: those installed, and the session's own while
    /// it runs.
    pub tabs: Vec<provider::Backend>,
    pub claude: ProviderUsageState,
    pub agy: ProviderUsageState,
    pub opencode: ProviderUsageState,
    pub cursor: ProviderUsageState,
}

impl UsagePanel {
    pub fn for_backend(&self, backend: provider::Backend) -> &ProviderUsageState {
        match backend {
            provider::Backend::Claude => &self.claude,
            provider::Backend::Agy => &self.agy,
            provider::Backend::Opencode => &self.opencode,
            provider::Backend::Cursor => &self.cursor,
        }
    }

    pub fn for_backend_mut(&mut self, backend: provider::Backend) -> &mut ProviderUsageState {
        match backend {
            provider::Backend::Claude => &mut self.claude,
            provider::Backend::Agy => &mut self.agy,
            provider::Backend::Opencode => &mut self.opencode,
            provider::Backend::Cursor => &mut self.cursor,
        }
    }

    /// Returns the limits of the plan paying for a session of `backend` signed in with
    /// `sign_in`; `None` for an API key or a program that reports none.
    pub(crate) fn plan_limits(
        &self,
        backend: provider::Backend,
        sign_in: provider::SignInWith,
    ) -> Option<Limits> {
        backend
            .capabilities(sign_in)
            .plan_limits
            .then(|| self.for_backend(backend).limits)
    }

    /// Returns where the limits `backend` reports are kept; `None` for a program that reports
    /// none.
    pub(crate) fn limits_mut(&mut self, backend: provider::Backend) -> Option<&mut Limits> {
        backend
            .capabilities(provider::SignInWith::Account)
            .plan_limits
            .then(|| &mut self.for_backend_mut(backend).limits)
    }

    pub fn clear_waiting(&mut self) {
        self.claude.waiting = 0;
        self.agy.waiting = 0;
        self.opencode.waiting = 0;
        self.cursor.waiting = 0;
    }
}

/// What our control requests were for, to act on their answers.
#[derive(Debug)]
pub enum Request {
    Initialize,
    Model(String),
    Mode(ChosenMode),
    Effort(wire::EffortLevel),
    /// The settings in force, for the effort.
    Settings,
    /// The session's new name.
    Rename(String),
    Interrupt,
    StopTask(wire::TaskId),
    /// What the command followed in the side panel printed.
    TaskOutput(wire::TaskId),
    /// A side question, by its place in the side chat.
    Side(usize),
    Usage(provider::Backend),
    ContextUsage(provider::Backend),
}

/// A session running elsewhere, shown as it goes but not driven from here.
#[derive(Debug)]
pub struct Watch {
    pub session: LiveSession,
    /// Where its transcript is; found by the first read, which looks for it.
    place: ipc::Place,
    /// How far the transcript has been read.
    offset: u64,
    reading: Refresh,
    /// The watch on its transcript, once it is found.
    watched: Option<Watched>,
}

/// Rereads what other processes write: one read at a time, and one more after it if the file
/// changed meanwhile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Refresh {
    #[default]
    Idle,
    Reading,
    /// Reading, and changed since the read began.
    ReadingStale,
}

impl Refresh {
    /// Asks for another read; returns whether one starts now.
    fn wanted(&mut self) -> bool {
        let start = *self == Self::Idle;
        *self = if start {
            Self::Reading
        } else {
            Self::ReadingStale
        };
        start
    }

    /// Ends a read; returns whether the file changed meanwhile and must be read again.
    fn done(&mut self) -> bool {
        let stale = *self == Self::ReadingStale;
        *self = Self::Idle;
        stale
    }
}

/// What to draw besides the transcript and the status bar, which are drawn every time.
#[derive(Debug, Default, Clone, Copy)]
struct Redraw {
    /// A run of tool calls was opened or folded.
    runs: bool,
    menus: bool,
    prompt: bool,
    /// Both lists: this folder's sessions mark those running elsewhere.
    sessions: bool,
    /// The start page's cards and waiting list.
    overview: bool,
    side: bool,
    usage: bool,
    tasks: bool,
    peek: bool,
    /// The Changes view, or what the last turn changed.
    changes: bool,
}

impl Redraw {
    /// Returns everything to draw, after switching sessions.
    fn everything() -> Self {
        Self {
            runs: true,
            menus: true,
            prompt: true,
            sessions: true,
            overview: true,
            side: true,
            usage: true,
            tasks: true,
            peek: true,
            changes: true,
        }
    }
}

/// How this window's own session is doing, as the sidebar last listed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OwnMark {
    state: LiveStatus,
    /// Its subagents running now.
    agents: usize,
}

/// Lines of stderr kept, to say why the process ended.
const LOG_LINES: usize = 20;
/// What the window asks a process first. We stop tasks one by one, so stopping a turn leaves
/// background agents, commands and monitors running, and lists them for you to stop or leave.
const INITIALIZE: ControlRequest = ControlRequest::Initialize {
    per_task_stop_affordance: true,
};
/// How often the running sessions are looked at without being told of a change: a process that
/// crashed leaves its record behind.
const TICK: Duration = Duration::from_secs(60);
/// The least time between two notifications about the same session.
const NOTIFY_AGAIN: Duration = Duration::from_secs(60);
/// How often a turn waiting on the API is looked at (`Event::Listen`).
const LISTEN: Duration = Duration::from_secs(10);
/// How long Claude Code may say nothing before the window says so.
const QUIET: Duration = Duration::from_secs(30);

/// What a read is for, and so what becomes of the daemon's answer to it (`App::read`).
#[derive(Debug)]
enum Reading {
    /// The folders Claude Code worked in, listed.
    Projects,
    /// Known projects and their recent sessions, for the start page and switcher.
    Overview,
    /// A folder typed or picked, to resolve.
    Folder { typed: bool },
    /// Whether the working folder is a linked git worktree.
    LinkedWorktree { cwd: PathBuf, replace: bool },
    /// A saved session's transcript, to open it.
    Session { id: SessionId },
    /// The sessions running now.
    Live,
    /// What the followed session's transcript says after what is shown.
    Followed { id: SessionId },
    /// What a subagent's transcript says after what the peek shows.
    Peeked { task: wire::TaskId },
    /// A folder's sessions.
    Sessions { cwd: PathBuf },
    /// The worktree a session entered.
    Worktree { id: SessionId },
    /// What a session changed, for the Changes view.
    Changes {
        session: SessionId,
        scope: crate::changes::Scope,
    },
    /// A changed file's diff, for the Changes view.
    Diff {
        session: SessionId,
        root: PathBuf,
        path: PathBuf,
    },
    /// A program's usage, for the usage panel.
    ProviderUsage { backend: provider::Backend },
    /// A program's own default model and mode, for Settings.
    ProgramDefaults,
    /// What wartend finds, for Settings' Doctor.
    Doctor,
    /// The devices paired with wartend, for Machines.
    Devices,
    /// What wartend serves besides this machine's windows.
    Serving,
    /// A Markdown file read for the Markdown review workbench.
    MarkdownFile {
        display_path: String,
        fallback: Option<String>,
    },
}

impl Reading {
    /// Returns the event `answer` makes; an answer of another kind is dropped.
    fn answered(self, answer: ipc::Answer, lines: Vec<TranscriptLine>) -> Option<Event> {
        match self {
            Self::Projects => {
                let ipc::Answer::Projects(projects) = answer else {
                    return None;
                };
                Some(Event::ProjectsListed(projects))
            }
            Self::Overview => {
                let ipc::Answer::Overview(projects) = answer else {
                    return None;
                };
                Some(Event::OverviewListed(projects))
            }
            Self::Folder { typed } => {
                let ipc::Answer::Folder(result) = answer else {
                    return None;
                };
                Some(Event::FolderRead { typed, result })
            }
            Self::LinkedWorktree { cwd, replace } => {
                let ipc::Answer::Worktree(worktree) = answer else {
                    return None;
                };
                Some(Event::LinkedWorktreeRead {
                    cwd,
                    worktree,
                    replace,
                })
            }
            Self::Session { id } => {
                let ipc::Answer::Transcript { path, read } = answer else {
                    return None;
                };
                let result = read.map(|offset| (Chat::from_transcript(&lines), offset));
                Some(Event::SessionLoaded { id, path, result })
            }
            Self::Live => {
                let ipc::Answer::Live(live) = answer else {
                    return None;
                };
                Some(Event::LiveListed(live))
            }
            Self::Followed { id } => {
                let ipc::Answer::Transcript { read, .. } = answer else {
                    return None;
                };
                let result = read.map(|offset| (lines, offset));
                Some(Event::TranscriptGrew { id, result })
            }
            Self::Peeked { task } => {
                let ipc::Answer::Transcript { read, .. } = answer else {
                    return None;
                };
                let result = read.map(|offset| (lines, offset));
                Some(Event::PeekGrew { task, result })
            }
            Self::Sessions { cwd } => {
                let ipc::Answer::Sessions(sessions) = answer else {
                    return None;
                };
                Some(Event::SessionsListed { cwd, sessions })
            }
            Self::Worktree { id } => {
                let ipc::Answer::Worktree(worktree) = answer else {
                    return None;
                };
                Some(Event::WorktreeRead { id, worktree })
            }
            Self::Changes { session, scope } => {
                let ipc::Answer::Changes(result) = answer else {
                    return None;
                };
                Some(Event::ChangesRead {
                    session,
                    scope,
                    result: result.map_err(|unkept| unkept.to_string()),
                })
            }
            Self::Diff {
                session,
                root,
                path,
            } => {
                let ipc::Answer::Diff(result) = answer else {
                    return None;
                };
                Some(Event::DiffRead {
                    session,
                    root,
                    path,
                    result: result.map_err(|unkept| unkept.to_string()),
                })
            }
            Self::ProviderUsage { backend } => {
                let ipc::Answer::ProviderUsage(usage) = answer else {
                    return None;
                };
                Some(Event::ProviderUsageRead { backend, usage })
            }
            Self::ProgramDefaults => {
                let ipc::Answer::ProgramDefaults(defaults) = answer else {
                    return None;
                };
                Some(Event::ProgramDefaultsRead(defaults))
            }
            Self::Doctor => {
                let ipc::Answer::Doctor(doctor) = answer else {
                    return None;
                };
                Some(Event::DoctorRead(doctor))
            }
            Self::Devices => {
                let ipc::Answer::Devices(devices) = answer else {
                    return None;
                };
                Some(Event::DevicesRead(devices))
            }
            Self::Serving => {
                let ipc::Answer::Serving(serving) = answer else {
                    return None;
                };
                Some(Event::ServingRead(serving))
            }
            Self::MarkdownFile {
                display_path,
                fallback,
            } => {
                let ipc::Answer::MarkdownFile(result) = answer else {
                    return None;
                };
                Some(Event::MarkdownFileRead {
                    display_path,
                    fallback,
                    result,
                })
            }
        }
    }
}

/// What a window holds for one session it shows: the conversation, the process or watch behind
/// it, and the views opened on it.
// TODO: The window holds one column; docs/design/tiling.md has it hold a row of them.
struct Column {
    chat: Chat,
    status: Status,
    asks: VecDeque<Ask>,
    requests: HashMap<RequestId, Request>,
    process: Option<Agent>,
    /// The last lines the process wrote to its stderr, to show if it ends.
    log: VecDeque<String>,
    /// The request the window last asked your attention for (`Command::RequestAttention`).
    attention_for: Option<RequestId>,
    /// The slash commands the draft could become, by their place in `status.commands`.
    command_matches: Vec<usize>,
    recall: Recall,
    /// Images pasted into the composer, to go with the next message.
    attached: Vec<Picture>,
    /// The rows Claude Code replayed for the `!` commands run since the last prompt. It runs
    /// them beside the conversation, so we send them ahead of the next prompt, as the terminal
    /// does.
    shell_rows: Vec<String>,
    watch: Option<Watch>,
    /// The subagent whose conversation the side panel follows.
    peek: Option<Peek>,
    /// The Changes view, while open.
    changes: Option<ChangesView>,
    /// The enlarged Markdown preview overlay, while open.
    markdown_preview: Option<markdown_preview::Preview>,
    /// The last Markdown document reviewed in this session, for revision diffs and verbatim lock
    /// verification.
    last_reviewed_markdown: Option<markdown_preview::ReviewedSnapshot>,
    /// Comments on lines of the session's changes, not sent yet.
    line_comments: Vec<LineComment>,
    side: SideChat,
    /// How our session was last listed in the sidebar; `None` while no process runs it here.
    own_listed: Option<OwnMark>,
    /// The runs of tool calls opened, by their first call; the others are folded.
    open_runs: HashSet<usize>,
    /// A start held back until the folder is trusted.
    trust_gate: TrustGate,
    claude_trust_ask: ClaudeTrustAsk,
    /// The command line's prompt for a continued session. We send it once the transcript is
    /// shown, because showing it replaces the conversation, the prompt's bubble with it.
    held_prompt: Option<String>,
    /// Set when you signed in elsewhere while a restart would interrupt something (a question
    /// waiting for its answers, say); the process restarts once nothing is under way.
    restart_waits: bool,
    /// The last prompt sent, for `SignIn::Refused` to keep if its turn fails for that.
    last_prompt: Option<SentPrompt>,
    /// Why Claude Code refused the turn under way, said before its result ends it.
    turn_refusal: Option<Refusal>,
    /// Runs while a turn is under way (see [`Event::Listen`]).
    listen: Repeat,
    /// Runs while a command's output is followed (see [`Event::PollOutput`]).
    polling: Repeat,
    /// When the process last said something.
    heard: web_time::Instant,
}

impl Column {
    fn new(backend: provider::Backend, model_choice: Option<ModelChoice>) -> Self {
        Self {
            chat: Chat::default(),
            status: Status {
                backend,
                model_choice,
                // The menu offers the program's own modes at once, not only once its process
                // says.
                modes: Modes::of(backend),
                ..Status::default()
            },
            asks: VecDeque::new(),
            requests: HashMap::new(),
            process: None,
            log: VecDeque::new(),
            attention_for: None,
            command_matches: Vec::new(),
            recall: Recall::Writing,
            attached: Vec::new(),
            shell_rows: Vec::new(),
            watch: None,
            peek: None,
            changes: None,
            markdown_preview: None,
            last_reviewed_markdown: None,
            line_comments: Vec::new(),
            side: SideChat::default(),
            own_listed: None,
            open_runs: HashSet::new(),
            trust_gate: TrustGate::Open,
            claude_trust_ask: ClaudeTrustAsk::Not,
            held_prompt: None,
            restart_waits: false,
            last_prompt: None,
            turn_refusal: None,
            listen: Repeat::default(),
            polling: Repeat::default(),
            heard: web_time::Instant::now(),
        }
    }
}

pub struct App<F: Frontend> {
    view: Presenter<F>,
    events: Sender<Event>,
    /// The session the window shows.
    column: Column,
    /// The images of the conversations shown, decoded for showing.
    images: images::Images,
    /// The key the window gave its last process. Keys are the window's, not a column's: the
    /// daemon tells a window's processes apart by them.
    last_key: Generation,
    location: Location,
    sessions: Vec<SessionInfo>,
    overview: Vec<ProjectOverview>,
    built_overview: overview::Built,
    live: Vec<LiveSession>,
    /// The sessions the daemon runs, which outlive their windows.
    hosted: Vec<Hosted>,
    listing_live: Refresh,
    listing_overview: Refresh,
    /// When each session running elsewhere was last notified about.
    notified: HashMap<SessionId, web_time::Instant>,
    /// What each read's answer is for, by request.
    answers: HashMap<ActId, Reading>,
    /// The newest `Read::Sessions` request sent, so a slower earlier one doesn't overwrite it.
    sessions_request: Option<ActId>,
    /// Why the settings couldn't be read, to say once the window is up.
    settings_problem: Option<String>,
    /// The watch on the running sessions' records.
    records: Option<Watched>,
    /// The session the frontend was last told it shows (`Command::SessionShown`).
    told_shown: Option<SessionId>,
    settings: Settings,
    /// The desktop's text size, in logical pixels, which the zoom scales.
    desktop_text_size: f32,
    reached: Reached,
    /// The program named on the command line, restored on the project and start pages.
    default_backend: provider::Backend,
    /// The programs on PATH when the window connected.
    available_backends: Vec<provider::Backend>,
    /// The editors on the window's PATH as it opened.
    found_editors: Vec<editor::Found>,
    /// The speech engines on the window's PATH as it opened.
    found_tts: Vec<tts::Found>,
    /// The speech-to-text engines on the window's PATH as it opened.
    found_stt: Vec<stt::Found>,
    /// The microphone audio recorder found on the window's PATH as it opened.
    found_recorder: Option<stt::FoundRecorder>,
    /// The message currently being read aloud on the desktop seat, if any.
    speaking: Option<speech::Speaking>,
    /// Monotonic id for each speech request sent to the seat.
    next_speech_id: crate::ids::SpeechId,
    /// Active microphone dictation session, if any.
    dictation: Option<speech::Dictation>,
    /// Monotonic id for each dictation session sent to the seat.
    next_dictation_id: crate::ids::DictationId,
    /// `config.toml` as the doctor last told it, where this window can open it.
    config_file: Option<PathBuf>,
    /// What the start-page project filter holds.
    start_filter: String,
    /// What the list of sessions is narrowed to.
    session_filter: String,
    /// Whether sessions older than [`sidebar::RECENT_EARLIER`] are unfolded.
    show_older_sessions: bool,
    deleting: Deleting,
    usage: UsagePanel,
    program_defaults: ProgramDefaultsPanel,
    /// Folders the daemon found trusted in the terminal; starting there again asks nothing.
    accepted_in_terminal: HashSet<PathBuf>,
    daemon: Daemon,
    /// Whether the keyring keeps an Anthropic API key, as the daemon last said.
    api_key: ApiKeyKept,
    /// What the keyring last said when the key was stored, removed or looked for, for the
    /// settings.
    api_key_note: String,
    /// Machines page state: paired wartends, devices, and active pairing invitations.
    machines: devices::MachinesState,
    /// A Claude Code session to continue once the user picks what it signs in with.
    choosing_sign_in: Option<SessionId>,
    /// The command line's session to continue, held until the keyring was asked for a key.
    resume_after_key_check: Option<SessionId>,
    /// Sessions let go of to pop out into windows of their own, each until no window shows it.
    popping_out: Vec<PoppingOut>,
    link: Link,
    /// What each request to the daemon was for.
    acting: HashMap<ActId, Acting>,
    last_act: ActId,
    tick: Repeat,
    /// Set for the next time a usage limit resets (see [`Event::LimitReset`]); stops as it
    /// fires.
    limit_reset: Repeat,
    redraw: Redraw,
}

impl<F: Frontend> App<F> {
    pub fn new(
        frontend: F,
        events: Sender<Event>,
        link: Link,
        desktop_found: Desktop,
        settings: Result<Settings, String>,
        start: Start,
    ) -> Self {
        let Start {
            cwd,
            backend,
            model,
        } = start;
        let Desktop {
            finds_windows,
            text_size: desktop_text_size,
            backends: available_backends,
            reached,
            editors: found_editors,
            tts_engines: found_tts,
            stt_engines: found_stt,
            stt_recorder: found_recorder,
            local_name,
            can_switch,
        } = desktop_found;
        let mut view = Presenter::new(frontend, finds_windows);
        let (settings, settings_problem) = match settings {
            Ok(settings) => (settings, None),
            Err(problem) => {
                tracing::warn!(%problem, "starting with the default settings");
                (Settings::default(), Some(problem))
            }
        };
        match &reached {
            Reached::ThisMachine(_) => {}
            Reached::Paired(name) => view.set_machine(&name.to_string()),
        }
        let location = match cwd {
            Some(cwd) => Location::Session(cwd),
            None => Location::Start,
        };
        let mut usage = UsagePanel {
            active_backend: backend,
            ..UsagePanel::default()
        };
        for candidate in provider::Backend::ALL {
            usage.for_backend_mut(candidate).available = available_backends.contains(&candidate);
        }
        let program_defaults = ProgramDefaultsPanel::new(&available_backends);
        view.set_program_defaults(&program_defaults.entries);
        view.set_installed(&available_backends);
        let mut app = Self {
            view,
            column: Column::new(backend, model.map(|model| ModelChoice { backend, model })),
            images: images::Images::start(events.clone()),
            last_key: Generation::default(),
            events,
            location,
            sessions: Vec::new(),
            overview: Vec::new(),
            built_overview: overview::Built {
                cards: Vec::new(),
                waiting: Vec::new(),
                open: Vec::new(),
            },
            live: Vec::new(),
            hosted: Vec::new(),
            listing_live: Refresh::Idle,
            listing_overview: Refresh::Idle,
            notified: HashMap::new(),
            answers: HashMap::new(),
            sessions_request: None,
            settings_problem,
            records: None,
            told_shown: None,
            settings,
            desktop_text_size,
            reached,
            default_backend: backend,
            available_backends,
            found_editors,
            found_tts,
            found_stt,
            found_recorder,
            speaking: None,
            next_speech_id: crate::ids::SpeechId::default(),
            dictation: None,
            next_dictation_id: crate::ids::DictationId::default(),
            config_file: None,
            start_filter: String::new(),
            session_filter: String::new(),
            show_older_sessions: false,
            deleting: Deleting::Not,
            usage,
            program_defaults,
            accepted_in_terminal: HashSet::new(),
            daemon: Daemon::Running,
            api_key: ApiKeyKept::Unknown,
            api_key_note: String::new(),
            machines: devices::MachinesState::new(local_name, can_switch),
            choosing_sign_in: None,
            resume_after_key_check: None,
            popping_out: Vec::new(),
            link,
            acting: HashMap::new(),
            last_act: ActId::default(),
            tick: Repeat::default(),
            limit_reset: Repeat::default(),
            redraw: Redraw::default(),
        };
        app.show_settings();
        app.init_machines_view();
        app
    }

    /// Returns the colours chosen for the paired machine this window reaches, if any were.
    fn machine_look(&self) -> Option<settings::Look> {
        match &self.reached {
            Reached::ThisMachine(_) => None,
            Reached::Paired(machine) => self.settings.machine_looks.get(machine).copied(),
        }
    }

    /// Shows the settings as they are now, everywhere they are shown.
    fn show_settings(&mut self) {
        let machine_look = self.machine_look();
        let settings = &self.settings;
        let view = &mut self.view;
        let projects_dir = settings
            .effective_projects_dir()
            .map_or_default(|dir| dir.to_string_lossy().into_owned());
        view.set_text_size(self.desktop_text_size * settings.scale());
        view.set_zoom_percent(settings.zoom_percent);
        view.set_composer_height(settings.composer_height_px);
        view.set_new_projects_in(&projects_dir);
        view.set_new_project_parent(&projects_dir);
        view.set_look(machine_look.unwrap_or(settings.look));
        view.set_machine_look(machine_look.is_some());
        view.set_appearance(settings.appearance);
        view.set_send_key(settings.send_with);
        view.set_peer_messages(settings.peer_messages);
        view.set_notifications(settings.notifications);
        view.set_han_language(settings.han_language());
        let editor_choices =
            open_in::Choices::reached(&self.found_editors, settings.editor.as_ref(), &self.reached);
        view.set_editors(&editor_choices.offered, editor_choices.chosen);
        view.set_tts_enabled(settings.tts_enabled);
        view.set_tts_auto_read(settings.tts_auto_read);
        view.set_tts_reply_in_language(settings.tts_reply_in_language);
        view.set_tts_voice(settings.tts_voice().unwrap_or(""));
        view.set_tts_command(settings.tts_command().unwrap_or(""));
        let tts_choices =
            speech::Choices::of(&self.found_tts, settings.tts_engine, settings.tts_command());
        let tts_engine = tts_choices
            .chosen
            .and_then(|index| tts_choices.offered.get(index).copied());
        let tts_languages = crate::tts::SpeechLanguage::for_tts_engine(tts_engine);
        let tts_language = if tts_languages.contains(&settings.tts_language) {
            settings.tts_language
        } else {
            crate::tts::SpeechLanguage::Auto
        };
        view.set_tts_language(tts_languages, tts_language);
        view.set_tts_engines(&tts_choices.offered, tts_choices.chosen);
        view.set_stt_enabled(settings.stt_enabled);
        view.set_stt_language(settings.stt_language);
        view.set_stt_domain(settings.stt_domain);
        view.set_stt_command(settings.stt_command().unwrap_or(""));
        let stt_choices =
            speech::SttChoices::of(&self.found_stt, settings.stt_engine, settings.stt_command());
        view.set_stt_engines(&stt_choices.offered, stt_choices.chosen);
        view.set_allow_model_downloads(settings.allow_model_downloads);
        view.refresh_speech_models();
        self.sync_stt_project_topic();
    }

    /// Takes the settings wartend read anew. A window on another machine keeps its own keys as
    /// it has them.
    fn daemon_settings_read(&mut self, read: Result<Settings, String>) {
        match read {
            Ok(mut settings) => {
                match self.reached {
                    Reached::ThisMachine(_) => {}
                    Reached::Paired(_) => settings.take_window_keys(&self.settings),
                }
                self.settings_now(settings);
            }
            Err(problem) => self.settings_unreadable(&problem),
        }
    }

    /// Takes the window's keys from its machine's settings read anew.
    fn window_settings_read(&mut self, read: Result<Settings, String>) {
        match read {
            Ok(here) => {
                let mut settings = self.settings.clone();
                settings.take_window_keys(&here);
                self.settings_now(settings);
            }
            Err(problem) => self.settings_unreadable(&problem),
        }
    }

    /// Shows `settings` if they differ from those shown: a window hears back each change it
    /// keeps.
    fn settings_now(&mut self, settings: Settings) {
        if settings == self.settings {
            return;
        }
        self.settings = settings;
        self.show_settings();
        self.refresh_overview();
        self.redraw = Redraw::everything();
    }

    /// Keeps the last settings that could be read, until the file is put right.
    fn settings_unreadable(&mut self, problem: &str) {
        self.fail(format!(
            "{problem}\nThe window keeps the settings it read last until the file is put right."
        ));
    }

    /// Opens the first session when given a folder or `--resume`, or starts on the start page.
    pub fn begin(
        &mut self,
        hosted: Vec<Hosted>,
        live: Vec<LiveSession>,
        resume: Option<SessionId>,
        mode: Option<PermissionMode>,
        prompt: Option<&str>,
    ) {
        let starting_in_session = matches!(&self.location, Location::Session(_));
        if starting_in_session {
            self.load_sessions();
        }
        // Known before resuming: a session the daemon runs is attached to, one running
        // elsewhere watched, neither resumed by a second process writing the same transcript.
        self.view.set_running_sessions(hosted.len());
        self.hosted = hosted;
        let resuming = resume.is_some();
        if resuming || !starting_in_session {
            self.live = live;
        }
        // A Claude Code session to continue asks what it signs in with when an API key is
        // kept: it waits for the keyring's answer.
        match resume {
            Some(id) => self.resume_after_key_check = Some(id),
            None if starting_in_session => {
                self.new_session(self.column.status.backend, self.column.status.sign_in_with);
            }
            None => {}
        }
        self.check_api_key();
        // Said in the window, not only the log: what is changed now isn't kept.
        if let Some(error) = self.settings_problem.take() {
            self.fail(format!(
                "{error}\nThe window runs with the default settings, and keeps no change until the \
                 file is put right."
            ));
        }
        if let Some(mode) = mode {
            self.set_mode(ChosenMode::Claude(mode));
        }
        match prompt {
            // Sent once the transcript is shown (see `session_loaded`).
            Some(prompt) if resuming => self.column.held_prompt = Some(prompt.to_owned()),
            Some(prompt) if starting_in_session => self.send(prompt),
            Some(_) | None => {}
        }
        self.refresh_overview();
        self.records = self.watch(Target::Records);
        self.tick.start(TICK, self.events.clone(), || Event::Tick);
        self.tick();
        self.render();
    }

    /// Takes events until the window quits, drawing once per batch.
    pub async fn run(mut self, events: Receiver<Event>) {
        while let Ok(event) = events.recv().await {
            let mut flow = self.handle(event);
            while flow.is_continue()
                && let Ok(event) = events.try_recv()
            {
                flow = self.handle(event);
            }
            if flow.is_break() {
                break;
            }
            if self.column.restart_waits && !self.under_way() {
                self.restart();
            }
            self.render();
        }
    }

    fn handle(&mut self, event: Event) -> ControlFlow<()> {
        match event {
            Event::Action(action) => return self.act(action),
            Event::Agent { generation, output } => self.take(generation, output),
            Event::SessionsListed { cwd, sessions } => self.sessions_listed(&cwd, sessions),
            Event::ProjectsListed(projects) => {
                let shown: Vec<_> = projects
                    .into_iter()
                    .filter(|project| !self.settings.is_removed(&project.path))
                    .collect();
                self.view.render_projects(&shown);
            }
            Event::SessionLoaded { id, path, result } => self.session_loaded(&id, path, result),
            Event::TranscriptGrew { id, result } => self.transcript_grew(&id, result),
            Event::PeekGrew { task, result } => self.peek_grew(&task, result),
            Event::LiveListed(live) => self.live_listed(live),
            Event::WorktreeRead { id, worktree } => self.worktree_read(&id, worktree),
            Event::ChangesRead {
                session,
                scope,
                result,
            } => self.changes_read(&session, scope, result),
            Event::DiffRead {
                session,
                root,
                path,
                result,
            } => self.diff_read(&session, &root, &path, result),
            Event::Acted { request, result } => self.acted(request, result),
            Event::Answered {
                request,
                answer,
                lines,
            } => {
                if let Some(reading) = self.answers.remove(&request) {
                    if matches!(reading, Reading::Sessions { .. })
                        && self
                            .sessions_request
                            .is_some_and(|latest| latest != request)
                    {
                        return ControlFlow::Continue(());
                    }
                    if let Some(event) = reading.answered(answer, lines) {
                        return self.handle(event);
                    }
                }
            }
            Event::LinkedWorktreeRead {
                cwd,
                worktree,
                replace,
            } => {
                if worktree.is_some()
                    && (replace
                        || (self.column.status.worktree.is_none()
                            && self.location.cwd() == Some(cwd.as_path())))
                {
                    self.column.status.worktree = worktree;
                }
            }
            Event::FolderRead { typed, result } => match result {
                Ok(path) => {
                    if typed {
                        self.view.projects_opened();
                    }
                    self.enter_project(Folder::checked(path).into_path());
                }
                Err(problem) if typed => self.view.set_project_problem(&problem),
                Err(problem) => self.fail(problem),
            },
            Event::Picked { request, folder } => {
                // Nothing picked, or for a request since forgotten: nothing updates.
                if let (Some(Acting::Picking(target)), Some(folder)) =
                    (self.acting.remove(&request), folder)
                {
                    match target {
                        PickingTarget::OpenFolder => {
                            self.read_folder(folder);
                        }
                        PickingTarget::NewProjectParent => {
                            self.view.set_new_project_parent(&folder.to_string_lossy());
                        }
                        PickingTarget::DefaultProjectsDir => self.set_new_projects_in(Some(folder)),
                    }
                }
            }
            Event::Trusted { request, trust } => self.trust_read(request, trust),
            Event::ClaudeTrustRead { request, trusted } => self.claude_trust_read(request, trusted),
            Event::CodeColoured => self.view.command(Command::DrawColouredCode),
            Event::SeatFailed(failure) => {
                tracing::warn!(%failure, "the frontend's desktop didn't do it");
                self.fail(failure);
            }
            Event::SpeechPlaying(id) => self.speech_playing(id),
            Event::SpeechEnded(id) => self.speech_ended(id),
            Event::DictationLevels { id, levels } => self.dictation_levels(id, levels),
            Event::DictationFinished { id, result } => self.dictation_finished(id, result),
            Event::SpeechModelChanged {
                model,
                installed,
                error,
            } => self.speech_model_changed(model, installed, error.as_deref()),
            Event::ImageShown { key, shown } => {
                if self.images.wanted(key) {
                    self.view
                        .show_image(key, shown.as_ref().map_err(ToString::to_string));
                    self.column.chat.image_shown(key);
                }
            }
            Event::Pasted { request, pasted } => {
                self.acting.remove(&request);
                match pasted {
                    Ok(picture) => {
                        self.column.attached.push(picture);
                        self.view.render_attached(&self.column.attached);
                    }
                    // Text was pasted, most likely; the composer took it.
                    Err(PasteFailure::NoImage) => {}
                    Err(failure) => self.fail(failure.to_string()),
                }
            }
            Event::DaemonLost => {
                // The line may write still as it can't be read: ending the session down it
                // would end it in the daemon.
                if let Some(process) = self.column.process.take() {
                    process.lost();
                }
                self.forget_process();
                match self.daemon {
                    Daemon::Running => {
                        self.fail("Lost the Warte daemon. Restart Warte to go on.");
                    }
                    // Said as it began.
                    Daemon::ShuttingDown => {}
                }
            }
            Event::LineLost => {
                if let Some(process) = self.column.process.take() {
                    process.lost();
                }
                self.forget_process();
                // Asked on the lost line: no answer comes.
                self.answers.clear();
                self.acting.clear();
                self.listing_live = Refresh::Idle;
                self.fail("Lost the connection to wartend. Reconnecting…");
            }
            Event::Reconnected { hosted, live } => self.reconnected(hosted, live),
            Event::DaemonShuttingDown => {
                self.daemon = Daemon::ShuttingDown;
                self.column
                    .chat
                    .info("Warte is shutting down. Every session ends.");
            }
            Event::Refused { asked, why } => self.refused(asked, why),
            Event::Hosted(hosted) => {
                self.view.set_running_sessions(hosted.len());
                self.hosted = hosted;
                self.pop_out_if_free();
                self.refresh_overview();
                self.refresh_hosted_peek();
                self.redraw.sessions = true;
                self.redraw.tasks = true;
                self.redraw.peek = true;
            }
            Event::HostedPeek { hosted, steps } => self.hosted_peek_read(hosted, steps),
            Event::Changed(watched) => self.changed(watched),
            Event::Tick => self.tick(),
            Event::Listen => self.listen(),
            Event::PollOutput => self.poll_output(),
            Event::LimitReset => self.limit_reset(),
            Event::ApiKeyStored(stored) => self.api_key_stored(stored),
            Event::OverviewListed(projects) => {
                if self.listing_overview.done() {
                    self.load_overview();
                }
                self.overview = projects;
                self.refresh_overview();
            }
            Event::ProjectCreated { request, result } => self.project_created(request, result),
            Event::SettingsNotKept(why) => {
                self.fail(format!("A change to your settings wasn't kept: {why}"));
            }
            Event::DaemonSettingsRead(read) => self.daemon_settings_read(read),
            Event::WindowSettingsRead(read) => self.window_settings_read(read),
            Event::ProviderUsageRead { backend, usage } => {
                self.provider_usage_read(backend, usage);
            }
            Event::ProgramDefaultsRead(defaults) => {
                self.program_defaults_read(defaults);
            }
            Event::DoctorRead(doctor) => self.doctor_read(&doctor),
            Event::DevicesRead(devices) => self.devices_read(&devices),
            Event::ServingRead(served) => self.serving_read(served),
            Event::Invited(result) => self.invited(result),
            Event::InviteResolved { invited, addresses } => {
                self.invite_resolved(&invited, addresses);
            }
            Event::InviteTick => self.invite_tick(),
            Event::MachinesLoaded(loaded) => self.machines_loaded(loaded),
            Event::MachineRenamed { from, to } => self.machine_renamed(&from, &to),
            Event::MachineNote(note) => self.machine_note(note),
            Event::BluetoothScanned(result) => self.bluetooth_scanned(result),
            Event::MachinePaired(result) => self.machine_paired(result),
            Event::SwitchFailed(error) => self.switch_failed(error),
            Event::MarkdownFileRead {
                display_path,
                fallback,
                result,
            } => self.markdown_file_read(display_path, fallback, result),
        }
        ControlFlow::Continue(())
    }

    fn act(&mut self, action: Action) -> ControlFlow<()> {
        match action {
            Action::Send(text) => {
                self.stop_speaking();
                self.send(&text);
            }
            Action::Interrupt => self.interrupt(),
            Action::NewSession(backend, sign_in)
            | Action::NewSessionInProject(backend, sign_in) => {
                self.new_session(backend, sign_in);
            }
            Action::NewApiKeySession(model) => {
                if let Some(model) = model {
                    self.column.status.model_choice = Some(ModelChoice {
                        backend: provider::Backend::Claude,
                        model,
                    });
                }
                self.new_session(provider::Backend::Claude, provider::SignInWith::ApiKey);
            }
            Action::ContinueWith(sign_in) => self.continue_with(sign_in),
            Action::StoreApiKey(pasted) => self.store_api_key(&pasted.0),
            Action::RemoveApiKey => self.ask_daemon_here(LocalAct::RemoveApiKey, Acting::ApiKey),
            Action::OpenSession(id) => self.open_session(id),
            Action::OpenSessionFolder(id) => {
                if let Some(folder) = self.session_folder(&id) {
                    self.view.seat(Seat::OpenFolder(folder));
                }
            }
            Action::OpenSessionInEditor(id) => self.open_session_in_editor(&id),
            Action::OpenInEditor => self.open_in_editor(),
            Action::EndSession(id) => {
                if let Some(hosted) = self.hosted.iter().find(|hosted| hosted.session == id)
                    && link::send(&self.link, ToDaemon::EndHosted { hosted: hosted.id }).is_err()
                {
                    self.fail("Lost the Warte daemon.");
                }
            }
            Action::CloseSession(id) => self.close_session(id),
            Action::PopOut => self.pop_out(),
            Action::ToggleOlderSessions => {
                self.show_older_sessions = !self.show_older_sessions;
                self.redraw.sessions = true;
            }
            Action::CleanUpSessions(backend) => self.start_cleanup_session(backend),
            Action::RequestDeleteSession(id) => self.request_delete_session(id),
            Action::ConfirmDeleteSession => self.confirm_delete_session(),
            Action::CancelDeleteSession => {
                if let Deleting::Confirming(_) = self.deleting {
                    self.deleting = Deleting::Not;
                    self.redraw.sessions = true;
                }
            }
            Action::OpenStart => self.open_start(),
            Action::EnterProject(folder) => self.enter_project(folder),
            Action::JumpTo(target) => self.jump_to(target),
            Action::NextWaiting => self.next_waiting(),
            Action::AnswerWaiting {
                hosted,
                request_id,
                digest,
                decision,
            } => {
                if link::send(
                    &self.link,
                    ToDaemon::AnswerHosted {
                        hosted,
                        request_id,
                        digest,
                        decision,
                    },
                )
                .is_err()
                {
                    self.fail("Lost the Warte daemon.");
                }
            }
            Action::Back => self.back(),
            Action::BrowseNewProjectParent => self.pick_folder(PickingTarget::NewProjectParent),
            Action::CreateProject { parent, name } => self.create_project(&parent, name),
            Action::ClearNewProjectError => self.view.set_new_project_error(""),
            Action::OpenProject(typed) => {
                self.read_here(
                    LocalRead::TypedFolder(typed),
                    Reading::Folder { typed: true },
                );
            }
            Action::BrowseProject => self.pick_folder(PickingTarget::OpenFolder),
            Action::ListProjects => {
                self.view.set_project_problem("");
                self.read(Read::Projects, Reading::Projects);
            }
            Action::ChooseModel(index) => self.choose_model(index),
            Action::ChooseMode(index) => self.choose_mode(index),
            Action::ChooseEffort(index) => self.choose_effort(index),
            Action::RenameSession(title) => self.rename_session(&title),
            Action::DraftEdited(draft) => self.draft_edited(&draft),
            Action::PickCommand(index) => self.pick_command(index),
            Action::RecallOlder => self.recall_older(),
            Action::RecallNewer => self.recall_newer(),
            Action::RunCommand(index) => self.run_command(index),
            Action::Toggle(index) => self.column.chat.toggle(index),
            Action::CopyEntry(index) => {
                if let Some(entry) = self.column.chat.entries.get(index) {
                    self.view.copy(entry.copy_text());
                }
            }
            Action::PreviewEntry(index) => self.open_markdown_preview(index),
            Action::PreviewChangedMarkdown => self.preview_changed_markdown(),
            Action::CloseMarkdownPreview => self.close_markdown_preview(),
            Action::SetPreviewLayout(layout) => self.set_preview_layout(layout),
            Action::SetPreviewMode(mode) => self.set_preview_mode(mode),
            Action::SelectPreviewSection { index, extend } => {
                self.select_preview_section(index, extend);
            }
            Action::SelectPreviewHeadingSection {
                section_index,
                start_kind,
            } => self.select_preview_heading_section(section_index, start_kind),
            Action::AnnotatePreviewSelection {
                owner,
                selected,
                kind,
            } => self.annotate_preview_selection(&owner, &selected, kind),
            Action::AnnotatePreviewSourceSelection {
                anchor,
                cursor,
                kind,
            } => self.annotate_preview_source_selection(anchor, cursor, kind),
            Action::ClearPreviewRange => self.clear_preview_range(),
            Action::StartPreviewAnnotation { section, kind } => {
                self.start_preview_annotation(section, kind);
            }
            Action::SetPreviewDraftKind(kind) => self.set_preview_draft_kind(kind),
            Action::SaveNewPreviewAnnotation(text) => self.save_new_preview_annotation(&text),
            Action::CancelPreviewAnnotation => self.cancel_preview_annotation(),
            Action::EditPreviewAnnotation(index) => self.edit_preview_annotation(index),
            Action::UpdatePreviewAnnotation { index, kind, text } => {
                self.update_preview_annotation(index, kind, &text);
            }
            Action::RemovePreviewAnnotation(index) => self.remove_preview_annotation(index),
            Action::FlagPreviewLockViolations => self.flag_preview_lock_violations(),
            Action::InsertPreviewComments => self.insert_preview_comments(),
            Action::SendPreviewComments => self.send_preview_comments(),
            Action::SpeakEntry(index) => self.speak_entry(index),
            Action::StopSpeaking => self.stop_speaking(),
            Action::ToggleDictation => self.toggle_dictation(),
            Action::EditQueuedPrompt(prompt) => self.edit_queued_prompt(prompt),
            Action::EditLastQueuedPrompt => self.edit_last_queued_prompt(),
            Action::SaveQueuedPrompt(prompt, text) => self.save_queued_prompt(prompt, &text),
            Action::CancelEditQueuedPrompt => self.cancel_edit_queued_prompt(),
            Action::CancelQueuedPrompt(prompt) => self.cancel_queued_prompt(prompt),
            Action::RestoreQueuedPrompt(prompt) => self.restore_queued_prompt(prompt),
            Action::Copy(text) => self.view.copy(&text),
            Action::OpenUrl(url) => self.view.seat(Seat::OpenUrl(url)),
            Action::Allow(request) => self.allow(&request, false),
            Action::AllowAlways(request) => self.allow(&request, true),
            Action::Deny { request, feedback } => self.deny(&request, &feedback),
            Action::ToggleOption { question, option } => self.toggle_option(question, option),
            Action::SetOther { question, text } => self.set_other(question, text),
            Action::SetNotes { question, text } => self.set_notes(question, text),
            Action::AnswerQuestions(request) => self.answer_questions(&request),
            Action::ApprovePlan {
                request,
                mode,
                overall,
            } => self.approve_plan(&request, mode, &overall),
            Action::EditComment(section) => self.edit_comment(Some(section)),
            Action::CancelComment => self.edit_comment(None),
            Action::SetComment { section, text } => self.set_comment(section, &text),
            Action::ContinueHere => self.continue_here(),
            Action::GoToWindow => self.go_to_window(),
            Action::AskSide(question) => self.ask_side(&question),
            Action::ToggleSide => self.toggle_side(),
            Action::DismissSide => self.dismiss_side(),
            Action::CopySide(index) => self.copy_side(index),
            Action::SideToConversation => self.side_to_conversation(),
            Action::BranchSide => self.branch_side(),
            Action::ShowChanges => self.show_changes(),
            Action::CloseChanges => self.close_changes(),
            Action::ChangesScope(scope) => self.choose_changes_scope(scope),
            Action::ChangesLayout(layout) => self.choose_changes_layout(layout),
            Action::SelectChangedFile(index) => self.select_changed_file(index),
            Action::ToggleReviewed => self.toggle_reviewed(),
            Action::EditLineComment(row) => self.edit_line_comment(row),
            Action::SetLineComment(row, text) => self.set_line_comment(row, &text),
            Action::CancelLineComment => self.cancel_line_comment(),
            Action::SendLineComments => self.send_line_comments(),
            Action::OpenPeek(task) => self.open_peek(task),
            Action::OpenHostedPeek(hosted) => self.open_hosted_peek(hosted),
            Action::OpenPeekedSession => self.open_peeked_session(),
            Action::EndHosted(hosted) => {
                if link::send(&self.link, ToDaemon::EndHosted { hosted }).is_err() {
                    self.fail("Lost the Warte daemon.");
                }
            }
            Action::ClosePeek => self.close_peek(),
            Action::StopTask(task) => self.stop_task(task),
            Action::StopAllTasks => self.stop_all_tasks(),
            Action::OpenWorktree => self.open_worktree(),
            Action::ShowUsage => self.show_usage(),
            Action::RefreshUsage => self.refresh_usage(),
            Action::SelectUsageTab(index) => self.select_usage_tab(index),
            Action::HideUsage => {
                self.usage.open = false;
                self.redraw.usage = true;
            }
            Action::TogglePinProject(path) => {
                self.change_settings(settings::Change::TogglePinProject(path));
                self.refresh_overview();
            }
            Action::ToggleHideProject(path) => {
                self.change_settings(settings::Change::ToggleHideProject(path));
                self.refresh_overview();
            }
            Action::RemoveProject(path) => {
                self.change_settings(settings::Change::RemoveProject(path));
                self.refresh_overview();
            }
            Action::SetProjectSort(sort) => {
                self.change_settings(settings::Change::ProjectSort(sort));
                self.refresh_overview();
            }
            Action::ToggleShowHiddenProjects => {
                let show = !self.settings.show_hidden_projects;
                self.change_settings(settings::Change::ShowHiddenProjects(show));
                self.redraw.overview = true;
            }
            Action::ToggleShowAllProjects => {
                let show = !self.settings.show_all_projects;
                self.change_settings(settings::Change::ShowAllProjects(show));
                self.redraw.overview = true;
            }
            Action::FilterStartProjects(filter) => {
                self.start_filter = filter;
                self.redraw.overview = true;
            }
            Action::TrySignInAgain => self.try_sign_in_again(),
            Action::DismissSignIn => {
                if self.column.status.sign_in.waits_for_user() {
                    self.column.status.sign_in = SignIn::Unknown;
                }
            }
            Action::TrustFolder => self.trust_folder(),
            Action::TrustForClaudeCode => self.trust_for_claude_code(),
            Action::NotForClaudeCode => self.not_for_claude_code(),
            Action::StartWithoutFolderSettings => self.start_without_folder_settings(),
            Action::ToggleRun(index) => {
                if !self.column.open_runs.remove(&index) {
                    self.column.open_runs.insert(index);
                }
                self.redraw.runs = true;
            }
            Action::FilterSessions(filter) => {
                self.session_filter = filter;
                self.redraw.sessions = true;
            }
            Action::Zoom(zoom) => {
                self.settings.zoom(zoom);
                self.view
                    .set_text_size(self.desktop_text_size * self.settings.scale());
                self.view.set_zoom_percent(self.settings.zoom_percent);
                self.change_settings(settings::Change::ZoomPercent(self.settings.zoom_percent));
            }
            Action::ChooseLook(look) => {
                self.view.set_look(look);
                match &self.reached {
                    Reached::ThisMachine(_) => self.change_settings(settings::Change::Look(look)),
                    Reached::Paired(machine) => {
                        let machine = machine.clone();
                        self.view.set_machine_look(true);
                        self.change_settings(settings::Change::MachineLook {
                            machine,
                            look: Some(look),
                        });
                    }
                }
            }
            Action::DismissNotice => self.view.clear_notice(),
            Action::UseUsualLook => {
                if let Reached::Paired(machine) = &self.reached {
                    let machine = machine.clone();
                    self.view.set_look(self.settings.look);
                    self.view.set_machine_look(false);
                    self.change_settings(settings::Change::MachineLook {
                        machine,
                        look: None,
                    });
                }
            }
            Action::ChooseAppearance(appearance) => {
                self.settings.appearance = appearance;
                self.view.set_appearance(appearance);
                self.change_settings(settings::Change::Appearance(appearance));
            }
            Action::RecolourCode => {
                self.view.command(Command::RecolourCode);
                // Messages already drawn, and the side panel's answers, are drawn again in them.
                self.column.chat.touch_all();
                self.redraw.side = true;
            }
            Action::SendWith(key) => {
                self.view.set_send_key(key);
                self.change_settings(settings::Change::SendWith(key));
            }
            Action::PeerMessages(peer_messages) => {
                self.view.set_peer_messages(peer_messages);
                self.change_settings(settings::Change::PeerMessages(peer_messages));
            }
            Action::Notifications(enabled) => {
                self.settings.notifications = enabled;
                self.view.set_notifications(enabled);
                self.change_settings(settings::Change::Notifications(enabled));
            }
            Action::ChooseEditor(index) => self.choose_editor(index),
            Action::TtsEnabled(enabled) => self.set_tts_enabled(enabled),
            Action::TtsAutoRead(enabled) => self.set_tts_auto_read(enabled),
            Action::TtsReplyInLanguage(enabled) => self.set_tts_reply_in_language(enabled),
            Action::ChooseTtsLanguage(index) => self.choose_tts_language(index),
            Action::SetTtsVoice(voice) => self.set_tts_voice(&voice),
            Action::ChooseTtsEngine(index) => self.choose_tts_engine(index),
            Action::SetTtsCommand(command) => self.set_tts_command(&command),
            Action::SttEnabled(enabled) => self.set_stt_enabled(enabled),
            Action::ChooseSttLanguage(language) => self.set_stt_language(language),
            Action::ChooseSttDomain(domain) => self.set_stt_domain(domain),
            Action::SetSttProjectTopic(topic) => self.set_stt_project_topic(&topic),
            Action::ChooseSttEngine(index) => self.choose_stt_engine(index),
            Action::SetSttCommand(command) => self.set_stt_command(&command),
            Action::DownloadSpeechModel(model) => self.download_speech_model(model),
            Action::RemoveSpeechModel(model) => self.remove_speech_model(model),
            Action::LoadDoctor => self.load_doctor(),
            Action::OpenConfig => {
                if let Some(config) = self.config_file.clone() {
                    self.open_path_in_editor(config);
                }
            }
            Action::LoadDevices => self.load_devices(),
            Action::ForgetDevice(index) => self.forget_device(index),
            Action::OpenMachines => self.open_machines(),
            Action::ConnectMachine(name) => self.connect_machine(name),
            Action::ConnectLocalMachine => self.connect_local_machine(),
            Action::RenameMachine { from, to } => self.rename_machine(from, to),
            Action::ForgetMachine(name) => self.forget_machine(name),
            Action::ScanBluetooth => self.scan_bluetooth(),
            Action::OpenBluetoothSettings => self.open_bluetooth_settings(),
            Action::PairMachine { target, code, name } => self.pair_machine(target, code, name),
            Action::RequestInvite => self.request_invite(),
            Action::ClearInvite => self.clear_invite(),
            Action::CopyAddress(address) => self.copy_address(address),
            Action::RefreshMachines => self.refresh_machines(),
            Action::LoadProgramDefaults => self.load_program_defaults(),
            Action::SetProgramDefaultModel { backend, index } => {
                self.set_program_default_model(backend, index);
            }
            Action::SetProgramDefaultMode { backend, index } => {
                self.set_program_default_mode(backend, index);
            }
            Action::HanLanguage(language) => {
                self.view.set_han_language(language);
                self.change_settings(settings::Change::HanText(language));
                // Messages already drawn are drawn again in it.
                self.column.chat.touch_all();
            }
            Action::ComposerHeight(height_px) => {
                self.change_settings(settings::Change::ComposerHeight(height_px));
            }
            Action::SetNewProjectsIn(dir) => {
                let trimmed = dir.trim();
                let next = (!trimmed.is_empty()).then(|| PathBuf::from(trimmed));
                self.set_new_projects_in(next);
            }
            Action::BrowseNewProjectsIn => self.pick_folder(PickingTarget::DefaultProjectsDir),
            Action::PasteImage => self.view.seat(Seat::PasteImage),
            Action::RemoveImage(index) => {
                if index < self.column.attached.len() {
                    self.column.attached.remove(index);
                    self.view.render_attached(&self.column.attached);
                }
            }
            Action::ToggleShell => self.toggle_shell(),
            Action::ShutDown => {
                if link::send(&self.link, ToDaemon::Local(Local::ShutDown)).is_err() {
                    self.fail("Lost the Warte daemon.");
                }
            }
            Action::Quit => {
                self.quit();
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    }

    fn render(&mut self) {
        let redraw = std::mem::take(&mut self.redraw);
        let cwd_buf = self.location.cwd().map_or_default(Path::to_path_buf);
        let cwd = cwd_buf.as_path();
        let (project_name, project_folder, session_title, can_back) = match &self.location {
            Location::Start => (String::new(), String::new(), String::new(), false),
            Location::Machines => (String::new(), String::new(), String::new(), true),
            Location::Project(folder) => (
                sessions::folder_name(folder),
                folder.to_string_lossy().into_owned(),
                String::new(),
                true,
            ),
            Location::Session(folder) => (
                sessions::folder_name(folder),
                folder.to_string_lossy().into_owned(),
                self.column
                    .status
                    .title
                    .as_deref()
                    .unwrap_or("New session")
                    .to_owned(),
                true,
            ),
        };
        self.view.render_nav(
            self.location.view(),
            &project_name,
            &project_folder,
            &session_title,
            can_back,
        );
        if self.column.status.session_id != self.told_shown {
            self.told_shown.clone_from(&self.column.status.session_id);
            self.view
                .command(Command::SessionShown(self.told_shown.clone()));
        }
        // A question or permission request new at the front waits on you: the window asks for
        // your attention, which it is given at once while you are in it.
        let asking = self.column.asks.front().map(|ask| ask.request.clone());
        if asking.is_some() && asking != self.column.attention_for {
            self.view.command(Command::RequestAttention);
        }
        self.column.attention_for = asking;
        let changes = self.column.chat.take_changes();
        if changes.contains(&Change::Reset) {
            let shown = self.column.chat.image_keys();
            self.images.keep(&shown);
            self.view.keep_images(&shown);
        }
        for (key, bytes) in self.column.chat.take_images() {
            if !self.images.ask(key, bytes) {
                self.view
                    .show_image(key, Err("the window's image decoder is gone".to_owned()));
            }
        }
        // Streamed text adds no message and folds no run.
        let restructured = redraw.runs
            || changes
                .iter()
                .any(|change| !matches!(change, Change::Grew(_)));
        let editable_queue =
            self.column.watch.is_none() && self.column.status.capabilities().editable_queue;
        self.view.render_transcript(
            &self.column.chat,
            changes,
            cwd,
            &self.column.open_runs,
            redraw.runs,
            editable_queue,
        );
        if restructured {
            self.view.render_pinned(&self.column.chat);
        }
        if restructured || redraw.prompt {
            let asked = self
                .column
                .asks
                .front()
                .and_then(|ask| ask.tool_use.as_ref());
            self.view
                .render_asked(asked.and_then(|id| self.column.chat.tool_index(id)));
        }
        self.view.render_activity(
            &self.column.status,
            !self.column.asks.is_empty(),
            self.column.chat.shell_running(),
        );
        let asking = match &self.column.trust_gate {
            TrustGate::Asking { runs, .. } => Some(runs.as_slice()),
            TrustGate::Open | TrustGate::Checking { .. } => None,
        };
        let worktree = self.current_worktree().cloned();
        self.view.render_status(
            &self.column.status,
            asking,
            matches!(self.column.claude_trust_ask, ClaudeTrustAsk::Asking(_)),
            cwd,
            self.column.watch.as_ref(),
            worktree.as_ref(),
        );
        self.view.render_plan_limits(self.plan_limits());
        let choosing = self.choosing_sign_in.as_ref().map(|id| {
            self.sessions
                .iter()
                .find(|session| &session.id == id)
                .map_or_else(|| id.as_str().to_owned(), |session| session.title.clone())
        });
        self.view
            .render_api_key(self.api_key, &self.api_key_note, choosing.as_deref());
        if redraw.menus {
            self.view.render_menus(&self.column.status);
        }
        if redraw.prompt {
            self.view
                .render_prompt(&self.column.asks, cwd, self.column.status.backend);
        }
        if redraw.usage {
            self.view.render_usage(&self.usage, &self.column.status);
        }
        if redraw.tasks {
            let children = child_sessions(
                &self.hosted,
                self.location.cwd(),
                self.column.watch.as_ref(),
                self.column.status.session_id.as_ref(),
            );
            self.view.render_tasks(
                &self.column.status.tasks,
                &children,
                self.column.status.tasks_left_running,
                self.location.cwd(),
                &self.live,
            );
        }
        if redraw.peek || redraw.tasks {
            self.view.render_peek(
                self.column.peek.as_ref(),
                &self.column.status.tasks,
                &self.hosted,
            );
        }
        if redraw.changes {
            self.view.render_changes(
                self.column.changes.as_ref(),
                &self.column.line_comments,
                self.column.status.turn_changed,
            );
        }
        if redraw.side {
            let can_ask =
                self.column.watch.is_none() && self.column.status.capabilities().side_questions;
            let can_branch = can_ask
                && !self.column.status.turns.under_way()
                && self.column.status.session_id.is_some()
                && self.column.side.has_answers()
                && !self.column.side.pending();
            self.view
                .render_side(&self.column.side, can_ask, can_branch);
        }
        if redraw.overview || redraw.sessions {
            let shown = self
                .column
                .watch
                .as_ref()
                .map(|watch| &watch.session.id)
                .or(self.column.status.session_id.as_ref());
            let own_session = matches!(self.location, Location::Session(_))
                .then(|| {
                    self.column
                        .watch
                        .is_none()
                        .then_some(self.column.status.session_id.as_ref())
                        .flatten()
                })
                .flatten();
            self.view.render_overview(
                &self.built_overview,
                shown,
                OverviewView {
                    sort: self.settings.project_sort,
                    show_hidden: self.settings.show_hidden_projects,
                    show_all: self.settings.show_all_projects,
                    filter: &self.start_filter,
                    own_session,
                },
            );
        }
        // The own session's row changes with its turns, questions and agents, which no list
        // update says.
        let own = self.own_mark();
        if redraw.sessions || own != self.column.own_listed {
            self.column.own_listed = own;
            if let Some(folder) = self.location.cwd() {
                let shown = self
                    .column
                    .watch
                    .as_ref()
                    .map(|watch| &watch.session.id)
                    .or(self.column.status.session_id.as_ref());
                let listing = sidebar::Listing {
                    own: own.and_then(|mark| self.own_session(mark)),
                    live: &self.live,
                    hosted: &self.hosted,
                    saved: &self.sessions,
                    shown,
                    folder,
                    filter: &self.session_filter,
                    show_older: self.show_older_sessions,
                };
                let rows = sidebar::rows(&listing);
                let cleanup = sidebar::cleanup_counts(&listing);
                let (pending, problem) = match &self.deleting {
                    Deleting::Not => (None, None),
                    Deleting::Confirming(delete) => (
                        Some((delete.title.as_str(), delete.backend.program())),
                        None,
                    ),
                    Deleting::Failed(why) => (None, Some(why.as_str())),
                };
                self.view.render_sidebar(
                    &rows,
                    &cleanup,
                    pending,
                    problem,
                    !self.session_filter.trim().is_empty(),
                );
            } else {
                self.view.render_sidebar(&[], &[], None, None, false);
            }
        }
        self.view.flush();
    }

    /// Returns how our own session is doing, while its process runs here.
    fn own_mark(&self) -> Option<OwnMark> {
        if self.column.watch.is_some()
            || self.column.process.is_none()
            || self.column.status.session_id.is_none()
        {
            return None;
        }
        let state = if !self.column.asks.is_empty() {
            LiveStatus::Waiting
        } else if self.column.status.in_turn() {
            LiveStatus::Busy
        } else {
            LiveStatus::Idle
        };
        let agents = self
            .column
            .status
            .tasks
            .running()
            .filter(|running| running.task.task_type.is_agent() && !running.task.ambient)
            .count();
        Some(OwnMark { state, agents })
    }

    /// Returns our own session as the session list shows it.
    fn own_session(&self, mark: OwnMark) -> Option<sidebar::Own<'_>> {
        let cwd = self.location.cwd()?;
        let id = self.column.status.session_id.as_ref()?;
        let title = self
            .column
            .status
            .title
            .as_deref()
            .or_else(|| {
                self.sessions
                    .iter()
                    .find(|saved| &saved.id == id)
                    .map(|saved| saved.title.as_str())
            })
            .unwrap_or("New session");
        Some(sidebar::Own {
            id,
            title,
            name: MessagingName::of(id, cwd).to_string(),
            state: mark.state,
            worktree: self
                .column
                .status
                .worktree
                .as_ref()
                .map(|worktree| worktree.name.as_str()),
            agents: mark.agents,
            program: provider::Program::of(
                self.column.status.backend,
                self.column.status.sign_in_with,
            ),
        })
    }

    /// Asks the daemon to read something; `reading` says what its answer becomes.
    fn read(&mut self, read: Read, reading: Reading) {
        self.read_with(|request| ToDaemon::Read { request, read }, reading);
    }

    /// Reads what only a window on wartend's own machine may; a device is refused.
    fn read_here(&mut self, read: LocalRead, reading: Reading) {
        self.read_with(
            |request| ToDaemon::Local(Local::Read { request, read }),
            reading,
        );
    }

    fn read_with(&mut self, reading_as: impl FnOnce(ActId) -> ToDaemon, reading: Reading) {
        self.last_act = self.last_act.next();
        let request = self.last_act;
        if link::send(&self.link, reading_as(request)).is_ok() {
            self.answers.insert(request, reading);
        } else {
            tracing::warn!("the daemon is gone: nothing is read");
        }
    }

    /// Asks the daemon to resolve the folder at `path`, to open it.
    fn read_folder(&mut self, path: PathBuf) {
        self.read(Read::Folder(path), Reading::Folder { typed: false });
    }

    /// Reads whether the working folder is a linked git worktree.
    fn read_linked_worktree(&mut self, cwd: PathBuf, replace: bool) {
        let read = Read::LinkedWorktree { cwd: cwd.clone() };
        self.read(read, Reading::LinkedWorktree { cwd, replace });
    }

    /// Asks the daemon to tell when what `target` names changes (`Event::Changed`).
    fn watch(&self, target: Target) -> Option<Watched> {
        let watched = Watched::new();
        match link::send(&self.link, ToDaemon::Watch { watched, target }) {
            Ok(()) => Some(watched),
            Err(link::Lost) => {
                tracing::warn!("the daemon is gone: changes go unnoticed");
                None
            }
        }
    }

    fn unwatch(&self, watched: Watched) {
        if link::send(&self.link, ToDaemon::Unwatch(watched)).is_err() {
            tracing::debug!("the daemon is gone with its watches");
        }
    }

    /// Applies `change` to the settings and has the window's machine keep it if it is the
    /// window's, else the daemon. We send the change alone, so what another window changed
    /// meanwhile is kept too.
    fn change_settings(&mut self, change: settings::Change) {
        self.settings.apply(change.clone());
        if change.belongs_to_window() {
            self.view.seat(Seat::KeepSetting(change));
        } else if link::send(&self.link, ToDaemon::Local(Local::ChangeSettings(change))).is_err() {
            self.fail("A change to your settings wasn't kept: the Warte daemon is gone.");
        }
    }

    /// Asks the daemon to do something on its machine; its answer comes as `Event::Acted`.
    fn ask_daemon(&mut self, act: Act, acting: Acting) {
        self.ask_daemon_with(|request| ToDaemon::Act { request, act }, acting);
    }

    /// Asks what only a window on wartend's own machine may; a device is refused.
    fn ask_daemon_here(&mut self, act: LocalAct, acting: Acting) {
        self.ask_daemon_with(
            |request| ToDaemon::Local(Local::Act { request, act }),
            acting,
        );
    }

    fn ask_daemon_with(&mut self, asking: impl FnOnce(ActId) -> ToDaemon, acting: Acting) {
        self.last_act = self.last_act.next();
        let request = self.last_act;
        if link::send(&self.link, asking(request)).is_err() {
            self.fail("Lost the Warte daemon.");
            return;
        }
        self.acting.insert(request, acting);
    }

    /// Asks the frontend's desktop for a folder, for `target`; it comes as `Event::Picked`.
    fn pick_folder(&mut self, target: PickingTarget) {
        self.last_act = self.last_act.next();
        self.acting.insert(self.last_act, Acting::Picking(target));
        self.view.seat(Seat::PickFolder(self.last_act));
    }

    fn acted(&mut self, request: ActId, result: Result<(), ActFailure>) {
        match (self.acting.remove(&request), result) {
            (Some(Acting::ApiKey), result) => self.api_key_changed(result),
            (Some(Acting::ProgramDefault(backend)), result) => {
                self.program_default_saved(backend, result);
            }
            (Some(Acting::ForgetDevice), result) => self.device_forgotten(result),
            (Some(Acting::Invite), Err(failure)) => {
                self.view.machines_mut().inviting = false;
                self.view.machines_mut().invite_note = failure.to_string();
            }
            (Some(Acting::DeleteSession(id)), result) => {
                self.session_deleted(&id, result);
            }
            (Some(Acting::Desktop), Err(failure)) => {
                tracing::warn!(%failure, "the daemon didn't do it");
                self.fail(failure.to_string());
            }
            // A folder picked is answered as `Picked`, a project as `Created`, an invite as `Invited`.
            (
                Some(
                    Acting::Desktop | Acting::Picking(_) | Acting::CreatingProject | Acting::Invite,
                ),
                Ok(()),
            )
            | (None, _) => {}
            (Some(Acting::Picking(_)), Err(failure)) => {
                self.fail(failure.to_string());
            }
            (Some(Acting::CreatingProject), Err(failure)) => {
                self.view.set_new_project_error(&failure.to_string());
            }
        }
    }

    /// Lets go of what waited for a request wartend refused, and says why: where it was asked,
    /// or else a moment in the top bar.
    fn refused(&mut self, asked: ipc::Asked, why: ipc::Refused) {
        if let ipc::Asked::Request(request) = asked {
            if self.acting.contains_key(&request) {
                self.acted(request, Err(ActFailure::Refused(why)));
                return;
            }
            if let Some(Reading::Devices) = self.answers.remove(&request) {
                self.devices_refused(why);
                return;
            }
        }
        self.view.set_notice(&why.to_string());
    }

    /// Says what failed: in the conversation where one shows, or else a moment in the top bar.
    fn fail(&mut self, failure: impl Into<String>) {
        match &self.location {
            Location::Session(_) => self.column.chat.error(failure),
            Location::Start | Location::Project(_) | Location::Machines => {
                self.view.set_notice(&failure.into());
            }
        }
    }

    /// Returns Claude Code's folder, where this window shares wartend's machine and can read it.
    fn claude_home(&self) -> Option<&ClaudeHome> {
        match &self.reached {
            Reached::ThisMachine(home) => home.as_ref(),
            Reached::Paired(_) => None,
        }
    }

    fn quit(&mut self) {
        self.tick.stop();
        self.let_go();
        self.view.command(crate::present::Command::Quit);
    }

    fn tick(&mut self) {
        self.list_live();
        self.load_overview();
        self.read_on();
    }

    /// Starts checking whether Claude Code has gone quiet (see [`Self::listen`]), counting
    /// from now.
    fn start_listening(&mut self) {
        self.column.heard = web_time::Instant::now();
        if self.column.listen.running() {
            return;
        }
        self.column
            .listen
            .start(LISTEN, self.events.clone(), || Event::Listen);
    }

    /// Says how long Claude Code has been quiet while a turn waits on the API, so that a
    /// blocked network doesn't look like "Starting" for ever. Stops once no turn is under way.
    fn listen(&mut self) {
        if !self.column.status.turns.under_way() {
            self.column.listen.stop();
            return;
        }
        if let Some(quiet) = gone_quiet(
            &self.column.status.doing,
            !self.column.asks.is_empty(),
            self.column.heard.elapsed(),
        ) {
            self.column.status.doing = Doing::Silent(quiet);
        }
    }

    fn changed(&mut self, watched: Watched) {
        if self.records == Some(watched) {
            self.list_live();
            self.load_overview();
        } else if self
            .column
            .watch
            .as_ref()
            .is_some_and(|watch| watch.watched == Some(watched))
        {
            self.read_on();
        } else if self.peeks_at(watched) {
            self.read_peek();
        } else {
            // A transcript no longer followed.
            self.unwatch(watched);
        }
    }

    /// Lists the running sessions again, once whatever listing is under way is done.
    fn list_live(&mut self) {
        if self.listing_live.wanted() {
            self.read(Read::Live, Reading::Live);
        }
    }

    /// Reads what the followed session's transcript says after what is shown.
    fn read_on(&mut self) {
        let Some(watch) = self.column.watch.as_mut() else {
            return;
        };
        if watch.reading.wanted() {
            let (id, place, from) = (watch.session.id.clone(), watch.place.clone(), watch.offset);
            self.read(Read::Transcript { place, from }, Reading::Followed { id });
        }
    }

    /// Stops watching the followed session's transcript.
    fn forget_watch(&self) {
        if let Some(watched) = self.column.watch.as_ref().and_then(|watch| watch.watched) {
            self.unwatch(watched);
        }
    }

    /// Takes the running sessions, ours left out, and notifies when one starts waiting for its
    /// user.
    fn live_listed(&mut self, mut live: Vec<LiveSession>) {
        if self.listing_live.done() {
            self.list_live();
        }
        let own = self.column.process.as_ref().and_then(Agent::pid);
        live.retain(|session| Some(session.pid) != own);
        for session in &live {
            let was = self
                .live
                .iter()
                .find(|known| known.id == session.id)
                .map(|known| known.status);
            let started_waiting = session.status == LiveStatus::Waiting
                && was.is_some_and(|was| was != LiveStatus::Waiting);
            // A session flipping between waiting and working doesn't make a notification each
            // time.
            let now = web_time::Instant::now();
            let recently = self
                .notified
                .get(&session.id)
                .is_some_and(|at| now.duration_since(*at) < NOTIFY_AGAIN);
            if self.settings.notifications && started_waiting && !recently {
                self.notified.insert(session.id.clone(), now);
                let summary = format!("{} needs you", session.name);
                let body = session.cwd.display().to_string();
                self.view.seat(Seat::Notify { summary, body });
            }
        }
        if let Some(watch) = self.column.watch.as_mut()
            && let Some(session) = live.iter().find(|session| session.id == watch.session.id)
        {
            watch.session.clone_from(session);
        }
        if live != self.live {
            self.live = live;
            self.refresh_overview();
            self.redraw.sessions = true;
        }
    }
}

/// Returns how long Claude Code has been `quiet`, in whole seconds, once that is [`QUIET`] or
/// longer while it works on an answer and nothing is `asking` you. A tool, compacting or a
/// retry say what they do themselves.
fn gone_quiet(doing: &Doing, asking: bool, quiet: Duration) -> Option<Duration> {
    let on_an_answer = matches!(
        doing,
        Doing::Starting
            | Doing::Thinking
            | Doing::ThinkingTokens(_)
            | Doing::Writing
            | Doing::Preparing(_)
            | Doing::Working
            | Doing::Silent(_)
    );
    (on_an_answer && !asking && quiet >= QUIET).then(|| Duration::from_secs(quiet.as_secs()))
}

/// What the window was started with: a folder, the program, and a model (else the program's
/// default).
#[derive(Debug)]
pub struct Start {
    pub cwd: Option<PathBuf>,
    pub backend: provider::Backend,
    pub model: Option<String>,
}

/// A session let go of to pop out into a window of its own, and the folder it works in.
#[derive(Debug)]
struct PoppingOut {
    session: SessionId,
    folder: PathBuf,
}

/// What the daemon told the window, and what the window's own desktop offers.
#[derive(Debug)]
pub struct Desktop {
    /// Other programs' windows can be found from this window.
    finds_windows: bool,
    /// In logical pixels.
    text_size: f32,
    /// The programs on PATH when the window connected.
    backends: Vec<provider::Backend>,
    reached: Reached,
    /// The editors on this window's PATH; none where the window can't start programs.
    editors: Vec<editor::Found>,
    /// The speech engines on this window's PATH; none where the window can't start programs.
    tts_engines: Vec<tts::Found>,
    /// The speech-to-text engines on this window's PATH; none where the window can't start
    /// programs.
    stt_engines: Vec<stt::Found>,
    /// The microphone audio recorder on this window's PATH, if any.
    stt_recorder: Option<stt::FoundRecorder>,
    /// This machine's own name (hostname), shown on the Machines page and top bar.
    local_name: String,
    /// Whether this window can switch to another wartend or pair with one.
    can_switch: bool,
}

/// Speech engines and microphone recorder found on the window's PATH.
#[derive(Debug, Default)]
pub struct SpeechTools {
    pub tts: Vec<tts::Found>,
    pub stt: Vec<stt::Found>,
    pub recorder: Option<stt::FoundRecorder>,
}

/// The machine whose wartend a window reaches.
#[derive(Debug, Clone)]
pub enum Reached {
    /// The window's own, with Claude Code's folder where the window can read it.
    ThisMachine(Option<ClaudeHome>),
    /// Another, paired with as this name.
    Paired(MachineName),
}

/// The name a window paired with another machine's wartend as.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
    derive_more::Display,
    derive_more::From,
)]
#[serde(transparent)]
pub struct MachineName(String);

impl Desktop {
    /// Takes what the daemon told, the desktop's text size in logical pixels, whether other
    /// programs' windows can be found here, the machine reached, and the editors and speech
    /// tools it can start.
    pub fn of(
        greeting: &link::Greeting,
        text_size: f32,
        finds_windows: bool,
        reached: Reached,
        editors: Vec<editor::Found>,
        speech: SpeechTools,
    ) -> Self {
        Self {
            finds_windows,
            text_size,
            backends: greeting.backends.clone(),
            reached,
            editors,
            tts_engines: speech.tts,
            stt_engines: speech.stt,
            stt_recorder: speech.recorder,
            local_name: String::new(),
            can_switch: false,
        }
    }

    /// Sets this machine's display name and whether the window can switch between wartends.
    #[must_use]
    pub fn with_switching(mut self, local_name: String, can_switch: bool) -> Self {
        self.local_name = local_name;
        self.can_switch = can_switch;
        self
    }

    /// Returns the browser demo's, whose text has the size most desktops have.
    #[cfg(target_arch = "wasm32")]
    pub fn in_the_browser(text_size: f32) -> Self {
        Self {
            finds_windows: false,
            text_size,
            backends: vec![provider::Backend::Claude],
            reached: Reached::ThisMachine(None),
            editors: Vec::new(),
            tts_engines: Vec::new(),
            stt_engines: Vec::new(),
            stt_recorder: None,
            local_name: String::new(),
            can_switch: false,
        }
    }
}

/// Returns hosted sessions started by the session currently shown in this window.
fn child_sessions<'a>(
    hosted: &'a [Hosted],
    cwd: Option<&Path>,
    watch: Option<&Watch>,
    session_id: Option<&SessionId>,
) -> Vec<&'a Hosted> {
    let Some(cwd) = cwd else {
        return Vec::new();
    };
    let Some(id) = watch.map(|watch| &watch.session.id).or(session_id) else {
        return Vec::new();
    };
    let parent_name = MessagingName::of(id, cwd).to_string();
    hosted
        .iter()
        .filter(|item| item.parent.as_deref() == Some(parent_name.as_str()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::asks::answered;
    use super::composer::{Recalled, argument_hint, normalized, provisional_title, shell_command};
    use super::folder_trust::TrustAnswer;
    use super::*;

    use crate::agent;
    use crate::call::{self, AcpCall, AcpOption, AcpOptionKind};
    use crate::editor::Editor;
    use crate::ids::ToolUseId;
    use crate::ipc::Runs;
    use crate::present;

    /// A frontend that draws nothing and sends the test what it was shown.
    struct Recorder {
        sessions: std::sync::mpsc::Sender<present::model::Session>,
        commands: std::sync::mpsc::Sender<present::Command>,
    }

    impl Frontend for Recorder {
        fn nav(&mut self, _old: Option<&present::model::Nav>, _nav: &present::model::Nav) {}
        fn changes(
            &mut self,
            _old: Option<&present::model::Changes>,
            _changes: &present::model::Changes,
        ) {
        }
        fn session(
            &mut self,
            _old: Option<&present::model::Session>,
            session: &present::model::Session,
        ) {
            if self.sessions.send(session.clone()).is_err() {
                tracing::debug!("the test stopped listening");
            }
        }
        fn composer(
            &mut self,
            _old: Option<&present::model::Composer>,
            _composer: &present::model::Composer,
        ) {
        }
        fn sessions(
            &mut self,
            _old: Option<&present::model::Sessions>,
            _sessions: &present::model::Sessions,
        ) {
        }
        fn entries(&mut self, _change: present::EntriesChange) {}
        fn prompt(
            &mut self,
            _old: Option<&present::model::Prompt>,
            _prompt: &present::model::Prompt,
        ) {
        }
        fn peek(&mut self, _old: Option<&present::model::Peek>, _peek: &present::model::Peek) {}
        fn side(&mut self, _old: Option<&present::model::Side>, _side: &present::model::Side) {}
        fn preferences(
            &mut self,
            _old: Option<&present::model::Preferences>,
            _preferences: &present::model::Preferences,
        ) {
        }
        fn usage(&mut self, _old: Option<&present::model::Usage>, _usage: &present::model::Usage) {}
        fn transcript(
            &mut self,
            _old: Option<&present::model::Transcript>,
            _transcript: &present::model::Transcript,
        ) {
        }
        fn markdown_preview(
            &mut self,
            _old: Option<&present::model::MarkdownPreview>,
            _preview: &present::model::MarkdownPreview,
        ) {
        }
        fn machines(
            &mut self,
            _old: Option<&present::model::Machines>,
            _machines: &present::model::Machines,
        ) {
        }
        fn show_image(&mut self, _key: ImageKey, _shown: Result<&crate::decode::Pixels, String>) {}
        fn keep_images(&mut self, _shown: &HashSet<ImageKey>) {}
        fn command(&mut self, command: present::Command) {
            if self.commands.send(command).is_err() {
                tracing::debug!("the test stopped listening");
            }
        }
        fn draft(&self) -> String {
            String::new()
        }
    }

    /// An app as a window has it, in a folder trusted nowhere, and what it shows and sends the
    /// daemon, as the test reads them.
    struct Driven {
        app: App<Recorder>,
        sessions: std::sync::mpsc::Receiver<present::model::Session>,
        commands: std::sync::mpsc::Receiver<present::Command>,
        sent: Receiver<ToDaemon>,
        cwd: PathBuf,
    }

    impl Driven {
        fn new() -> Self {
            let (shown_sessions, sessions) = std::sync::mpsc::channel();
            let (shown_commands, commands) = std::sync::mpsc::channel();
            let (link, sent) = async_channel::bounded(link::QUEUE);
            let (events, _unread) = async_channel::unbounded();
            let cwd = PathBuf::from("/nowhere/warte-app-test");
            let app = App::new(
                Recorder {
                    sessions: shown_sessions,
                    commands: shown_commands,
                },
                events,
                link,
                Desktop {
                    finds_windows: false,
                    text_size: 14.0,
                    backends: vec![provider::Backend::Claude],
                    reached: Reached::ThisMachine(None),
                    editors: Vec::new(),
                    tts_engines: Vec::new(),
                    stt_engines: Vec::new(),
                    stt_recorder: None,
                    local_name: String::new(),
                    can_switch: false,
                },
                Ok(Settings::default()),
                Start {
                    cwd: Some(cwd.clone()),
                    backend: provider::Backend::Claude,
                    model: None,
                },
            );
            Self {
                app,
                sessions,
                commands,
                sent,
                cwd,
            }
        }

        /// Takes `event` as the event loop does, and draws.
        fn take(&mut self, event: Event) {
            let flow = self.app.handle(event);
            assert!(flow.is_continue(), "the app quit");
            self.app.render();
        }

        /// What the app sent the daemon since last asked.
        fn sent(&self) -> Vec<ToDaemon> {
            std::iter::from_fn(|| self.sent.try_recv().ok()).collect()
        }

        /// The session as it was last shown.
        fn session(&self) -> present::model::Session {
            self.sessions
                .try_iter()
                .last()
                .expect("the session was shown")
        }

        /// What the window was told to do since last asked.
        fn commands(&self) -> Vec<present::Command> {
            self.commands.try_iter().collect()
        }
    }

    #[test]
    fn a_folder_is_trusted_before_its_session_starts() {
        let mut driven = Driven::new();
        driven.app.begin(Vec::new(), Vec::new(), None, None, None);
        let sent = driven.sent();
        let check = sent
            .iter()
            .find_map(|message| {
                if let ToDaemon::Act {
                    request,
                    act: Act::CheckTrust { folder },
                } = message
                    && *folder == driven.cwd
                {
                    Some(*request)
                } else {
                    None
                }
            })
            .expect("the daemon is asked about the folder");
        assert!(
            !sent
                .iter()
                .any(|message| matches!(message, ToDaemon::Start { .. })),
            "nothing starts before the folder is trusted"
        );
        driven.take(Event::Trusted {
            request: check,
            trust: crate::ipc::FolderTrust::Untrusted(vec![Runs::Hook {
                event: "SessionStart".to_owned(),
                matcher: String::new(),
                action: crate::ipc::HookAction::Command("./setup.sh".to_owned()),
            }]),
        });
        let asking = driven.session();
        assert!(asking.needs_trust);
        assert_eq!(asking.trust_runs, ["Hook on SessionStart: ./setup.sh"]);
        assert!(driven.sent().is_empty(), "still nothing starts");
        driven.take(Event::Action(Action::TrustFolder));
        let sent = driven.sent();
        assert!(sent.iter().any(|message| matches!(
            message,
            ToDaemon::Local(Local::ChangeSettings(settings::Change::Trust(folder)))
                if *folder == driven.cwd
        )));
        // As the card says, for Claude Code too.
        assert!(sent.iter().any(|message| matches!(
            message,
            ToDaemon::Local(Local::Act { act: LocalAct::TrustForClaudeCode { folder }, .. })
                if *folder == driven.cwd
        )));
        assert!(
            sent.iter()
                .any(|message| matches!(message, ToDaemon::Start { .. }))
        );
        assert!(!driven.session().needs_trust);
        assert!(driven.commands().contains(&present::Command::FocusComposer));
    }

    #[test]
    fn a_window_on_a_paired_machine_is_not_asked_to_trust_a_folder_for_claude_code() {
        let mut driven = Driven::new();
        driven.app.reached = Reached::Paired(MachineName::from("desktop".to_owned()));
        driven
            .app
            .settings
            .apply(settings::Change::Trust(driven.cwd.clone()));
        driven.app.begin(Vec::new(), Vec::new(), None, None, None);
        let sent = driven.sent();
        assert!(!sent.iter().any(|message| matches!(
            message,
            ToDaemon::Act {
                act: Act::CheckClaudeTrust { .. },
                ..
            }
        )));
        assert!(
            sent.iter()
                .any(|message| matches!(message, ToDaemon::Start { .. }))
        );
        assert!(!driven.session().asks_claude_trust);
    }

    #[test]
    fn a_folder_trusted_before_is_asked_about_once_for_claude_code() {
        let mut driven = Driven::new();
        driven
            .app
            .settings
            .apply(settings::Change::Trust(driven.cwd.clone()));
        driven.app.begin(Vec::new(), Vec::new(), None, None, None);
        let sent = driven.sent();
        let check = sent
            .iter()
            .find_map(|message| {
                if let ToDaemon::Act {
                    request,
                    act: Act::CheckClaudeTrust { folder },
                } = message
                    && *folder == driven.cwd
                {
                    Some(*request)
                } else {
                    None
                }
            })
            .expect("the daemon is asked whether Claude Code trusts it");
        assert!(
            !sent.iter().any(|message| matches!(
                message,
                ToDaemon::Local(Local::Act {
                    act: LocalAct::TrustForClaudeCode { .. },
                    ..
                })
            )),
            "nothing is recorded unasked"
        );
        driven.take(Event::ClaudeTrustRead {
            request: check,
            trusted: Ok(false),
        });
        assert!(driven.session().asks_claude_trust);

        driven.take(Event::Action(Action::NotForClaudeCode));
        assert!(!driven.session().asks_claude_trust);
        assert!(driven.sent().iter().any(|message| matches!(
            message,
            ToDaemon::Local(Local::ChangeSettings(settings::Change::NotForClaudeCode(folder)))
                if *folder == driven.cwd
        )));
        assert!(
            driven
                .app
                .settings
                .not_for_claude_code
                .contains(&driven.cwd)
        );
    }

    /// A session started in a folder trusted here, with the generation its process runs as.
    fn started() -> (Driven, Generation) {
        let (driven, generation, _sent) = started_saying();
        (driven, generation)
    }

    /// A session started as [`started`], with what the app sent the daemon to start it.
    fn started_saying() -> (Driven, Generation, Vec<ToDaemon>) {
        let mut driven = Driven::new();
        driven
            .app
            .settings
            .apply(settings::Change::Trust(driven.cwd.clone()));
        driven.app.begin(Vec::new(), Vec::new(), None, None, None);
        let sent = driven.sent();
        let generation = sent
            .iter()
            .find_map(|message| {
                if let ToDaemon::Start { key, .. } = message {
                    Some(*key)
                } else {
                    None
                }
            })
            .expect("the session starts");
        driven.take(Event::Agent {
            generation,
            output: Output::Started {
                pid: 7,
                turns: crate::turns::Turns::default(),
            },
        });
        (driven, generation, sent)
    }

    fn commands_in(sent: &[ToDaemon]) -> Vec<agent::Command> {
        let mut commands = Vec::new();
        let mut line = String::new();
        for message in sent {
            if let ToDaemon::Command { text, last, .. } = message {
                line.push_str(text);
                if *last {
                    commands.push(serde_json::from_str(&line).expect("a command"));
                    line.clear();
                }
            }
        }
        commands
    }

    fn claude_says(driven: &mut Driven, generation: Generation, line: &str) {
        driven.take(Event::Agent {
            generation,
            output: crate::claude::output_of_line(line.to_owned()),
        });
    }

    fn limited(
        driven: &mut Driven,
        generation: Generation,
        reset: jiff::Timestamp,
    ) -> Vec<ToDaemon> {
        driven.take(Event::Action(Action::Send("Count the lines".to_owned())));
        driven.sent();
        claude_says(
            driven,
            generation,
            r#"{"type":"assistant","message":{"id":"m1","type":"message","role":"assistant","model":"<synthetic>","content":[{"type":"text","text":"You've hit your 5-hour limit"}],"stop_reason":"stop_sequence","usage":{"input_tokens":0,"output_tokens":0}},"parent_tool_use_id":null,"session_id":"s","uuid":"u1","error":"rate_limit"}"#,
        );
        claude_says(
            driven,
            generation,
            r#"{"type":"result","subtype":"success","is_error":true,"duration_ms":1,"duration_api_ms":0,"num_turns":1,"result":"You've hit your 5-hour limit","session_id":"s","total_cost_usd":0,"usage":{"input_tokens":0,"output_tokens":0},"uuid":"u2"}"#,
        );
        let asked = commands_in(&driven.sent())
            .into_iter()
            .find_map(|command| {
                if let agent::Command::ControlRequest {
                    request_id,
                    request: wire::ControlRequest::GetUsage,
                } = command
                {
                    Some(request_id)
                } else {
                    None
                }
            })
            .expect("asked when the limit resets");
        let answer = serde_json::json!({"type": "control_response", "response": {
        "subtype": "success", "request_id": asked, "response": {"rate_limits": {"limits": [
            {"kind": "session", "percent": 100.0, "resets_at": reset.to_string(), "scope": null},
        ]}}}});
        claude_says(driven, generation, &answer.to_string());
        driven.sent()
    }

    #[test]
    fn a_limited_turn_goes_on_by_the_daemons_wake() {
        let (mut driven, generation) = started();
        let reset = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(60 * 60);
        let sent = limited(&mut driven, generation, reset);
        let wake = sent
            .iter()
            .find_map(|message| {
                if let ToDaemon::Wake {
                    key,
                    wake: Some(wake),
                } = message
                    && *key == generation
                {
                    Some(wake.clone())
                } else {
                    None
                }
            })
            .expect("the daemon is to wake the session");
        let at = reset + jiff::SignedDuration::from_secs(30);
        assert_eq!(limits::timestamp(wake.at), at, "a moment after the reset");
        assert_eq!(wake.why, ipc::WakeReason::UsageLimit);
        let Ok(agent::Command::Prompt {
            id: prompt, text, ..
        }) = serde_json::from_str(&wake.line)
        else {
            panic!("a wake's line is a prompt: {}", wake.line);
        };
        assert!(text.contains("usage limit has reset"), "{text}");
        assert_eq!(driven.app.column.status.limit_wait, LimitWait::Until(at));
        driven.app.open_start();
        assert!(
            !driven
                .sent()
                .iter()
                .any(|message| matches!(message, ToDaemon::Wake { .. })),
            "leaving doesn't take the wake back"
        );
        let hosted = Hosted {
            id: ipc::HostedId::default().next(),
            session: SessionId::try_from("8e1c72c8-83ea-4639-a986-1ad80b839271".to_owned())
                .expect("a session id"),
            cwd: driven.cwd.clone(),
            backend: provider::Backend::Claude,
            sign_in: provider::SignInWith::Account,
            attached: false,
            state: ipc::HostedState::Idle,
            doing: String::new(),
            parent: None,
            steps: 0,
        };
        driven.app.attach(&hosted);
        let generation = driven
            .app
            .column
            .process
            .as_ref()
            .map(Agent::key)
            .expect("a process runs");
        for output in [
            Output::Started {
                pid: 7,
                turns: crate::turns::Turns::default(),
            },
            Output::Waking {
                at: wake.at,
                why: wake.why,
            },
        ] {
            driven.take(Event::Agent { generation, output });
        }
        assert_eq!(driven.app.column.status.limit_wait, LimitWait::Until(at));
        assert!(driven.session().busy, "shown as waiting");
        driven.take(Event::Agent {
            generation,
            output: Output::Woke {
                why: wake.why,
                prompt,
            },
        });
        assert_eq!(driven.app.column.status.limit_wait, LimitWait::Idle);
        assert_eq!(
            driven.app.column.status.turns.count(),
            1,
            "the wake's prompt started a turn"
        );
        assert!(
            driven
                .app
                .column
                .chat
                .entries
                .iter()
                .any(|entry| entry.copy_text().contains("Limit reset")),
        );
    }

    #[test]
    fn stopping_the_wait_takes_the_wake_back() {
        let (mut driven, generation) = started();
        let reset = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(60 * 60);
        limited(&mut driven, generation, reset);
        driven.take(Event::Action(Action::Interrupt));
        assert!(driven.sent().iter().any(|message| matches!(
            message,
            ToDaemon::Wake { key, wake: None } if *key == generation
        )));
        assert_eq!(driven.app.column.status.limit_wait, LimitWait::Idle);
    }

    #[test]
    fn a_turn_whose_result_cant_be_read_ends() {
        let (mut driven, generation) = started();
        driven.take(Event::Action(Action::Send("Count the lines".to_owned())));
        assert!(driven.session().busy, "the turn is under way");
        let error = serde_json::from_str::<wire::TurnResult>("{")
            .expect_err("a line cut short doesn't parse");
        driven.take(Event::Agent {
            generation,
            output: Output::Unreadable {
                lost: agent::Lost::Result,
                error: error.to_string(),
            },
        });
        assert!(!driven.session().busy, "the turn has ended");
        assert!(
            driven
                .app
                .column
                .chat
                .entries
                .iter()
                .any(|entry| entry.copy_text().contains("can't read")),
            "the conversation says why"
        );
    }

    /// The control requests the app sent its process since last asked, as JSON, with their ids.
    fn control_requests(driven: &Driven) -> Vec<(RequestId, serde_json::Value)> {
        requests_in(driven.sent())
    }

    /// The control requests among `sent`, as JSON, with their ids.
    fn requests_in(sent: Vec<ToDaemon>) -> Vec<(RequestId, serde_json::Value)> {
        sent.into_iter()
            .filter_map(|message| {
                let ToDaemon::Command { text, .. } = message else {
                    return None;
                };
                match serde_json::from_str(&text) {
                    Ok(agent::Command::ControlRequest {
                        request_id,
                        request,
                    }) => Some((
                        request_id,
                        serde_json::to_value(request).expect("a request"),
                    )),
                    Ok(_) | Err(_) => None,
                }
            })
            .collect()
    }

    /// Answers the request sent as `asked` with `response`.
    fn answer(
        driven: &mut Driven,
        generation: Generation,
        asked: &[(RequestId, serde_json::Value)],
        subtype: &str,
        response: serde_json::Value,
    ) {
        let Some((request_id, _)) = asked
            .iter()
            .find(|(_, request)| request["subtype"] == subtype)
        else {
            panic!("no {subtype} was asked: {asked:?}");
        };
        let request_id = request_id.clone();
        driven.take(Event::Agent {
            generation,
            output: Output::Event(agent::Event::ControlAnswered(
                wire::ControlResponse::Success {
                    request_id,
                    response,
                },
            )),
        });
    }

    fn effort_titles(driven: &Driven) -> Vec<String> {
        driven
            .session()
            .efforts
            .iter()
            .map(|item| item.title.to_string())
            .collect()
    }

    // Claude Code 2.1.329 took this request behind a pipe, and wrote the name to the transcript
    // as `custom-title` and `agent-name`.
    #[test]
    fn a_session_is_named_through_its_process() {
        let (mut driven, generation) = started();
        let id = SessionId::new_random();
        driven.take(Event::Agent {
            generation,
            output: Output::Event(agent::Event::System(wire::System::Init {
                session_id: id.clone(),
                model: "claude-opus-5-5".to_owned(),
                permission_mode: Mode::Known(PermissionMode::Default),
                cwd: driven.cwd.clone(),
            })),
        });
        assert!(driven.session().can_rename);
        driven.sent();

        driven.take(Event::Action(Action::Send("/rename".to_owned())));
        assert!(driven.commands().contains(&present::Command::AskRename));
        assert_eq!(control_requests(&driven), [], "nothing named yet");

        driven.take(Event::Action(Action::Send(
            "/rename  SP-2727 thumbprint pinning ".to_owned(),
        )));
        let asked = control_requests(&driven);
        assert_eq!(
            asked.iter().map(|(_, request)| request).collect::<Vec<_>>(),
            [&serde_json::json!({
                "subtype": "rename_session",
                "title": "SP-2727 thumbprint pinning",
                "source": "host",
                "session_id": id.to_string(),
            })]
        );
        answer(
            &mut driven,
            generation,
            &asked,
            "rename_session",
            serde_json::Value::Null,
        );
        assert_eq!(driven.session().title, "SP-2727 thumbprint pinning");
    }

    #[test]
    fn the_window_asks_for_attention_once_for_each_request_and_answer() {
        let (mut driven, generation) = started();
        let attention = |commands: Vec<present::Command>| {
            commands
                .iter()
                .filter(|command| **command == present::Command::RequestAttention)
                .count()
        };
        driven.commands();
        let asks = |id: &str| Event::Agent {
            generation,
            output: Output::Event(agent::Event::ControlRequest {
                request_id: RequestId::try_from(id.to_owned()).expect("a request id"),
                request: wire::IncomingRequest::CanUseTool {
                    tool_name: ToolName::Bash,
                    input: serde_json::json!({ "command": "cargo test" }),
                    permission_suggestions: Vec::new(),
                    description: String::new(),
                    tool_use_id: None,
                    suppress_always_allow_rule: false,
                },
            }),
        };
        driven.take(asks("req-1"));
        assert_eq!(attention(driven.commands()), 1, "a request waits on you");
        driven.take(Event::Action(Action::DraftEdited("thinking".to_owned())));
        assert_eq!(attention(driven.commands()), 0, "the same request, once");
        driven.take(Event::Action(Action::Allow(
            RequestId::try_from("req-1".to_owned()).expect("a request id"),
        )));
        assert_eq!(attention(driven.commands()), 0, "nothing waits");
        driven.take(asks("req-2"));
        assert_eq!(attention(driven.commands()), 1, "another request");

        let result: wire::TurnResult = serde_json::from_value(serde_json::json!({
            "subtype": "success",
            "is_error": false,
            "duration_ms": 1200,
            "num_turns": 1,
            "result": "Done.",
            "session_id": SessionId::new_random(),
            "total_cost_usd": 0.01,
            "usage": {"input_tokens": 10, "output_tokens": 5},
            "modelUsage": {"claude-opus-5-5": {"inputTokens": 10, "outputTokens": 5}}
        }))
        .expect("a turn's result");
        driven.take(Event::Agent {
            generation,
            output: Output::Event(agent::Event::Result(result)),
        });
        assert_eq!(attention(driven.commands()), 1, "the answer waits on you");
    }

    // The requests and answers are Claude Code 2.1.329's, as it took and gave them behind a
    // pipe: `get_settings` tells `applied.effort`, `apply_flag_settings` takes `effortLevel`.
    #[test]
    fn an_effort_picked_while_no_process_runs_goes_to_the_next() {
        let (mut driven, generation, sent) = started_saying();
        let asked = requests_in(sent);
        answer(
            &mut driven,
            generation,
            &asked,
            "initialize",
            serde_json::json!({
                "models": [
                    {"value": "default", "displayName": "Default (recommended)",
                     "resolvedModel": "claude-opus-5-5",
                     "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"]}
                ]
            }),
        );
        answer(
            &mut driven,
            generation,
            &asked,
            "get_settings",
            serde_json::json!({"applied": {"model": "claude-opus-5-5", "effort": "high"}}),
        );
        driven.take(Event::Agent {
            generation,
            output: Output::Ended(Some(0)),
        });
        driven.sent();

        driven.take(Event::Action(Action::ChooseEffort(4)));
        assert_eq!(control_requests(&driven), [], "no process to ask");

        driven.take(Event::Action(Action::Send("Count the lines".to_owned())));
        let asked = control_requests(&driven);
        assert!(
            asked.iter().any(|(_, request)| *request
                == serde_json::json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": "max"}})),
            "{asked:?}"
        );
    }

    #[test]
    fn effort_is_picked_among_the_models_levels() {
        let (mut driven, generation, sent) = started_saying();
        let asked = requests_in(sent);
        assert!(
            asked
                .iter()
                .any(|(_, request)| *request == serde_json::json!({"subtype": "get_settings"})),
            "the new process is asked its effort: {asked:?}"
        );
        // Behind a pipe the model is named by `init` only as the first turn starts: until
        // then the settings tell it.
        answer(
            &mut driven,
            generation,
            &asked,
            "initialize",
            serde_json::json!({
                "models": [
                    {"value": "default", "displayName": "Default (recommended)",
                     "resolvedModel": "claude-opus-5-5",
                     "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"]},
                    {"value": "claude-haiku-4-5-20251001", "displayName": "Haiku 4.5"}
                ]
            }),
        );
        assert_eq!(
            effort_titles(&driven),
            Vec::<String>::new(),
            "no menu before the process says which level is in force"
        );
        answer(
            &mut driven,
            generation,
            &asked,
            "get_settings",
            serde_json::json!({"applied": {"model": "claude-opus-5-5", "effort": "high"}}),
        );
        assert_eq!(
            effort_titles(&driven),
            ["Low", "Medium", "High", "Extra high", "Max"]
        );
        assert!(
            driven
                .commands()
                .contains(&present::Command::EffortIndex(2))
        );

        driven.sent();
        driven.take(Event::Action(Action::Send("/effort".to_owned())));
        assert!(
            driven
                .commands()
                .contains(&present::Command::OpenMenu(present::Menu::Effort))
        );
        let sent = driven.sent();
        assert!(
            !sent
                .iter()
                .any(|message| matches!(message, ToDaemon::Command { .. })),
            "nothing goes to the process: {sent:?}"
        );

        driven.take(Event::Action(Action::ChooseEffort(0)));
        let asked = control_requests(&driven);
        assert_eq!(
            asked.iter().map(|(_, request)| request).collect::<Vec<_>>(),
            [
                &serde_json::json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": "low"}})
            ]
        );
        answer(
            &mut driven,
            generation,
            &asked,
            "apply_flag_settings",
            serde_json::Value::Null,
        );
        assert!(
            driven
                .commands()
                .contains(&present::Command::EffortIndex(0))
        );

        driven.take(Event::Action(Action::Send("/effort MAX".to_owned())));
        assert_eq!(
            control_requests(&driven)
                .iter()
                .map(|(_, request)| request)
                .collect::<Vec<_>>(),
            [
                &serde_json::json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": "max"}})
            ],
            "a level the menu offers is set as the menu sets it"
        );

        // A model without effort: the menu goes once the process says none is in force.
        driven.take(Event::Action(Action::ChooseModel(1)));
        let asked = control_requests(&driven);
        answer(
            &mut driven,
            generation,
            &asked,
            "set_model",
            serde_json::Value::Null,
        );
        let asked = control_requests(&driven);
        answer(
            &mut driven,
            generation,
            &asked,
            "get_settings",
            serde_json::json!({"applied": {"model": "claude-haiku-4-5-20251001"}}),
        );
        assert_eq!(effort_titles(&driven), Vec::<String>::new());
    }

    #[test]
    fn a_session_you_send_in_stays_open_until_you_close_it() {
        let (mut driven, generation) = started();
        let changed = |sent: Vec<ToDaemon>| -> Vec<settings::Change> {
            sent.into_iter()
                .filter_map(|message| {
                    if let ToDaemon::Local(Local::ChangeSettings(change)) = message {
                        Some(change)
                    } else {
                        None
                    }
                })
                .collect()
        };
        let id = SessionId::new_random();
        let init = |cwd: &PathBuf| Event::Agent {
            generation,
            output: Output::Event(agent::Event::System(wire::System::Init {
                session_id: id.clone(),
                model: "claude-opus-5-5".to_owned(),
                permission_mode: Mode::Known(PermissionMode::Default),
                cwd: cwd.clone(),
            })),
        };
        driven.sent();

        driven.take(Event::Action(Action::Send("Count the lines".to_owned())));
        assert_eq!(changed(driven.sent()), [], "a new session has no id yet");
        driven.take(init(&driven.cwd.clone()));
        let open = settings::OpenSession {
            session: id.clone(),
            folder: driven.cwd.clone(),
            backend: provider::Backend::Claude,
        };
        assert_eq!(
            changed(driven.sent()),
            [settings::Change::KeepOpen(open.clone())]
        );

        driven.take(Event::Action(Action::Send("And the words".to_owned())));
        driven.take(init(&driven.cwd.clone()));
        assert_eq!(changed(driven.sent()), [], "kept once");
        assert_eq!(driven.app.settings.open_sessions, [open]);

        // Left for the start page, it runs on in the daemon, which no window shows it in.
        driven.take(Event::Action(Action::OpenStart));
        let hosted = Hosted {
            id: ipc::HostedId::default().next(),
            session: id.clone(),
            cwd: driven.cwd.clone(),
            backend: provider::Backend::Claude,
            sign_in: provider::SignInWith::Account,
            attached: false,
            parent: None,
            doing: String::new(),
            steps: 0,
            state: ipc::HostedState::Idle,
        };
        driven.take(Event::Hosted(vec![hosted.clone()]));
        driven.sent();

        driven.take(Event::Action(Action::CloseSession(id.clone())));
        let sent = driven.sent();
        assert!(
            sent.iter().any(
                |message| matches!(message, ToDaemon::EndHosted { hosted: ended } if *ended == hosted.id)
            ),
            "{sent:?}"
        );
        assert_eq!(changed(sent), [settings::Change::Close(id)]);
        assert_eq!(driven.app.settings.open_sessions, []);
    }

    #[test]
    fn a_session_pops_out_once_no_window_shows_it() {
        let (mut driven, generation) = started();
        let id = SessionId::new_random();
        driven.take(Event::Agent {
            generation,
            output: Output::Event(agent::Event::System(wire::System::Init {
                session_id: id.clone(),
                model: "claude-opus-5-5".to_owned(),
                permission_mode: Mode::Known(PermissionMode::Default),
                cwd: driven.cwd.clone(),
            })),
        });
        let (session, cwd) = (id.clone(), driven.cwd.clone());
        let hosted = |attached: bool| Hosted {
            id: ipc::HostedId::default().next(),
            session: session.clone(),
            cwd: cwd.clone(),
            backend: provider::Backend::Claude,
            sign_in: provider::SignInWith::Account,
            attached,
            parent: None,
            doing: String::new(),
            steps: 0,
            state: ipc::HostedState::Idle,
        };
        let popped = |commands: Vec<present::Command>| -> Vec<present::Command> {
            commands
                .into_iter()
                .filter(|command| matches!(command, present::Command::PopOut { .. }))
                .collect()
        };
        driven.take(Event::Hosted(vec![hosted(true)]));
        driven.sent();
        driven.commands();

        // Opened only to read, it would end as it is left: it is let go of all the same.
        driven.take(Event::Action(Action::PopOut));
        let sent = driven.sent();
        assert!(
            sent.iter()
                .any(|message| matches!(message, ToDaemon::Detach { key } if *key == generation)),
            "{sent:?}"
        );
        assert!(
            !sent
                .iter()
                .any(|message| matches!(message, ToDaemon::End { .. })),
            "{sent:?}"
        );
        assert!(matches!(&driven.app.location, Location::Project(folder) if *folder == driven.cwd));
        assert_eq!(
            popped(driven.commands()),
            [],
            "the daemon shows it here still"
        );

        driven.take(Event::Hosted(vec![hosted(true)]));
        assert_eq!(popped(driven.commands()), []);
        driven.take(Event::Hosted(vec![hosted(false)]));
        assert_eq!(
            popped(driven.commands()),
            [present::Command::PopOut {
                folder: driven.cwd.clone(),
                session: id,
            }]
        );
        driven.take(Event::Hosted(vec![hosted(false)]));
        assert_eq!(popped(driven.commands()), [], "once");
    }

    #[test]
    fn two_sessions_popped_out_each_get_their_window() {
        let (mut driven, first_generation) = started();
        let cwd = driven.cwd.clone();
        let hosted = |session: &SessionId, attached: bool| Hosted {
            id: ipc::HostedId::default().next(),
            session: session.clone(),
            cwd: cwd.clone(),
            backend: provider::Backend::Claude,
            sign_in: provider::SignInWith::Account,
            attached,
            parent: None,
            doing: String::new(),
            steps: 0,
            state: ipc::HostedState::Idle,
        };
        let popped = |commands: Vec<present::Command>| -> Vec<SessionId> {
            commands
                .into_iter()
                .filter_map(|command| {
                    if let present::Command::PopOut { session, .. } = command {
                        Some(session)
                    } else {
                        None
                    }
                })
                .collect()
        };
        let init = |generation: Generation, session: &SessionId, cwd: &PathBuf| Event::Agent {
            generation,
            output: Output::Event(agent::Event::System(wire::System::Init {
                session_id: session.clone(),
                model: "claude-opus-5-5".to_owned(),
                permission_mode: Mode::Known(PermissionMode::Default),
                cwd: cwd.clone(),
            })),
        };
        let first = SessionId::new_random();
        driven.take(init(first_generation, &first, &cwd));
        driven.take(Event::Action(Action::PopOut));

        driven.take(Event::Action(Action::NewSession(
            provider::Backend::Claude,
            provider::SignInWith::Account,
        )));
        let second_generation = driven
            .sent()
            .iter()
            .find_map(|message| {
                if let ToDaemon::Start { key, .. } = message {
                    Some(*key)
                } else {
                    None
                }
            })
            .expect("the second session starts");
        let second = SessionId::new_random();
        driven.take(init(second_generation, &second, &cwd));
        driven.take(Event::Action(Action::PopOut));
        driven.commands();

        driven.take(Event::Hosted(vec![
            hosted(&first, false),
            hosted(&second, true),
        ]));
        assert_eq!(popped(driven.commands()), std::slice::from_ref(&first));
        driven.take(Event::Hosted(vec![
            hosted(&first, false),
            hosted(&second, false),
        ]));
        assert_eq!(popped(driven.commands()), [second]);
    }

    #[test]
    fn an_agents_request_is_answered_with_its_choices() {
        let (mut driven, generation) = started();
        driven.take(Event::Action(Action::Send("Count the lines".to_owned())));
        driven.sent();
        let option = |id: &str, kind| AcpOption {
            id: call::OptionId::from(id.to_owned()),
            name: id.to_owned(),
            kind,
        };
        let mut ask = |request: &str| {
            driven.take(Event::Agent {
                generation,
                output: Output::Event(agent::Event::PermissionAsked {
                    request_id: RequestId::try_from(request.to_owned()).expect("request id"),
                    tool_use_id: ToolUseId::from(format!("call-{request}")),
                    call: AcpCall {
                        title: "wc -l notes.txt".to_owned(),
                        kind: Some(call::AcpKind::Execute),
                        locations: Vec::new(),
                        diffs: Vec::new(),
                        input: None,
                        status: call::AcpStatus::Pending,
                        output: None,
                    },
                    options: vec![
                        option("once", AcpOptionKind::AllowOnce),
                        option("always", AcpOptionKind::AllowAlways),
                        option("reject", AcpOptionKind::RejectOnce),
                    ],
                }),
            });
        };
        ask("p1");
        ask("p2");
        ask("p3");
        let mut answer = |action| {
            driven.take(Event::Action(action));
            driven
                .sent()
                .into_iter()
                .filter_map(|message| {
                    if let ToDaemon::Command { text, .. } = message {
                        Some(serde_json::from_str::<agent::Command>(&text).expect("a command"))
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
        };
        let chosen = |commands: &[agent::Command]| match commands.first() {
            Some(agent::Command::Choose { option, .. }) => option.as_str().to_owned(),
            other => panic!("a choice, not {other:?}"),
        };
        assert_eq!(
            chosen(&answer(Action::Allow(
                RequestId::try_from("p1".to_owned()).expect("request id")
            ))),
            "once"
        );
        assert_eq!(
            chosen(&answer(Action::AllowAlways(
                RequestId::try_from("p2".to_owned()).expect("request id")
            ))),
            "always"
        );
        let denied = answer(Action::Deny {
            request: RequestId::try_from("p3".to_owned()).expect("request id"),
            feedback: String::new(),
        });
        assert_eq!(chosen(&denied), "reject");
        assert_eq!(denied.len(), 1, "the reject alone: {denied:?}");
        assert!(!driven.app.column.status.stop_asked);
    }

    #[test]
    fn no_rule_is_offered_where_claude_code_offers_none() {
        let offered = |suppress: bool| {
            let (mut driven, generation) = started();
            let line = serde_json::json!({
                "type": "control_request",
                "request_id": "p1",
                "request": {
                    "subtype": "can_use_tool",
                    "tool_name": "Bash",
                    "input": {"command": "npm test"},
                    "permission_suggestions": [{
                        "type": "addRules", "destination": "localSettings",
                        "rules": [{"toolName": "Bash", "ruleContent": "npm test:*"}],
                    }],
                    "suppress_always_allow_rule": suppress,
                },
            });
            driven.take(Event::Agent {
                generation,
                output: crate::claude::output_of_line(line.to_string()),
            });
            match driven.app.column.asks.front().map(|ask| &ask.kind) {
                Some(AskKind::Tool { suggestions, .. }) => suggestions.len(),
                other => panic!("a tool's request, not {other:?}"),
            }
        };
        assert_eq!(offered(false), 1);
        assert_eq!(offered(true), 0);
    }

    #[test]
    fn a_lost_line_leaves_the_session_running() {
        for lost in [Event::DaemonLost, Event::LineLost] {
            let (mut driven, _generation) = started();
            driven.take(Event::Action(Action::Send("Run the tests".to_owned())));
            driven.sent();
            driven.take(lost);
            let sent = driven.sent();
            assert!(
                !sent.iter().any(|message| matches!(
                    message,
                    ToDaemon::End { .. } | ToDaemon::Command { .. }
                )),
                "{sent:?}"
            );
        }
    }

    #[test]
    fn a_prompt_sent_during_a_turn_ends_with_it() {
        let (mut driven, generation) = started();
        let prompted = |driven: &mut Driven, text: &str| {
            driven.take(Event::Action(Action::Send(text.to_owned())));
            driven
                .sent()
                .into_iter()
                .find_map(|message| {
                    let ToDaemon::Command { text, .. } = message else {
                        return None;
                    };
                    match serde_json::from_str(&text) {
                        Ok(agent::Command::Prompt { id, .. }) => Some(id),
                        Ok(_) | Err(_) => None,
                    }
                })
                .expect("a prompt")
        };
        let first = prompted(&mut driven, "Run the tests");
        let folded = prompted(&mut driven, "And say when they're done");
        let told = |driven: &mut Driven, line: String| {
            driven.take(Event::Agent {
                generation,
                output: crate::claude::output_of_line(line),
            });
        };
        let lifecycle = |prompt, state: &str| {
            format!(
                r#"{{"type":"command_lifecycle","command_uuid":"{prompt}","state":"{state}","uuid":"u"}}"#
            )
        };
        // As Claude Code 2.1.329 tells a prompt it folds into the turn under way.
        told(&mut driven, lifecycle(first, "queued"));
        told(&mut driven, lifecycle(first, "started"));
        told(&mut driven, lifecycle(folded, "queued"));
        told(&mut driven, lifecycle(folded, "started"));
        told(&mut driven, lifecycle(folded, "completed"));
        told(
            &mut driven,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"Done"}"#.to_owned(),
        );
        told(&mut driven, lifecycle(first, "completed"));
        assert!(!driven.app.column.status.turns.under_way());
        assert!(!driven.session().busy, "the turn ended");
    }

    #[test]
    fn a_message_turned_down_stops_nothing() {
        let (mut driven, generation) = started();
        driven.take(Event::Action(Action::Send("Count the lines".to_owned())));
        driven.sent();
        driven.take(Event::Agent {
            generation,
            output: crate::claude::output_of_line(
                r#"{"type":"control_request","request_id":"m1","request":{"subtype":"can_use_tool","tool_name":"warte_incoming_message","input":{"from":"tidy-otter","message":"Hi"}}}"#
                    .to_owned(),
            ),
        });
        driven.take(Event::Action(Action::Deny {
            request: RequestId::try_from("m1".to_owned()).expect("request id"),
            feedback: String::new(),
        }));
        let answered: String = driven
            .sent()
            .into_iter()
            .filter_map(|message| {
                if let ToDaemon::Command { text, .. } = message {
                    Some(text)
                } else {
                    None
                }
            })
            .collect();
        let command: agent::Command = serde_json::from_str(&answered).expect("a command");
        assert!(matches!(
            command,
            agent::Command::ControlResponse {
                response: wire::Reply::Success {
                    response: wire::PermissionResult::Deny {
                        interrupt: false,
                        ..
                    },
                    ..
                }
            }
        ));
        assert!(!driven.app.column.status.stop_asked);
        assert!(driven.session().busy, "the turn goes on");
    }

    #[test]
    fn a_denial_tells_claude_what_claude_code_tells_it() {
        let (mut driven, generation) = started();
        driven.take(Event::Action(Action::Send("Plan it".to_owned())));
        driven.sent();
        let mut deny = |tool: &str, input: &str, feedback: &str| {
            driven.take(Event::Agent {
                generation,
                output: crate::claude::output_of_line(format!(
                    r#"{{"type":"control_request","request_id":"r","request":{{"subtype":"can_use_tool","tool_name":"{tool}","input":{input}}}}}"#
                )),
            });
            driven.take(Event::Action(Action::Deny {
                request: RequestId::try_from("r".to_owned()).expect("request id"),
                feedback: feedback.to_owned(),
            }));
            let sent: String = driven
                .sent()
                .into_iter()
                .filter_map(|message| {
                    if let ToDaemon::Command { text, .. } = message {
                        Some(text)
                    } else {
                        None
                    }
                })
                .collect();
            let command: agent::Command = serde_json::from_str(&sent).expect("a command");
            let agent::Command::ControlResponse {
                response:
                    wire::Reply::Success {
                        response: wire::PermissionResult::Deny { message, interrupt },
                        ..
                    },
            } = command
            else {
                panic!("a denial, not {command:?}");
            };
            (message, interrupt)
        };
        let saying = |words: &str| (format!("{}{words}", wire::DENIED_SAYING), false);
        let ls = r#"{"command":"ls"}"#;
        assert_eq!(
            deny("Bash", ls, "use rg"),
            saying("use rg"),
            "Claude carries on with what you said"
        );
        assert_eq!(
            deny("ExitPlanMode", r##"{"plan":"# Plan\n"}"##, "Smaller"),
            saying("On the plan as a whole: Smaller")
        );
        assert_eq!(
            deny("Bash", ls, ""),
            (wire::DENIED_STOP.to_owned(), true),
            "nothing said stops the turn"
        );
    }

    #[test]
    fn a_held_message_is_told() {
        let (mut driven, generation) = started();
        let said = |driven: &Driven| -> Vec<String> {
            driven
                .app
                .column
                .chat
                .entries
                .iter()
                .map(|entry| entry.copy_text().to_owned())
                .collect()
        };
        for line in [
            r#"{"type":"system","subtype":"peer_message_hold","state":"held","message_uuid":"m","lane":"socket","from":"uds:/run/user/1000/cc-socks/9.sock","from_name":"calm-heron","cause":"mode-mismatch","uuid":"u1","session_id":"s"}"#,
            r#"{"type":"system","subtype":"peer_message_hold","state":"dropped","message_uuid":"m","lane":"socket","from":"uds:/run/user/1000/cc-socks/9.sock","from_name":"calm-heron","outcome":"expired","uuid":"u2","session_id":"s"}"#,
        ] {
            driven.take(Event::Agent {
                generation,
                output: crate::claude::output_of_line(line.to_owned()),
            });
        }
        let said = said(&driven);
        assert!(
            said.iter()
                .any(|text| text.contains("holding a message from calm-heron")
                    && text.contains("bypasses permissions")),
            "{said:?}"
        );
        assert!(
            said.iter()
                .any(|text| text.contains("from calm-heron expired")),
            "{said:?}"
        );
    }

    #[test]
    fn a_compactions_summary_folds_under_its_note() {
        let (mut driven, generation) = started();
        // As Claude Code 2.1.329 sends them after `/compact`, the boundary first.
        for line in [
            r#"{"type":"system","subtype":"compact_boundary","session_id":"s","uuid":"u1","compact_metadata":{"trigger":"manual","pre_tokens":260162}}"#,
            r#"{"type":"user","message":{"role":"user","content":"This session is being continued…"},"session_id":"s","parent_tool_use_id":null,"uuid":"u2","isReplay":false,"isSynthetic":true}"#,
            r#"{"type":"user","message":{"role":"user","content":"Instructions for the model"},"session_id":"s","parent_tool_use_id":null,"uuid":"u3","isSynthetic":true}"#,
        ] {
            driven.take(Event::Agent {
                generation,
                output: crate::claude::output_of_line(line.to_owned()),
            });
        }
        let shown: Vec<_> = driven
            .app
            .column
            .chat
            .entries
            .iter()
            .map(|entry| &entry.body)
            .collect();
        assert!(
            matches!(
                shown.as_slice(),
                [crate::chat::Body::Compacted { summary, expanded: false }]
                    if summary == "This session is being continued…"
            ),
            "{shown:?}"
        );
    }

    #[test]
    fn a_pasted_key_isnt_written_out() {
        let action = Action::StoreApiKey(PastedKey::new("sk-ant-abc_DEF"));
        assert!(!format!("{action:?}").contains("abc_DEF"));
    }

    #[test]
    fn a_turn_a_message_started_counts_as_under_way() {
        let mut status = Status::default();
        assert!(!status.in_turn());
        status.doing = Doing::Thinking;
        assert!(
            status.in_turn(),
            "working on a turn the window didn't prompt"
        );
        status.doing = Doing::Nothing;
        status.turns.sent(crate::ids::PromptId::new_random());
        assert!(status.in_turn(), "a turn the window prompted");
    }

    #[test]
    fn each_program_keeps_its_own_plans_limits() {
        use provider::{Backend, SignInWith};
        let used = LimitUse {
            used: 0.9,
            resets_at: None,
        };
        let five_hours = |panel: &UsagePanel, backend| {
            panel
                .plan_limits(backend, SignInWith::Account)
                .and_then(|limits| limits.five_hour)
        };
        let mut panel = UsagePanel::default();
        if let Some(limits) = panel.limits_mut(Backend::Claude) {
            limits.five_hour = Some(used);
        }
        assert!(five_hours(&panel, Backend::Claude).is_some());
        assert!(
            panel
                .plan_limits(Backend::Claude, SignInWith::ApiKey)
                .is_none(),
            "an API key pays for the session, not the plan"
        );
        assert!(
            five_hours(&panel, Backend::Agy).is_none(),
            "Claude Code's limits aren't agy's"
        );
        if let Some(limits) = panel.limits_mut(Backend::Agy) {
            limits.five_hour = Some(used);
        }
        assert!(five_hours(&panel, Backend::Agy).is_some());
        assert!(
            panel
                .plan_limits(Backend::Opencode, SignInWith::Account)
                .is_none()
        );
        assert!(panel.limits_mut(Backend::Opencode).is_none());
    }

    #[test]
    fn a_session_opened_keeps_nothing_of_the_one_before_but_the_windows() {
        let (mut driven, _generation) = started();
        let before = &mut driven.app.column;
        before.status.model_choice = Some(ModelChoice {
            backend: provider::Backend::Claude,
            model: "sonnet".to_owned(),
        });
        before.status.sign_in = SignIn::Refused { failed: None };
        before.status.context_tokens = 50_000;
        before.status.commands = vec![wire::CommandInfo {
            name: "review".into(),
            description: String::new(),
            argument_hint: String::new(),
        }];
        before.open_runs.insert(3);
        before.shell_rows.push("ls".to_owned());
        before.turn_refusal = Some(Refusal::UsageLimit);

        driven
            .app
            .new_session(provider::Backend::Claude, provider::SignInWith::Account);

        let after = &driven.app.column;
        assert_eq!(after.status.context_tokens, 0);
        assert!(
            after.status.commands.is_empty(),
            "the new process says its own"
        );
        assert!(after.open_runs.is_empty());
        assert!(after.shell_rows.is_empty());
        assert!(after.turn_refusal.is_none());
        assert_eq!(after.status.chosen_model(), Some("sonnet"));
        assert_eq!(after.status.sign_in, SignIn::Refused { failed: None });
    }

    #[test]
    fn a_model_is_kept_for_the_program_it_was_picked_for() {
        let mut status = Status {
            backend: provider::Backend::Claude,
            model_choice: Some(ModelChoice {
                backend: provider::Backend::Claude,
                model: "sonnet".to_owned(),
            }),
            ..Status::default()
        };
        assert_eq!(status.chosen_model(), Some("sonnet"));
        status.backend = provider::Backend::Agy;
        assert_eq!(status.chosen_model(), None);
        status.backend = provider::Backend::Claude;
        assert_eq!(status.chosen_model(), Some("sonnet"));
    }

    #[test]
    fn a_mode_is_asked_for_in_its_programs_terms() {
        let initialized: wire::Initialized = serde_json::from_value(serde_json::json!({
            "models": [],
            "programModes": {
                "offered": [
                    {"id": "default", "name": "Default", "description": "Ask before acting"},
                    {"id": "accept-edits", "name": "Accept edits", "description": ""}
                ],
                "current": "default"
            }
        }))
        .expect("an agy adapter's answer");
        let program = initialized.program_modes.expect("agy's modes");
        let accept_edits = program
            .offered
            .get(1)
            .map(|mode| mode.id.clone())
            .expect("accept-edits offered");
        let mut modes = Modes::Program {
            offered: program.offered,
            current: program.current,
        };

        let agys = ChosenMode::Program(accept_edits.clone());
        assert_eq!(
            serde_json::to_value(agys.request()).expect("a request"),
            serde_json::json!({"subtype": "set_program_mode", "mode": "accept-edits"})
        );
        assert_eq!(modes.label(&agys), "Accept edits");
        modes.chose(&agys);
        modes.chose(&ChosenMode::Claude(PermissionMode::Plan));
        modes.claude_in(Mode::Known(PermissionMode::Plan));
        assert!(
            matches!(&modes, Modes::Program { current: Some(current), .. } if *current == accept_edits),
            "Claude Code's modes leave agy's as they are"
        );

        let claudes = ChosenMode::Claude(PermissionMode::AcceptEdits);
        assert_eq!(
            serde_json::to_value(claudes.request()).expect("a request"),
            serde_json::json!({"subtype": "set_permission_mode", "mode": "acceptEdits"})
        );
        let mut modes = Modes::of(provider::Backend::Claude);
        modes.chose(&agys);
        assert_eq!(
            modes,
            Modes::Claude(None),
            "agy's modes leave Claude Code's as they are"
        );
        modes.chose(&claudes);
        assert_eq!(
            modes,
            Modes::Claude(Some(Mode::Known(PermissionMode::AcceptEdits)))
        );

        let changed: wire::Message = serde_json::from_value(serde_json::json!({
            "type": "system",
            "subtype": "program_mode",
            "mode": "plan",
            "session_id": "11111111-2222-4333-8444-555555555555"
        }))
        .expect("an agy adapter's line");
        assert!(matches!(
            changed,
            wire::Message::System(wire::System::ProgramMode { mode }) if mode.to_string() == "plan"
        ));
    }

    #[test]
    fn up_and_down_step_through_the_prompts() {
        let mut recall = Recall::Writing;
        assert!(!recall.has_older(0));
        assert_eq!(recall.older(0, "half a thought"), None);
        assert_eq!(recall, Recall::Writing);
        assert_eq!(recall.newer(3), None);

        assert!(recall.has_older(3));
        assert_eq!(recall.older(3, "half a thought"), Some(2));
        assert_eq!(recall.older(3, "the newest, shown"), Some(1));
        assert_eq!(recall.older(3, "the middle, shown"), Some(0));
        assert!(!recall.has_older(3));
        assert_eq!(recall.older(3, "the oldest, shown"), None);
        assert_eq!(
            recall,
            Recall::Recalled {
                index: 0,
                draft: "half a thought".to_owned()
            },
            "Up at the oldest stays there, the draft kept"
        );

        assert_eq!(recall.newer(3), Some(Recalled::Prompt(1)));
        assert_eq!(recall.newer(3), Some(Recalled::Prompt(2)));
        assert_eq!(
            recall.newer(3),
            Some(Recalled::Draft("half a thought".to_owned()))
        );
        assert_eq!(recall, Recall::Writing);
    }

    #[test]
    fn a_refused_sign_in_asks_the_user() {
        let refused = SignIn::Refused {
            failed: Some(SentPrompt {
                text: "edit the notes".to_owned(),
                images: Vec::new(),
            }),
        };
        assert!(refused.waits_for_user());
        assert!(SignIn::Asked.waits_for_user());
        assert!(!SignIn::SignedIn.waits_for_user());
        assert!(!SignIn::Unknown.waits_for_user());
    }

    #[test]
    fn a_prompt_sent_while_trust_is_read_goes_once_trusted() {
        let first = ActId::default();
        let checking = || TrustGate::Checking {
            request: first,
            resume: None,
            held: None,
        };

        let mut gate = checking();
        gate.hold("edit the notes");
        assert_eq!(
            gate.answered(first, crate::ipc::FolderTrust::Accepted),
            TrustAnswer::Trusted {
                resume: None,
                held: Some("edit the notes".to_owned())
            }
        );
        assert!(matches!(gate, TrustGate::Open));

        let mut gate = checking();
        assert_eq!(
            gate.answered(first, crate::ipc::FolderTrust::Accepted),
            TrustAnswer::Trusted {
                resume: None,
                held: None
            }
        );

        let mut gate = checking();
        gate.hold("edit the notes");
        assert_eq!(
            gate.answered(first, crate::ipc::FolderTrust::Untrusted(Vec::new())),
            TrustAnswer::Asked
        );
        gate.hold("sent again before deciding");
        assert!(matches!(gate, TrustGate::Asking { .. }));

        let mut gate = checking();
        gate.hold("edit the notes");
        assert_eq!(
            gate.answered(first.next(), crate::ipc::FolderTrust::Accepted),
            TrustAnswer::Stale
        );
        assert!(
            matches!(&gate, TrustGate::Checking { held: Some(held), .. } if held == "edit the notes")
        );
    }

    #[test]
    fn a_draft_is_read_by_how_it_starts() {
        let shell = |draft: &str| shell_command(&normalized(draft)).map(str::to_owned);
        assert_eq!(shell("!ls -a"), Some("ls -a".to_owned()));
        assert_eq!(shell("！ls"), Some("ls".to_owned()));
        assert_eq!(shell("![screenshot](shot.png) why is this blank?"), None);
        assert_eq!(shell("hi! there"), None);
        assert_eq!(normalized("／clear"), "/clear");
        assert_eq!(normalized("今日は！"), "今日は！");
        assert!(matches!(
            normalized("plain"),
            std::borrow::Cow::Borrowed("plain")
        ));
    }

    #[test]
    fn silence_is_told_while_an_answer_is_awaited() {
        let half_a_minute_on = Duration::from_millis(31_400);
        assert_eq!(
            gone_quiet(&Doing::Starting, false, half_a_minute_on),
            Some(Duration::from_secs(31))
        );
        assert_eq!(
            gone_quiet(
                &Doing::Silent(Duration::from_secs(31)),
                false,
                Duration::from_secs(45)
            ),
            Some(Duration::from_secs(45))
        );
        assert_eq!(
            gone_quiet(&Doing::Starting, false, Duration::from_secs(29)),
            None
        );
        assert_eq!(gone_quiet(&Doing::Starting, true, half_a_minute_on), None);
        assert_eq!(
            gone_quiet(&Doing::Compacting, false, half_a_minute_on),
            None
        );
        assert_eq!(gone_quiet(&Doing::Nothing, false, half_a_minute_on), None);
        let retry = Retry {
            attempt: 2,
            most: 10,
            status: None,
            cause: wire::RetryCause::Unknown,
        };
        assert_eq!(
            gone_quiet(&Doing::Retrying(retry), false, half_a_minute_on),
            None
        );
    }

    #[test]
    fn a_retry_says_why() {
        let retry = |status, cause| Retry {
            attempt: 3,
            most: 10,
            status,
            cause,
        };
        assert_eq!(
            retry(None, wire::RetryCause::Unknown).to_string(),
            "Retrying 3/10 · no connection to the API"
        );
        assert_eq!(
            retry(Some(529), wire::RetryCause::Overloaded).to_string(),
            "Retrying 3/10 · the API is overloaded"
        );
        assert_eq!(
            retry(Some(502), wire::RetryCause::ServerError).to_string(),
            "Retrying 3/10 · the API answered 502"
        );
    }

    #[test]
    fn a_command_hints_what_it_takes_until_something_follows() {
        let commands: Vec<wire::CommandInfo> = serde_json::from_value(serde_json::json!([
            { "name": "compact", "argumentHint": "[instructions]" },
            { "name": "cost" },
        ]))
        .expect("commands");
        assert_eq!(argument_hint("/compact ", &commands), "[instructions]");
        assert_eq!(argument_hint("/compact", &commands), "");
        assert_eq!(argument_hint("/compact k", &commands), "");
        assert_eq!(argument_hint("/compact  ", &commands), "");
        assert_eq!(argument_hint("/cost ", &commands), "");
        assert_eq!(argument_hint("/unknown ", &commands), "");
        assert_eq!(argument_hint("compact ", &commands), "");
    }

    #[test]
    fn the_first_prompt_names_a_session() {
        assert_eq!(
            provisional_title("\n  Fix the flaky test \nin CI"),
            Some("Fix the flaky test")
        );
        assert_eq!(
            provisional_title("このテストを直して"),
            Some("このテストを直して")
        );
        assert_eq!(provisional_title("/compact keep the plan"), None);
        assert_eq!(provisional_title("／clear"), None);
        assert_eq!(provisional_title(" \n "), None);
    }

    #[test]
    fn answers_carry_notes_and_the_picked_preview() {
        let asked: wire::Questions = serde_json::from_value(serde_json::json!({
            "questions": [
                { "question": "Layout?", "options": [
                    { "label": "Grid", "preview": "▦" }, { "label": "List", "preview": "☰" } ] },
                { "question": "Name?", "options": [ { "label": "A", "preview": "a" } ] },
                { "question": "Which?", "multiSelect": true, "options": [
                    { "label": "X", "preview": "x" }, { "label": "Y", "preview": "y" } ] },
                { "question": "Plain?", "options": [ { "label": "Yes" } ] },
            ]
        }))
        .expect("questions");
        let picked = [vec![false, true], vec![true], vec![true, true], vec![true]];
        let other = [
            String::new(),
            "B instead".into(),
            String::new(),
            String::new(),
        ];
        let notes = [
            "  denser  ".into(),
            String::new(),
            "both".into(),
            String::new(),
        ];
        let given = answered(&asked, &picked, &other, &notes);
        assert_eq!(
            given.answers.get("Layout?").map(String::as_str),
            Some("List")
        );
        assert_eq!(
            given.answers.get("Name?").map(String::as_str),
            Some("B instead")
        );
        assert_eq!(
            given.answers.get("Which?").map(String::as_str),
            Some("X, Y")
        );
        assert_eq!(
            given.annotations.get("Layout?"),
            Some(&wire::Annotation {
                notes: Some("denser".into()),
                preview: Some("☰".into()),
            })
        );
        assert_eq!(given.annotations.get("Name?"), None, "typed: no preview");
        assert_eq!(
            given.annotations.get("Which?"),
            Some(&wire::Annotation {
                notes: Some("both".into()),
                preview: None,
            }),
            "two picked: no preview"
        );
        assert_eq!(given.annotations.get("Plain?"), None);
    }

    #[test]
    fn changes_during_a_read_are_read_after_it() {
        let mut refresh = Refresh::default();
        assert!(refresh.wanted(), "the first change starts a read");
        assert!(!refresh.wanted(), "one while reading waits");
        assert!(!refresh.wanted());
        assert!(refresh.done(), "the read came back stale: ask again");
        assert!(refresh.wanted(), "and asking again starts a read");
        assert!(!refresh.done(), "this one wasn't stale");
        assert!(refresh.wanted(), "a later change starts a read again");
    }

    #[cfg(not(target_arch = "wasm32"))]
    struct RecordingFrontend {
        navs: std::sync::mpsc::Sender<crate::present::model::Nav>,
        preferences: std::sync::mpsc::Sender<crate::present::model::Preferences>,
        machines: std::sync::mpsc::Sender<crate::present::model::Machines>,
        seats: std::sync::mpsc::Sender<Seat>,
        commands: std::sync::mpsc::Sender<Command>,
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl Frontend for RecordingFrontend {
        fn nav(
            &mut self,
            _old: Option<&crate::present::model::Nav>,
            nav: &crate::present::model::Nav,
        ) {
            if self.navs.send(nav.clone()).is_err() {
                // Tests stop reading updates when the harness drops.
            }
        }
        fn session(
            &mut self,
            _old: Option<&crate::present::model::Session>,
            _session: &crate::present::model::Session,
        ) {
        }
        fn composer(
            &mut self,
            _old: Option<&crate::present::model::Composer>,
            _composer: &crate::present::model::Composer,
        ) {
        }
        fn sessions(
            &mut self,
            _old: Option<&crate::present::model::Sessions>,
            _sessions: &crate::present::model::Sessions,
        ) {
        }
        fn entries(&mut self, _change: crate::present::EntriesChange) {}
        fn prompt(
            &mut self,
            _old: Option<&crate::present::model::Prompt>,
            _prompt: &crate::present::model::Prompt,
        ) {
        }
        fn peek(
            &mut self,
            _old: Option<&crate::present::model::Peek>,
            _peek: &crate::present::model::Peek,
        ) {
        }
        fn changes(
            &mut self,
            _old: Option<&crate::present::model::Changes>,
            _changes: &crate::present::model::Changes,
        ) {
        }
        fn side(
            &mut self,
            _old: Option<&crate::present::model::Side>,
            _side: &crate::present::model::Side,
        ) {
        }
        fn preferences(
            &mut self,
            _old: Option<&crate::present::model::Preferences>,
            preferences: &crate::present::model::Preferences,
        ) {
            if self.preferences.send(preferences.clone()).is_err() {
                // Tests stop reading updates when the harness drops.
            }
        }
        fn usage(
            &mut self,
            _old: Option<&crate::present::model::Usage>,
            _usage: &crate::present::model::Usage,
        ) {
        }
        fn transcript(
            &mut self,
            _old: Option<&crate::present::model::Transcript>,
            _transcript: &crate::present::model::Transcript,
        ) {
        }
        fn markdown_preview(
            &mut self,
            _old: Option<&crate::present::model::MarkdownPreview>,
            _preview: &crate::present::model::MarkdownPreview,
        ) {
        }
        fn machines(
            &mut self,
            _old: Option<&crate::present::model::Machines>,
            machines: &crate::present::model::Machines,
        ) {
            if self.machines.send(machines.clone()).is_err() {
                // Tests stop reading updates when the harness drops.
            }
        }
        fn show_image(&mut self, _key: ImageKey, _shown: Result<&Pixels, String>) {}
        fn keep_images(&mut self, _shown: &HashSet<ImageKey>) {}
        fn command(&mut self, command: Command) {
            if self.commands.send(command).is_err() {
                // Tests stop reading commands when the harness drops.
            }
        }
        fn seat(&mut self, seat: Seat) {
            if self.seats.send(seat).is_err() {
                // Tests stop reading seat actions when the harness drops.
            }
        }
        fn draft(&self) -> String {
            String::new()
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    struct TestApp {
        app: App<RecordingFrontend>,
        to_daemon: Receiver<ToDaemon>,
        navs: std::sync::mpsc::Receiver<crate::present::model::Nav>,
        last_nav: crate::present::model::Nav,
        preferences: std::sync::mpsc::Receiver<crate::present::model::Preferences>,
        last_preferences: crate::present::model::Preferences,
        machines: std::sync::mpsc::Receiver<crate::present::model::Machines>,
        last_machines: crate::present::model::Machines,
        seats: std::sync::mpsc::Receiver<Seat>,
        commands: std::sync::mpsc::Receiver<Command>,
        _events_rx: Receiver<Event>,
    }

    #[cfg(not(target_arch = "wasm32"))]
    impl TestApp {
        fn start(cwd: Option<PathBuf>, settings: Settings) -> Self {
            Self::start_with_editors(cwd, settings, Vec::new())
        }

        fn start_with_editors(
            cwd: Option<PathBuf>,
            settings: Settings,
            editors: Vec<Editor>,
        ) -> Self {
            Self::start_on(cwd, settings, editors, Reached::ThisMachine(None))
        }

        fn start_on(
            cwd: Option<PathBuf>,
            settings: Settings,
            editors: Vec<Editor>,
            reached: Reached,
        ) -> Self {
            let editors = editors
                .into_iter()
                .map(|editor| editor::Found {
                    program: PathBuf::from(format!("/usr/bin/{}", editor.name())),
                    editor,
                })
                .collect();
            let (events_tx, events_rx) = async_channel::bounded(64);
            let (link_tx, link_rx) = async_channel::bounded(link::QUEUE);
            let (nav_tx, nav_rx) = std::sync::mpsc::channel();
            let (pref_tx, pref_rx) = std::sync::mpsc::channel();
            let (machines_tx, machines_rx) = std::sync::mpsc::channel();
            let (seat_tx, seat_rx) = std::sync::mpsc::channel();
            let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
            let app = App::new(
                RecordingFrontend {
                    navs: nav_tx,
                    preferences: pref_tx,
                    machines: machines_tx,
                    seats: seat_tx,
                    commands: cmd_tx,
                },
                events_tx,
                link_tx,
                Desktop {
                    finds_windows: false,
                    text_size: 14.0,
                    backends: vec![provider::Backend::Claude],
                    reached,
                    editors,
                    tts_engines: Vec::new(),
                    stt_engines: Vec::new(),
                    stt_recorder: None,
                    local_name: "kibou".to_owned(),
                    can_switch: true,
                },
                Ok(settings),
                Start {
                    cwd,
                    backend: provider::Backend::Claude,
                    model: None,
                },
            );
            Self {
                app,
                to_daemon: link_rx,
                navs: nav_rx,
                last_nav: crate::present::model::Nav::default(),
                preferences: pref_rx,
                last_preferences: crate::present::model::Preferences::default(),
                machines: machines_rx,
                last_machines: crate::present::model::Machines::default(),
                seats: seat_rx,
                commands: cmd_rx,
                _events_rx: events_rx,
            }
        }

        fn send(&mut self, event: Event) {
            let flow = self.app.handle(event);
            assert!(flow.is_continue());
            self.app.render();
        }

        fn drain_daemon(&self) -> Vec<ToDaemon> {
            std::iter::from_fn(|| self.to_daemon.try_recv().ok()).collect()
        }

        fn drain_commands(&self) -> Vec<Command> {
            self.commands.try_iter().collect()
        }

        fn drain_seats(&self) -> Vec<Seat> {
            self.seats.try_iter().collect()
        }

        fn latest_preferences(&mut self) -> &crate::present::model::Preferences {
            for next in self.preferences.try_iter() {
                self.last_preferences = next;
            }
            &self.last_preferences
        }

        fn latest_machines(&mut self) -> &crate::present::model::Machines {
            for next in self.machines.try_iter() {
                self.last_machines = next;
            }
            &self.last_machines
        }

        fn latest_nav(&mut self) -> &crate::present::model::Nav {
            for next in self.navs.try_iter() {
                self.last_nav = next;
            }
            &self.last_nav
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn starts_on_start_page_when_no_folder_is_given() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);

        assert!(matches!(&test.app.location, Location::Start));
        let nav = test.latest_nav();
        assert_eq!(nav.view, PlaceView::Start);
        assert!(!nav.can_back);

        let sent = test.drain_daemon();
        assert!(sent.iter().any(|msg| matches!(
            msg,
            ToDaemon::Read {
                read: Read::Overview { .. },
                ..
            }
        )));
        assert!(!sent.iter().any(|msg| matches!(
            msg,
            ToDaemon::Start { .. }
                | ToDaemon::Act {
                    act: Act::CheckTrust { .. },
                    ..
                }
        )));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn entering_a_project_loads_its_sessions_before_checking_trust() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        drop(test.drain_daemon());
        drop(test.drain_commands());

        let proj = PathBuf::from("/tmp/proj-a");
        test.send(Event::Action(Action::EnterProject(proj.clone())));
        assert!(matches!(&test.app.location, Location::Project(path) if path == &proj));
        let nav = test.latest_nav();
        assert_eq!(nav.view, PlaceView::Project);
        assert_eq!(nav.project_name, "proj-a");
        assert_eq!(nav.project_folder, "/tmp/proj-a");
        assert!(nav.can_back);
        assert!(
            test.drain_commands()
                .iter()
                .any(|cmd| matches!(cmd, Command::FocusPage))
        );

        let sent = test.drain_daemon();
        assert!(sent.iter().any(|msg| matches!(
            msg,
            ToDaemon::Read {
                read: Read::Sessions { cwd, .. },
                ..
            } if cwd == &proj
        )));
        assert!(!sent.iter().any(|msg| matches!(
            msg,
            ToDaemon::Start { .. }
                | ToDaemon::Act {
                    act: Act::CheckTrust { .. },
                    ..
                }
        )));

        test.send(Event::Action(Action::NewSession(
            provider::Backend::Claude,
            provider::SignInWith::Account,
        )));
        assert!(matches!(&test.app.location, Location::Session(path) if path == &proj));
        assert_eq!(test.latest_nav().view, PlaceView::Session);
        assert!(test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::Act {
                act: Act::CheckTrust { folder },
                ..
            } if folder == &proj
        )));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_line_reached_again_keeps_a_projects_page() {
        let proj = PathBuf::from("/tmp/proj-reached-again");
        let settings = Settings {
            trusted_folders: vec![proj.clone()],
            ..Settings::default()
        };
        let mut test = TestApp::start(None, settings);
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        test.send(Event::Action(Action::EnterProject(proj.clone())));
        drop(test.drain_daemon());

        test.send(Event::LineLost);
        test.send(Event::Reconnected {
            hosted: Vec::new(),
            live: Vec::new(),
        });
        assert!(matches!(&test.app.location, Location::Project(path) if path == &proj));
        assert_eq!(test.latest_nav().view, PlaceView::Project);
        assert!(
            !test
                .drain_daemon()
                .iter()
                .any(|msg| matches!(msg, ToDaemon::Start { .. }))
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn back_steps_from_session_to_project_to_start() {
        let proj = PathBuf::from("/tmp/proj-b");
        let settings = Settings {
            trusted_folders: vec![proj.clone()],
            ..Settings::default()
        };
        let mut test = TestApp::start(Some(proj.clone()), settings);
        test.app.begin(Vec::new(), Vec::new(), None, None, None);

        assert!(matches!(&test.app.location, Location::Session(path) if path == &proj));
        assert_eq!(test.latest_nav().view, PlaceView::Session);
        assert!(test.latest_nav().can_back);

        test.send(Event::Action(Action::Back));
        assert!(matches!(&test.app.location, Location::Project(path) if path == &proj));
        assert_eq!(test.latest_nav().view, PlaceView::Project);
        assert!(test.latest_nav().can_back);

        test.send(Event::Action(Action::Back));
        assert!(matches!(&test.app.location, Location::Start));
        assert_eq!(test.latest_nav().view, PlaceView::Start);
        assert!(!test.latest_nav().can_back);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn creating_a_project_trusts_it_and_starts_a_session() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        drop(test.drain_daemon());
        drop(test.drain_commands());

        // A name that isn't one folder is refused here, under the field, without the daemon.
        test.send(Event::Action(Action::CreateProject {
            parent: "/tmp".to_owned(),
            name: " .. ".to_owned(),
        }));
        assert!(
            !test
                .drain_daemon()
                .iter()
                .any(|msg| matches!(msg, ToDaemon::Act { .. }))
        );
        assert_eq!(
            test.latest_nav().new_project_error,
            crate::ipc::NotAProjectName::Dots.to_string()
        );

        test.send(Event::Action(Action::CreateProject {
            parent: "/tmp".to_owned(),
            name: " fresh-app ".to_owned(),
        }));
        assert_eq!(test.latest_nav().new_project_error, "");
        let first_request = test
            .drain_daemon()
            .into_iter()
            .find_map(|msg| {
                if let ToDaemon::Local(Local::Act {
                    request,
                    act: LocalAct::CreateProject { parent, name },
                }) = msg
                {
                    assert_eq!(parent, Path::new("/tmp"));
                    assert_eq!(name.as_str(), "fresh-app");
                    Some(request)
                } else {
                    None
                }
            })
            .expect("Act::CreateProject");

        let created_path = PathBuf::from("/tmp/fresh-app");
        test.send(Event::ProjectCreated {
            request: first_request,
            result: Err(CreateProjectError::AlreadyExists(created_path.clone())),
        });
        assert!(matches!(&test.app.location, Location::Start));
        assert!(!test.latest_nav().new_project_error.is_empty());

        test.send(Event::Action(Action::CreateProject {
            parent: "/tmp".to_owned(),
            name: "fresh-app".to_owned(),
        }));
        let second_request = test
            .drain_daemon()
            .into_iter()
            .find_map(|msg| {
                if let ToDaemon::Local(Local::Act {
                    request,
                    act: LocalAct::CreateProject { .. },
                }) = msg
                {
                    Some(request)
                } else {
                    None
                }
            })
            .expect("second Act::CreateProject");

        test.send(Event::ProjectCreated {
            request: second_request,
            result: Ok(created_path.clone()),
        });
        assert!(test.app.settings.trusted_folders.contains(&created_path));
        assert!(matches!(&test.app.location, Location::Session(path) if path == &created_path));
        assert_eq!(test.latest_nav().view, PlaceView::Session);
        assert!(
            test.drain_commands()
                .iter()
                .any(|cmd| matches!(cmd, Command::NewProjectCreated))
        );
        assert!(
            test.drain_daemon()
                .iter()
                .any(|msg| matches!(msg, ToDaemon::Start { .. }))
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn next_waiting_jumps_to_the_waiting_session() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        drop(test.drain_daemon());

        let wait_id = SessionId::new_random();
        let proj = PathBuf::from("/tmp/proj-wait");
        test.send(Event::OverviewListed(vec![ProjectOverview {
            path: proj.clone(),
            modified: None,
            sessions: vec![SessionInfo {
                backend: provider::Backend::Claude,
                id: wait_id.clone(),
                title: "Fix parser".to_owned(),
                modified: None,
                worktree: None,
                last_said: Some("Ready for review.".to_owned()),
            }],
        }]));
        test.send(Event::LiveListed(vec![LiveSession {
            pid: 42_001,
            started: "100".to_owned(),
            id: wait_id.clone(),
            cwd: proj.clone(),
            name: "brave-owl-proj-wait-12".to_owned(),
            title: Some("Fix parser".to_owned()),
            kind: sessions::LiveKind::Interactive,
            status: LiveStatus::Waiting,
            worktree: None,
            agents: 0,
            backend: provider::Backend::Claude,
        }]));
        assert_eq!(test.latest_nav().needs_you, 1);

        test.send(Event::Action(Action::NextWaiting));
        assert!(matches!(&test.app.location, Location::Session(path) if path == &proj));
        assert_eq!(test.latest_nav().view, PlaceView::Session);
        assert_eq!(
            test.app
                .column
                .watch
                .as_ref()
                .map(|watch| &watch.session.id),
            Some(&wait_id)
        );

        // The call it waits on in its own window has no result yet.
        let waiting_call: Vec<TranscriptLine> = vec![
            serde_json::from_value(serde_json::json!({ "type": "assistant", "message": {
                "id": "m1",
                "content": [{ "type": "tool_use", "id": "t1", "name": "Bash", "input": {} }],
            } }))
            .expect("a transcript line"),
        ];
        let loaded = |test: &mut TestApp, id: &SessionId| {
            test.send(Event::SessionLoaded {
                id: id.clone(),
                path: PathBuf::from("/nowhere/s.jsonl"),
                result: Ok((Chat::from_transcript(&waiting_call), 0)),
            });
            test.app.column.chat.entries.iter().find_map(|entry| {
                if let crate::chat::Body::Tool { tool, .. } = &entry.body {
                    Some(tool.state)
                } else {
                    None
                }
            })
        };
        assert_eq!(
            loaded(&mut test, &wait_id),
            Some(crate::chat::ToolState::Running)
        );
        test.app.column.watch = None;
        assert_eq!(
            loaded(&mut test, &wait_id),
            Some(crate::chat::ToolState::Cancelled)
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_new_session_the_daemon_runs_is_attached_without_an_error() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        let id = SessionId::try_from("8e1c72c8-83ea-4639-a986-1ad80b839271".to_owned())
            .expect("a session id");
        let hosted = Hosted {
            id: ipc::HostedId::default().next(),
            session: id.clone(),
            cwd: PathBuf::from("/code/beep"),
            backend: provider::Backend::Claude,
            sign_in: provider::SignInWith::Account,
            attached: false,
            parent: None,
            doing: String::new(),
            steps: 0,
            state: ipc::HostedState::Idle,
        };
        test.send(Event::Hosted(vec![hosted.clone()]));
        drop(test.drain_daemon());

        test.send(Event::Action(Action::OpenSession(id.clone())));
        assert!(test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::Attach { hosted: attached, .. } if *attached == hosted.id
        )));
        assert!(test.app.column.watch.is_none());

        let path = PathBuf::from("/nowhere/8e1c72c8-83ea-4639-a986-1ad80b839271.jsonl");
        test.send(Event::SessionLoaded {
            id: id.clone(),
            path: path.clone(),
            result: Err(ipc::Unread::NotWritten),
        });
        assert!(test.app.column.chat.entries.is_empty());
        test.send(Event::SessionLoaded {
            id,
            path,
            result: Err(ipc::Unread::Failed("Permission denied".to_owned())),
        });
        assert_eq!(test.app.column.chat.entries.len(), 1);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_changes_view_reads_shows_and_sends_comments() {
        use crate::changes::{
            ChangeSet, Diff, DiffLine, FileChange, Hunk, Kind, LineKind, Review, Scope, Who,
        };
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        let session = SessionId::try_from("8e1c72c8-83ea-4639-a986-1ad80b839271".to_owned())
            .expect("a session id");
        test.app.column.status.session_id = Some(session.clone());
        drop(test.drain_daemon());

        test.send(Event::Action(Action::ShowChanges));
        assert!(test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::Read {
                read: Read::Changes {
                    scope: Scope::Turn,
                    ..
                },
                ..
            }
        )));
        let root = PathBuf::from("/code/beep");
        test.send(Event::ChangesRead {
            session: session.clone(),
            scope: Scope::Turn,
            result: Ok(ChangeSet {
                files: vec![FileChange {
                    root: root.clone(),
                    path: PathBuf::from("calc.py"),
                    kind: Kind::Changed,
                    who: Who::Agent,
                    added: 1,
                    removed: 0,
                    review: Review::NotReviewed,
                    now: None,
                    touched: Some(100),
                }],
                left_out: crate::changes::LeftOut::default(),
            }),
        });
        assert!(test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::Read { read: Read::Diff { path, .. }, .. } if path == Path::new("calc.py")
        )));
        test.send(Event::DiffRead {
            session: session.clone(),
            root,
            path: PathBuf::from("calc.py"),
            result: Ok(Diff {
                hunks: vec![Hunk {
                    lines: vec![DiffLine {
                        kind: LineKind::Added,
                        old: None,
                        new: Some(3),
                        text: "    return x * x".to_owned(),
                    }],
                }],
                cut: false,
            }),
        });
        test.send(Event::Action(Action::SetLineComment(
            0,
            "Use a docstring.".to_owned(),
        )));
        assert_eq!(test.app.column.line_comments.len(), 1);
        // The row of the gap between hunks, or past the end, takes no comment.
        test.send(Event::Action(Action::SetLineComment(5, "Lost.".to_owned())));
        assert_eq!(test.app.column.line_comments.len(), 1);

        test.send(Event::Action(Action::SendLineComments));
        assert!(test.app.column.line_comments.is_empty());
        assert!(test.app.column.changes.is_none());
        assert!(test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::Act { act: Act::ChangesLooked { session: looked }, .. } if *looked == session
        )));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_refresh_keeps_the_diff_and_comment_being_written() {
        use crate::changes::{
            ChangeSet, ContentId, Diff, FileChange, Kind, LeftOut, Review, Scope, Who,
        };
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        let session = SessionId::new_random();
        test.app.column.status.session_id = Some(session.clone());
        drop(test.drain_daemon());
        test.send(Event::Action(Action::ShowChanges));
        drop(test.drain_daemon());
        let root = PathBuf::from("/app");
        let read = |scope| Event::ChangesRead {
            session: session.clone(),
            scope,
            result: Ok(ChangeSet {
                files: vec![FileChange {
                    root: root.clone(),
                    path: PathBuf::from("z.rs"),
                    kind: Kind::Changed,
                    who: Who::Agent,
                    added: 1,
                    removed: 0,
                    review: Review::NotReviewed,
                    now: Some(ContentId([2; 32])),
                    touched: Some(2),
                }],
                left_out: LeftOut::default(),
            }),
        };
        test.send(read(Scope::Turn));
        assert!(test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::Read {
                read: Read::Diff { .. },
                ..
            }
        )));
        test.send(Event::DiffRead {
            session: session.clone(),
            root: root.clone(),
            path: PathBuf::from("z.rs"),
            result: Ok(Diff {
                hunks: vec![crate::changes::Hunk {
                    lines: vec![crate::changes::DiffLine {
                        kind: crate::changes::LineKind::Same,
                        old: Some(1),
                        new: Some(1),
                        text: "x".to_owned(),
                    }],
                }],
                cut: false,
            }),
        });
        test.send(Event::Action(Action::EditLineComment(0)));
        assert!(
            test.app
                .column
                .changes
                .as_ref()
                .is_some_and(|view| view.editing == Some(0))
        );
        test.send(read(Scope::Turn));
        assert!(!test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::Read {
                read: Read::Diff { .. },
                ..
            }
        )));
        assert!(
            test.app
                .column
                .changes
                .as_ref()
                .is_some_and(|view| view.editing == Some(0))
        );
        // Switching scope changes the diff baseline even when `file.now` is unchanged.
        test.send(Event::Action(Action::ChangesScope(Scope::Session)));
        drop(test.drain_daemon());
        test.send(read(Scope::Session));
        assert!(test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::Read {
                read: Read::Diff {
                    scope: Scope::Session,
                    ..
                },
                ..
            }
        )));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_look_is_kept_by_the_windows_machine_and_a_trust_by_the_daemon() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        drop(test.drain_daemon());
        test.drain_seats();

        test.send(Event::Action(Action::ChooseLook(
            settings::Look::Catppuccin,
        )));
        test.send(Event::Action(Action::ChooseAppearance(
            settings::Appearance::Dark,
        )));

        assert_eq!(test.app.settings.look, settings::Look::Catppuccin);
        assert_eq!(test.app.settings.appearance, settings::Appearance::Dark);
        assert_eq!(
            test.drain_seats(),
            [
                Seat::KeepSetting(settings::Change::Look(settings::Look::Catppuccin)),
                Seat::KeepSetting(settings::Change::Appearance(settings::Appearance::Dark)),
            ]
        );
        assert!(
            !test
                .drain_daemon()
                .iter()
                .any(|sent| matches!(sent, ToDaemon::Local(Local::ChangeSettings(_)))),
            "the daemon keeps none of the window's keys"
        );

        test.app
            .change_settings(settings::Change::Trust(PathBuf::from("/work/app")));
        assert!(test.drain_seats().is_empty());
        assert!(test.drain_daemon().iter().any(|sent| matches!(
            sent,
            ToDaemon::Local(Local::ChangeSettings(settings::Change::Trust(_)))
        )));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn open_session_with_api_key_choice_enters_session_view() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        test.send(Event::ApiKeyStored(Ok(true)));
        let proj = PathBuf::from("/tmp/proj-signin");
        let id = SessionId::new_random();
        test.send(Event::Action(Action::EnterProject(proj.clone())));
        test.send(Event::SessionsListed {
            cwd: proj.clone(),
            sessions: vec![sessions::SessionInfo {
                backend: provider::Backend::Claude,
                id: id.clone(),
                title: "Chat".to_owned(),
                modified: None,
                worktree: None,
                last_said: None,
            }],
        });
        drop(test.drain_daemon());

        test.send(Event::Action(Action::OpenSession(id.clone())));
        assert_eq!(test.app.choosing_sign_in.as_ref(), Some(&id));
        assert!(matches!(&test.app.location, Location::Session(path) if path == &proj));
        assert_eq!(test.latest_nav().view, PlaceView::Session);
    }

    #[test]
    fn a_session_opened_from_a_filtered_list_lists_every_running_session() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        let proj = PathBuf::from("/tmp/proj-switch");
        let id = SessionId::new_random();
        test.send(Event::Action(Action::EnterProject(proj.clone())));
        test.send(Event::SessionsListed {
            cwd: proj,
            sessions: vec![sessions::SessionInfo {
                backend: provider::Backend::Opencode,
                id: id.clone(),
                title: "Chat".to_owned(),
                modified: None,
                worktree: None,
                last_said: None,
            }],
        });
        test.send(Event::Action(Action::FilterSessions("Chat".to_owned())));

        test.send(Event::Action(Action::OpenSession(id)));
        assert_eq!(test.app.session_filter, "");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn let_go_clears_attached_so_reopening_hosted_session_attaches() {
        let mut test = TestApp::start(None, Settings::default());
        let proj = PathBuf::from("/tmp/proj-reattach");
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        let id = SessionId::new_random();
        let hosted = Hosted {
            id: ipc::HostedId::default().next(),
            session: id.clone(),
            cwd: proj.clone(),
            backend: provider::Backend::Claude,
            sign_in: provider::SignInWith::Account,
            attached: false,
            parent: None,
            doing: String::new(),
            steps: 0,
            state: ipc::HostedState::Idle,
        };
        test.send(Event::Hosted(vec![hosted.clone()]));
        drop(test.drain_daemon());

        test.send(Event::Action(Action::OpenSession(id.clone())));
        let attach_key = test
            .drain_daemon()
            .into_iter()
            .find_map(|msg| {
                if let ToDaemon::Attach { key, .. } = msg {
                    Some(key)
                } else {
                    None
                }
            })
            .expect("attach sent");
        test.send(Event::Hosted(vec![Hosted {
            attached: true,
            ..hosted.clone()
        }]));
        test.send(Event::Agent {
            generation: attach_key,
            output: agent::Output::Started {
                pid: 123,
                turns: crate::turns::Turns::default(),
            },
        });
        drop(test.drain_daemon());

        test.send(Event::Action(Action::EnterProject(proj)));
        assert!(
            test.app
                .hosted
                .iter()
                .all(|item| item.id != hosted.id || !item.attached)
        );
        drop(test.drain_daemon());

        test.send(Event::Action(Action::OpenSession(id)));
        assert!(test.app.column.watch.is_none());
        assert!(test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::Attach { hosted: attached, .. } if *attached == hosted.id
        )));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn entering_project_resets_backend_and_new_session_in_project_starts_cleanly() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        test.app.column.status.backend = provider::Backend::Agy;
        test.app.column.status.sign_in_with = provider::SignInWith::ApiKey;
        test.app.choosing_sign_in = Some(SessionId::new_random());

        let proj = PathBuf::from("/tmp/proj-reset");
        test.send(Event::Action(Action::EnterProject(proj.clone())));
        assert_eq!(test.app.column.status.backend, provider::Backend::Claude);
        assert_eq!(
            test.app.column.status.sign_in_with,
            provider::SignInWith::Account
        );
        assert!(test.app.choosing_sign_in.is_none());
        drop(test.drain_daemon());

        test.send(Event::Action(Action::NewSessionInProject(
            provider::Backend::Claude,
            provider::SignInWith::Account,
        )));
        assert!(matches!(&test.app.location, Location::Session(path) if path == &proj));
        assert!(test.app.choosing_sign_in.is_none());
        assert!(test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::Act { act: Act::CheckTrust { folder }, .. } if folder == &proj
        )));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn watch_live_preserves_backend_and_changes_keeps_comments_when_watching() {
        use crate::changes::{
            ChangeSet, Diff, DiffLine, FileChange, Hunk, Kind, LineKind, Review, Scope, Who,
        };
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        let proj = PathBuf::from("/tmp/proj-watch-agy");
        let id = SessionId::new_random();
        let live = LiveSession {
            pid: 9001,
            started: "100".to_owned(),
            id: id.clone(),
            cwd: proj.clone(),
            name: "agy-live".to_owned(),
            title: Some("Agy chat".to_owned()),
            kind: sessions::LiveKind::Interactive,
            status: LiveStatus::Waiting,
            worktree: None,
            agents: 0,
            backend: provider::Backend::Agy,
        };
        test.send(Event::LiveListed(vec![live]));
        test.send(Event::Action(Action::EnterProject(proj.clone())));
        test.send(Event::Action(Action::OpenSession(id.clone())));
        assert_eq!(test.app.column.status.backend, provider::Backend::Agy);
        assert!(test.app.column.watch.is_some());

        test.send(Event::Action(Action::ShowChanges));
        test.send(Event::ChangesRead {
            session: id.clone(),
            scope: Scope::Turn,
            result: Ok(ChangeSet {
                files: vec![FileChange {
                    root: proj.clone(),
                    path: PathBuf::from("lib.rs"),
                    kind: Kind::Changed,
                    who: Who::Agent,
                    added: 1,
                    removed: 0,
                    review: Review::NotReviewed,
                    now: None,
                    touched: Some(100),
                }],
                left_out: crate::changes::LeftOut::default(),
            }),
        });
        test.send(Event::DiffRead {
            session: id,
            root: proj,
            path: PathBuf::from("lib.rs"),
            result: Ok(Diff {
                hunks: vec![Hunk {
                    lines: vec![DiffLine {
                        kind: LineKind::Added,
                        old: None,
                        new: Some(1),
                        text: "fn f() {}".to_owned(),
                    }],
                }],
                cut: false,
            }),
        });
        test.send(Event::Action(Action::SetLineComment(
            0,
            "Keep this note.".to_owned(),
        )));
        assert_eq!(test.app.column.line_comments.len(), 1);
        test.send(Event::Action(Action::SendLineComments));
        assert_eq!(test.app.column.line_comments.len(), 1);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn send_puts_the_draft_back_while_ask_is_pending() {
        let mut test = TestApp::start(None, Settings::default());
        let proj = PathBuf::from("/tmp/proj-ask-guard");
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        test.app.location = Location::Session(proj);
        test.app.column.asks.push_back(Ask {
            request: RequestId::try_from("req-1".to_owned()).expect("request id"),
            tool_use: None,
            kind: AskKind::Tool {
                tool: wire::ToolName::from("Bash"),
                input: serde_json::json!({}),
                suggestions: Vec::new(),
                description: "Run ls".to_owned(),
            },
        });
        drop(test.drain_daemon());
        drop(test.drain_commands());

        test.send(Event::Action(Action::Send("queued thought".to_owned())));
        assert!(test.drain_daemon().is_empty());
        let drafts: Vec<String> = test
            .drain_commands()
            .into_iter()
            .filter_map(|cmd| {
                if let Command::SetDraft(text) = cmd {
                    Some(text)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(drafts, ["queued thought"]);
        assert!(!test.app.column.chat.entries.is_empty());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn provider_usage_read_populates_tabs_from_any_page() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.available_backends = vec![provider::Backend::Claude, provider::Backend::Agy];
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        drop(test.drain_daemon());

        test.send(Event::Action(Action::ShowUsage));
        let daemon_msgs = test.drain_daemon();
        assert!(daemon_msgs.iter().any(|msg| matches!(
            msg,
            ToDaemon::Read {
                read: Read::ProviderUsage {
                    backend: provider::Backend::Claude,
                    ..
                },
                ..
            }
        )));
        assert!(daemon_msgs.iter().any(|msg| matches!(
            msg,
            ToDaemon::Read {
                read: Read::ProviderUsage {
                    backend: provider::Backend::Agy,
                    ..
                },
                ..
            }
        )));

        let report = wire::UsageReport {
            rate_limits: wire::RateLimitReport {
                limits: vec![wire::PlanLimit {
                    kind: wire::LimitKind::Session,
                    percent: 25.0,
                    resets_at: None,
                    scope: None,
                    label: Some("5h".to_owned()),
                }],
            },
            ..wire::UsageReport::default()
        };
        test.send(Event::ProviderUsageRead {
            backend: provider::Backend::Agy,
            usage: ipc::ProviderUsage::reported(report.clone()),
        });
        assert_eq!(test.app.usage.agy.report, Some(report));
        assert!(test.app.usage.agy.error.is_none());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn usage_has_tabs_for_installed_programs_alone() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.available_backends = vec![provider::Backend::Claude, provider::Backend::Opencode];
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        drop(test.drain_daemon());

        test.send(Event::Action(Action::ShowUsage));
        let asked: Vec<provider::Backend> = test
            .drain_daemon()
            .into_iter()
            .filter_map(|msg| {
                let ToDaemon::Read {
                    read: Read::ProviderUsage { backend, .. },
                    ..
                } = msg
                else {
                    return None;
                };
                Some(backend)
            })
            .collect();
        assert_eq!(
            asked,
            [provider::Backend::Claude],
            "opencode reports no limits"
        );
        assert_eq!(
            test.app.usage.tabs,
            [provider::Backend::Claude, provider::Backend::Opencode]
        );
        test.send(Event::Action(Action::SelectUsageTab(1)));
        assert_eq!(test.app.usage.active_backend, provider::Backend::Opencode);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn back_and_enter_project_keep_earlier_sessions_visible() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        let proj = PathBuf::from("/tmp/proj-earlier-stable");
        let s1 = SessionId::new_random();
        let s2 = SessionId::new_random();
        let info = |id: SessionId, title: &str| sessions::SessionInfo {
            backend: provider::Backend::Opencode,
            id,
            title: title.to_owned(),
            modified: None,
            worktree: None,
            last_said: None,
        };
        test.send(Event::OverviewListed(vec![ProjectOverview {
            path: proj.clone(),
            modified: None,
            sessions: vec![info(s1.clone(), "From overview")],
        }]));
        test.send(Event::Action(Action::EnterProject(proj.clone())));
        assert_eq!(
            test.app
                .sessions
                .first()
                .map(|session| session.title.as_str()),
            Some("From overview")
        );

        test.send(Event::SessionsListed {
            cwd: proj.clone(),
            sessions: vec![info(s1.clone(), "From overview"), info(s2, "Second")],
        });
        assert_eq!(test.app.sessions.len(), 2);

        // Open one session, then click Back into the same project: Earlier must not clear.
        test.send(Event::Action(Action::OpenSession(s1)));
        assert!(matches!(&test.app.location, Location::Session(p) if p == &proj));
        test.send(Event::Action(Action::Back));
        assert!(matches!(&test.app.location, Location::Project(p) if p == &proj));
        assert_eq!(test.app.sessions.len(), 2);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn opencode_can_fork_watched_session_and_takes_system_commands() {
        let proj = PathBuf::from("/tmp/proj-opencode-fork");
        let settings = Settings {
            trusted_folders: vec![proj.clone()],
            ..Settings::default()
        };
        let mut test = TestApp::start(None, settings);
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        let id = SessionId::new_random();
        let live = LiveSession {
            pid: 0,
            started: String::new(),
            id: id.clone(),
            cwd: proj.clone(),
            name: "oc-live".to_owned(),
            title: Some("Opencode chat".to_owned()),
            kind: sessions::LiveKind::Interactive,
            status: LiveStatus::Busy,
            worktree: None,
            agents: 0,
            backend: provider::Backend::Opencode,
        };
        test.send(Event::LiveListed(vec![live]));
        test.send(Event::Action(Action::EnterProject(proj)));
        test.send(Event::Action(Action::OpenSession(id)));
        assert!(test.app.column.watch.is_some());
        drop(test.drain_daemon());

        // Go to window with pid 0 is a no-op.
        test.send(Event::Action(Action::GoToWindow));
        assert!(test.drain_daemon().is_empty());

        // Forking watched opencode session emits Start with Fork.
        test.send(Event::Action(Action::ContinueHere));
        assert!(test.app.column.watch.is_none());
        assert!(test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::Start {
                launch: provider::Launch {
                    backend: provider::Backend::Opencode,
                    conversation: provider::Conversation::Fork { .. },
                    ..
                },
                ..
            }
        )));

        let generation = test
            .app
            .column
            .process
            .as_ref()
            .map(Agent::key)
            .expect("a process runs");
        test.send(Event::Agent {
            generation,
            output: agent::Output::Event(agent::Event::System(wire::System::Commands {
                commands: vec![
                    wire::CommandInfo {
                        name: "review".to_owned(),
                        description: "Review".to_owned(),
                        argument_hint: String::new(),
                    },
                    wire::CommandInfo {
                        name: "init".to_owned(),
                        description: "Init".to_owned(),
                        argument_hint: String::new(),
                    },
                ],
            })),
        });
        let names: Vec<&str> = test
            .app
            .column
            .status
            .commands
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["init", "review"]);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_window_on_a_paired_machine_names_it_and_opens_no_folder_in_an_editor() {
        let mut test = TestApp::start_on(
            Some(PathBuf::from("/work/app")),
            Settings::default(),
            vec![Editor::VsCode],
            Reached::Paired(MachineName::from("desktop".to_owned())),
        );
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        assert_eq!(test.latest_nav().machine, "desktop");
        let preferences = test.latest_preferences();
        assert_eq!(preferences.editors, Vec::<String>::new());
        assert_eq!(preferences.open_in, "");
        test.drain_seats();
        test.send(Event::Action(Action::OpenInEditor));
        assert_eq!(test.drain_seats(), []);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_window_on_a_paired_machine_keeps_its_own_keys_as_wartends_settings_change() {
        let mut test = TestApp::start_on(
            None,
            Settings::default(),
            Vec::new(),
            Reached::Paired(MachineName::from("desktop".to_owned())),
        );
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        let mut here = Settings::default();
        here.apply(settings::Change::Look(settings::Look::Nord));
        test.send(Event::WindowSettingsRead(Ok(here)));
        assert_eq!(test.app.settings.look, settings::Look::Nord);

        let mut theirs = Settings::default();
        theirs.apply(settings::Change::Look(settings::Look::Plain));
        theirs.apply(settings::Change::Trust(PathBuf::from("/work/app")));
        test.send(Event::DaemonSettingsRead(Ok(theirs)));
        assert_eq!(test.app.settings.look, settings::Look::Nord);
        assert_eq!(
            test.app.settings.trusted_folders,
            [PathBuf::from("/work/app")]
        );

        test.send(Event::WindowSettingsRead(Err(
            "config.toml isn't TOML".to_owned()
        )));
        test.send(Event::DaemonSettingsRead(Err("nor theirs".to_owned())));
        assert_eq!(test.app.settings.look, settings::Look::Nord);
        assert_eq!(
            test.app.settings.trusted_folders,
            [PathBuf::from("/work/app")]
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_window_on_a_paired_machine_chooses_that_machines_colours() {
        let desktop = MachineName::from("desktop".to_owned());
        let mut test = TestApp::start_on(
            None,
            Settings::default(),
            Vec::new(),
            Reached::Paired(desktop.clone()),
        );
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        test.drain_seats();

        test.send(Event::Action(Action::ChooseLook(settings::Look::Nord)));
        assert_eq!(
            test.drain_seats(),
            [Seat::KeepSetting(settings::Change::MachineLook {
                machine: desktop.clone(),
                look: Some(settings::Look::Nord),
            })]
        );
        assert_eq!(test.app.settings.look, settings::Look::default());
        assert!(test.latest_nav().machine_look);

        test.send(Event::Action(Action::UseUsualLook));
        assert_eq!(
            test.drain_seats(),
            [Seat::KeepSetting(settings::Change::MachineLook {
                machine: desktop,
                look: None,
            })]
        );
        assert!(test.app.settings.machine_looks.is_empty());
        assert!(!test.latest_nav().machine_look);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_window_on_wartends_machine_takes_all_that_wartend_read() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        let mut read = Settings::default();
        read.apply(settings::Change::Look(settings::Look::Plain));
        read.apply(settings::Change::ZoomPercent(130));
        test.send(Event::DaemonSettingsRead(Ok(read.clone())));
        assert_eq!(test.app.settings, read);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_folder_opens_in_the_editor_chosen_else_the_first_found() {
        let cwd = PathBuf::from("/work/app");
        let mut test = TestApp::start_with_editors(
            Some(cwd.clone()),
            Settings::default(),
            vec![Editor::VsCode, Editor::Zed],
        );
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        let preferences = test.latest_preferences();
        assert_eq!(preferences.editors, ["VS Code", "Zed"]);
        assert_eq!(preferences.editor_index, 0);
        assert_eq!(preferences.open_in, "Open in VS Code");
        test.drain_seats();
        test.send(Event::Action(Action::OpenInEditor));
        assert_eq!(
            test.drain_seats(),
            [Seat::OpenInEditor {
                editor: Editor::VsCode,
                path: cwd.clone(),
            }]
        );

        test.send(Event::Action(Action::ChooseEditor(1)));
        assert_eq!(
            test.drain_seats(),
            [Seat::KeepSetting(settings::Change::Editor(Editor::Zed))]
        );
        assert_eq!(test.latest_preferences().editor_index, 1);
        assert_eq!(test.latest_preferences().open_in, "Open in Zed");
        test.send(Event::Action(Action::OpenInEditor));
        assert_eq!(
            test.drain_seats(),
            [Seat::OpenInEditor {
                editor: Editor::Zed,
                path: cwd,
            }]
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_doctor_shows_what_wartend_and_the_window_find() {
        let mut test = TestApp::start_with_editors(None, Settings::default(), vec![Editor::Zed]);
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        test.drain_daemon();
        test.send(Event::Action(Action::LoadDoctor));
        assert!(test.drain_daemon().iter().any(|sent| matches!(
            sent,
            ToDaemon::Read {
                read: Read::Doctor,
                ..
            }
        )));
        assert!(test.latest_preferences().doctor_loading);

        let config = PathBuf::from("/home/me/.config/warte/config.toml");
        let doctor = ipc::Doctor {
            programs: vec![
                ipc::FoundProgram {
                    backend: provider::Backend::Claude,
                    found: ipc::ProgramFound::At(PathBuf::from("/usr/bin/claude")),
                },
                ipc::FoundProgram {
                    backend: provider::Backend::Agy,
                    found: ipc::ProgramFound::NotOnPath,
                },
                ipc::FoundProgram {
                    backend: provider::Backend::Opencode,
                    found: ipc::ProgramFound::At(PathBuf::from("/usr/bin/opencode")),
                },
            ],
            files: Some(ipc::DaemonFiles {
                daemon: Ok(PathBuf::from("/usr/bin/wartend")),
                config: Ok(config.clone()),
                state: Err("no state folder to keep Warte's state in".to_owned()),
            }),
        };
        let row = |row: &present::model::DoctorRow| (row.label.clone(), row.found);
        test.send(Event::DoctorRead(doctor.clone()));
        let preferences = test.latest_preferences().clone();
        assert!(!preferences.doctor_loading);
        assert_eq!(
            preferences.doctor_daemon,
            PathBuf::from("/usr/bin/wartend").display().to_string()
        );
        assert_eq!(
            preferences
                .doctor_programs
                .iter()
                .map(row)
                .collect::<Vec<_>>(),
            [
                ("Claude Code".to_owned(), true),
                ("agy".to_owned(), false),
                ("opencode".to_owned(), true)
            ]
        );
        let value = |index: usize| {
            preferences
                .doctor_programs
                .get(index)
                .map(|row| row.value.clone())
        };
        assert_eq!(value(1).as_deref(), Some("Not found on PATH"));
        assert_eq!(
            value(2),
            Some(PathBuf::from("/usr/bin/opencode").display().to_string())
        );
        let found_editors: Vec<_> = preferences
            .doctor_editors
            .iter()
            .filter(|row| row.found)
            .map(|row| row.label.clone())
            .collect();
        assert_eq!(found_editors, ["Zed"]);
        assert_eq!(preferences.doctor_editors.len(), Editor::KNOWN.len());
        assert_eq!(
            preferences.doctor_files.iter().map(row).collect::<Vec<_>>(),
            [
                ("config.toml".to_owned(), true),
                ("state.json".to_owned(), false)
            ]
        );
        // This window has no Claude Code folder of wartend's machine: it may be another one.
        assert!(!preferences.can_open_config);
        test.drain_seats();
        test.send(Event::Action(Action::OpenConfig));
        assert_eq!(test.drain_seats(), []);

        test.app.reached = Reached::ThisMachine(Some(ClaudeHome::moved_to(PathBuf::from(
            "/home/me/.claude",
        ))));
        test.send(Event::DoctorRead(doctor));
        assert!(test.latest_preferences().can_open_config);
        test.send(Event::Action(Action::OpenConfig));
        assert_eq!(
            test.drain_seats(),
            [Seat::OpenInEditor {
                editor: Editor::Zed,
                path: config,
            }]
        );

        // As a device is told: which programs are installed, and nothing of where.
        test.send(Event::DoctorRead(ipc::Doctor {
            programs: vec![ipc::FoundProgram {
                backend: provider::Backend::Claude,
                found: ipc::ProgramFound::Installed,
            }],
            files: None,
        }));
        let preferences = test.latest_preferences().clone();
        assert_eq!(preferences.doctor_daemon, "");
        assert_eq!(
            preferences
                .doctor_programs
                .iter()
                .map(|row| (row.found, row.value.as_str()))
                .collect::<Vec<_>>(),
            [(true, "Found")]
        );
        assert!(preferences.doctor_files.is_empty());
        assert!(!preferences.can_open_config);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn settings_forget_the_device_shown_and_list_the_devices_again() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        test.drain_daemon();
        let reads_devices = |sent: &[ToDaemon]| {
            sent.iter().any(|sent| {
                matches!(
                    sent,
                    ToDaemon::Local(Local::Read {
                        read: LocalRead::Devices,
                        ..
                    })
                )
            })
        };
        test.send(Event::Action(Action::LoadDevices));
        assert!(reads_devices(&test.drain_daemon()));
        assert!(test.latest_machines().devices_loading);

        let device = |id: ipc::DeviceId, name: &str, lines: u32| ipc::Device {
            id,
            name: ipc::DeviceName::parse(name).expect("a device's name"),
            joined: web_time::SystemTime::now(),
            transport: Some(ipc::TransportKind::Network),
            last_seen: None,
            lines,
        };
        let laptop = ipc::DeviceId::default().next();
        let phone = laptop.next();
        test.send(Event::DevicesRead(Ok(vec![
            device(laptop, "laptop", 0),
            device(phone, "phone", 2),
        ])));
        let machines = test.latest_machines().clone();
        assert!(!machines.devices_loading);
        assert_eq!(
            machines
                .devices
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            ["laptop", "phone"]
        );

        test.send(Event::Action(Action::ForgetDevice(1)));
        let request = test
            .drain_daemon()
            .into_iter()
            .find_map(|sent| {
                let ToDaemon::Local(Local::Act {
                    request,
                    act: LocalAct::ForgetDevice(forgotten),
                }) = sent
                else {
                    return None;
                };
                (forgotten == phone).then_some(request)
            })
            .expect("the phone is forgotten");
        test.send(Event::Acted {
            request,
            result: Err(ActFailure::Devices(ipc::DevicesRefused::Stopped)),
        });
        assert!(!test.latest_machines().devices_note.is_empty());
        assert!(!reads_devices(&test.drain_daemon()));

        test.send(Event::Action(Action::ForgetDevice(1)));
        let request = test
            .drain_daemon()
            .into_iter()
            .find_map(|sent| {
                let ToDaemon::Local(Local::Act {
                    request,
                    act: LocalAct::ForgetDevice(forgotten),
                }) = sent
                else {
                    return None;
                };
                (forgotten == phone).then_some(request)
            })
            .expect("the phone is forgotten again");
        test.send(Event::Acted {
            request,
            result: Ok(()),
        });
        assert!(reads_devices(&test.drain_daemon()));
        test.send(Event::DevicesRead(Ok(vec![device(laptop, "laptop", 0)])));
        let machines = test.latest_machines().clone();
        assert_eq!(machines.devices.len(), 1);
        assert_eq!(machines.devices_note, "");

        // A window on another machine is told why; it has nothing to forget.
        test.send(Event::Action(Action::LoadDevices));
        let request = test.drain_daemon().into_iter().find_map(|sent| {
            let ToDaemon::Local(Local::Read {
                request,
                read: LocalRead::Devices,
            }) = sent
            else {
                return None;
            };
            Some(request)
        });
        test.send(Event::Refused {
            asked: ipc::Asked::Request(request.expect("the devices are read again")),
            why: ipc::Refused::NotThisMachine,
        });
        assert!(!test.latest_machines().devices_loading);
        let machines = test.latest_machines().clone();
        assert_eq!(machines.devices, []);
        assert!(!machines.devices_note.is_empty());
        test.send(Event::Action(Action::ForgetDevice(0)));
        assert!(!test.drain_daemon().iter().any(|sent| matches!(
            sent,
            ToDaemon::Local(Local::Act {
                act: LocalAct::ForgetDevice(_),
                ..
            })
        )));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn machines_page_requests_invite_generates_qr_and_switches_in_place() {
        let mut test = TestApp::start(None, Settings::default());
        test.send(Event::Action(Action::OpenMachines));
        assert_eq!(test.latest_nav().view, PlaceView::Machines);
        assert!(
            test.drain_seats()
                .iter()
                .any(|seat| matches!(seat, Seat::LoadMachines))
        );

        // Not serving: shows instructions and does not call Invite.
        test.send(Event::Action(Action::RequestInvite));
        assert!(!test.drain_daemon().is_empty());
        test.send(Event::ServingRead(ipc::Serving::default()));
        assert!(
            test.latest_machines()
                .invite_note
                .contains("wartend --listen")
        );

        // Serving: asks Invite, shows short code, resolves QR code, and switches on PairMachine.
        test.send(Event::Action(Action::RequestInvite));
        assert!(!test.drain_daemon().is_empty());
        test.send(Event::ServingRead(ipc::Serving {
            network: Some("127.0.0.1:7878".parse().expect("addr")),
            bluetooth: false,
        }));
        assert!(test.drain_daemon().iter().any(|sent| matches!(
            sent,
            ToDaemon::Local(Local::Act {
                act: LocalAct::Invite,
                ..
            })
        )));
        let invited = ipc::Invited {
            code: ipc::JoinCode::new("0123456789abcdef0123456789abcdef".to_owned()),
            short: "7-acorn-ember".parse().expect("short code"),
            until: web_time::SystemTime::now() + Duration::from_secs(300),
        };
        test.send(Event::Invited(Ok(invited.clone())));
        assert_eq!(test.latest_machines().invite_short, "7-acorn-ember");
        test.send(Event::InviteResolved {
            invited,
            addresses: Ok(vec![ResolvedAddress {
                kind: "Network".to_owned(),
                address: "https://kibou:7878/#join=0123&fingerprint=abcd".to_owned(),
            }]),
        });
        assert!(matches!(
            test.latest_machines().invite_qr,
            crate::present::Image::Pixels(_)
        ));

        test.send(Event::Action(Action::ConnectMachine("notebook".to_owned())));
        assert!(test.latest_machines().busy);
        assert!(test.drain_commands().iter().any(|cmd| matches!(
            cmd,
            Command::SwitchServer(name) if name == "notebook"
        )));
        test.send(Event::SwitchFailed("unreachable".to_owned()));
        assert!(!test.latest_machines().busy);
        assert_eq!(test.latest_machines().note, "unreachable");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_failure_shows_in_the_conversation_only_where_one_shows() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        let entries = test.app.column.chat.entries.len();

        test.send(Event::SeatFailed("couldn't open the link".to_owned()));
        assert_eq!(test.latest_nav().notice, "Couldn't open the link");
        assert_eq!(test.app.column.chat.entries.len(), entries);

        test.send(Event::Action(Action::EnterProject(PathBuf::from(
            "/tmp/proj-a",
        ))));
        test.send(Event::SeatFailed("couldn't open the folder".to_owned()));
        assert_eq!(test.latest_nav().notice, "Couldn't open the folder");

        test.send(Event::Action(Action::DismissNotice));
        test.send(Event::Action(Action::NewSession(
            provider::Backend::Claude,
            provider::SignInWith::Account,
        )));
        let entries = test.app.column.chat.entries.len();
        test.send(Event::SeatFailed("couldn't open the editor".to_owned()));
        assert_eq!(test.app.column.chat.entries.len(), entries + 1);
        assert_eq!(test.latest_nav().notice, "");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_refusal_shows_once_in_the_top_bar_and_not_in_the_conversation() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        let entries = test.app.column.chat.entries.len();
        let refused = || Event::Refused {
            asked: ipc::Asked::Watch(ipc::Watched::default()),
            why: ipc::Refused::FolderNotOffered,
        };
        test.send(refused());
        assert_eq!(
            test.latest_nav().notice,
            "wartend offers a device only the projects its machine has worked in"
        );
        assert_eq!(test.app.column.chat.entries.len(), entries);
        test.send(refused());
        assert_eq!(test.navs.try_iter().count(), 0, "shown once");
        test.send(Event::Action(Action::DismissNotice));
        assert_eq!(test.latest_nav().notice, "");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn an_editor_kept_but_not_found_is_offered_and_none_offers_nothing() {
        let cwd = PathBuf::from("/work/app");
        let kate = Editor::Other(PathBuf::from("/opt/kate/bin/kate"));
        let settings = Settings {
            editor: Some(kate),
            ..Settings::default()
        };
        let mut test = TestApp::start_with_editors(Some(cwd.clone()), settings, vec![Editor::Zed]);
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        let preferences = test.latest_preferences();
        assert_eq!(preferences.editors, ["Zed", "kate"]);
        assert_eq!(preferences.editor_index, 1);
        assert_eq!(preferences.open_in, "Open in kate");

        let mut test = TestApp::start(Some(cwd), Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        let preferences = test.latest_preferences();
        assert!(preferences.editors.is_empty());
        assert_eq!(preferences.open_in, "");
        test.drain_seats();
        test.send(Event::Action(Action::OpenInEditor));
        assert_eq!(test.drain_seats(), []);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn notifications_toggle_and_zoom_update_preferences() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        assert_eq!(test.latest_preferences().zoom_percent, 100);
        assert!(test.latest_preferences().notifications);

        test.send(Event::Action(Action::Zoom(Zoom::In)));
        assert_eq!(test.latest_preferences().zoom_percent, 110);
        test.send(Event::Action(Action::Zoom(Zoom::Reset)));
        assert_eq!(test.latest_preferences().zoom_percent, 100);

        // Turning notifications off suppresses desktop alerts when another session starts waiting.
        test.send(Event::Action(Action::Notifications(false)));
        assert!(!test.latest_preferences().notifications);
        let id = SessionId::new_random();
        let make_live = |status| LiveSession {
            pid: 9999,
            started: String::new(),
            id: id.clone(),
            cwd: PathBuf::from("/tmp/proj-notify"),
            name: "other-session".to_owned(),
            title: None,
            kind: sessions::LiveKind::Interactive,
            status,
            worktree: None,
            agents: 0,
            backend: provider::Backend::Claude,
        };
        test.send(Event::LiveListed(vec![make_live(LiveStatus::Busy)]));
        test.send(Event::LiveListed(vec![make_live(LiveStatus::Waiting)]));
        assert!(
            !test
                .drain_seats()
                .iter()
                .any(|seat| matches!(seat, Seat::Notify { .. }))
        );

        // Turning notifications back on restores alerts on the next waiting transition.
        test.send(Event::Action(Action::Notifications(true)));
        assert!(test.latest_preferences().notifications);
        test.send(Event::LiveListed(vec![make_live(LiveStatus::Busy)]));
        test.send(Event::LiveListed(vec![make_live(LiveStatus::Waiting)]));
        assert!(
            test.drain_seats()
                .iter()
                .any(|seat| matches!(seat, Seat::Notify { .. }))
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn program_defaults_load_select_and_clear() {
        let mut test = TestApp::start(None, Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        drop(test.drain_daemon());

        test.send(Event::Action(Action::LoadProgramDefaults));
        assert!(test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::Read {
                read: Read::ProgramDefaults {
                    backend: provider::Backend::Claude,
                },
                ..
            }
        )));

        test.send(Event::ProgramDefaultsRead(ipc::ProgramDefaults {
            backend: provider::Backend::Claude,
            available: true,
            writable: true,
            model: Some("opus[1m]".to_owned()),
            models: vec![ipc::DefaultOption {
                value: "sonnet".to_owned(),
                label: "Sonnet 5.5".to_owned(),
                detail: "Fast".to_owned(),
            }],
            mode: Some("acceptEdits".to_owned()),
            modes: vec![ipc::DefaultOption {
                value: "acceptEdits".to_owned(),
                label: "Accept edits".to_owned(),
                detail: "Edits without asking".to_owned(),
            }],
            note: None,
        }));
        let claude = test
            .latest_preferences()
            .program_defaults
            .first()
            .expect("claude row")
            .clone();
        assert_eq!(claude.models.len(), 3);
        assert_eq!(claude.model_index, 2);
        assert_eq!(claude.mode_index, 1);

        // Selecting index 1 writes the listed option; index 0 clears to program default.
        test.send(Event::Action(Action::SetProgramDefaultModel {
            backend: provider::Backend::Claude,
            index: 1,
        }));
        assert!(test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::Local(Local::Act {
                act: LocalAct::SetProgramDefault {
                    backend: provider::Backend::Claude,
                    change: ipc::ProgramDefaultChange::Model(Some(model)),
                },
                ..
            }) if model == "sonnet"
        )));

        test.send(Event::Action(Action::SetProgramDefaultMode {
            backend: provider::Backend::Claude,
            index: 0,
        }));
        assert!(test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::Local(Local::Act {
                act: LocalAct::SetProgramDefault {
                    backend: provider::Backend::Claude,
                    change: ipc::ProgramDefaultChange::Mode(None),
                },
                ..
            })
        )));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn inline_waiting_approval_sends_answer_and_excludes_current_session() {
        let own_id = SessionId::new_random();
        let other_id = SessionId::new_random();
        let other_hosted = ipc::HostedId::default().next();
        let req_id = RequestId::try_from("req-other".to_owned()).expect("request id");

        let mut test = TestApp::start(Some(PathBuf::from("/tmp/proj-own")), Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        test.app.location = Location::Session(PathBuf::from("/tmp/proj-own"));
        test.app.column.status.session_id = Some(own_id.clone());
        drop(test.drain_daemon());

        test.send(Event::Hosted(vec![
            Hosted {
                id: ipc::HostedId::default(),
                session: own_id,
                cwd: PathBuf::from("/tmp/proj-own"),
                backend: provider::Backend::Claude,
                sign_in: provider::SignInWith::Account,
                attached: true,
                parent: None,
                doing: String::new(),
                steps: 0,
                state: ipc::HostedState::Waiting {
                    question: "Allow Bash: ls".to_owned(),
                    since: web_time::SystemTime::UNIX_EPOCH,
                    approval: None,
                },
            },
            Hosted {
                id: other_hosted,
                session: other_id,
                cwd: PathBuf::from("/tmp/proj-other"),
                backend: provider::Backend::Opencode,
                sign_in: provider::SignInWith::Account,
                attached: true,
                parent: None,
                doing: String::new(),
                steps: 0,
                state: ipc::HostedState::Waiting {
                    question: "cargo test".to_owned(),
                    since: web_time::SystemTime::UNIX_EPOCH,
                    approval: Some(
                        ipc::PendingApproval::attested(
                            ipc::PendingApprovalDraft {
                                request_id: req_id.clone(),
                                digest: ipc::ApprovalDigest::ZERO,
                                title: "Allow opencode to run this command?".to_owned(),
                                preview: ipc::ApprovalPreview::Code("cargo test".to_owned()),
                                detail: String::new(),
                                choices: vec![
                                    ipc::ApprovalChoice {
                                        decision: ipc::ApprovalDecision::AllowOnce,
                                        label: "Allow once".to_owned(),
                                    },
                                    ipc::ApprovalChoice {
                                        decision: ipc::ApprovalDecision::AllowAlways,
                                        label: "Always allow".to_owned(),
                                    },
                                    ipc::ApprovalChoice {
                                        decision: ipc::ApprovalDecision::Reject,
                                        label: "Reject".to_owned(),
                                    },
                                ],
                            },
                            other_hosted,
                            b"cargo test",
                        )
                        .expect("valid approval"),
                    ),
                },
            },
        ]));

        // The session shown in this window is excluded; the other waiting session is actionable.
        let nav = test.latest_nav();
        assert_eq!(nav.needs_you, 1);
        assert_eq!(nav.waiting.len(), 1);
        let item = nav.waiting.first().expect("other waiting item");
        assert!(item.can_approve);
        assert!(item.attached);
        assert_eq!(item.request_id, "req-other");
        let item_digest: ipc::ApprovalDigest = item.digest.parse().expect("valid approval digest");
        assert_eq!(item.allow_label, "Allow once");

        test.send(Event::Action(Action::AnswerWaiting {
            hosted: other_hosted,
            request_id: req_id.clone(),
            digest: item_digest,
            decision: ipc::ApprovalDecision::AllowOnce,
        }));
        assert!(test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::AnswerHosted {
                hosted,
                request_id,
                digest,
                decision: ipc::ApprovalDecision::AllowOnce,
            } if *hosted == other_hosted && *request_id == req_id && *digest == item_digest
        )));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn request_resolved_elsewhere_dismisses_prompt_and_updates_tool_state() {
        let (mut driven, generation) = started();
        let req_id = RequestId::try_from("req-1".to_owned()).expect("request id");
        let tool_id = crate::ids::ToolUseId::from("tu-1".to_owned());

        let message: wire::ApiMessage = serde_json::from_value(serde_json::json!({
            "id": "m1",
            "content": [{ "type": "tool_use", "id": "tu-1", "name": "Bash", "input": { "command": "cargo test" } }]
        }))
        .expect("assistant message");
        driven.take(Event::Agent {
            generation,
            output: Output::Event(crate::agent::Event::Assistant {
                message,
                parent_tool_use_id: None,
                error: None,
            }),
        });
        driven.take(Event::Agent {
            generation,
            output: Output::Event(crate::agent::Event::ControlRequest {
                request_id: req_id.clone(),
                request: wire::IncomingRequest::CanUseTool {
                    tool_name: ToolName::Bash,
                    input: serde_json::json!({ "command": "cargo test" }),
                    permission_suggestions: Vec::new(),
                    description: String::new(),
                    tool_use_id: Some(tool_id),
                    suppress_always_allow_rule: false,
                },
            }),
        });
        assert!(!driven.app.column.asks.is_empty());

        // Another window approved the request: prompt clears and tool transitions to Running.
        driven.take(Event::Agent {
            generation,
            output: Output::Event(crate::agent::Event::RequestResolved {
                request_id: req_id,
                allowed: true,
            }),
        });
        assert!(driven.app.column.asks.is_empty());
        let state = driven.app.column.chat.entries.iter().find_map(|entry| {
            if let crate::chat::Body::Tool { tool, .. } = &entry.body {
                Some(tool.state)
            } else {
                None
            }
        });
        assert_eq!(state, Some(crate::chat::ToolState::Running));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn child_sessions_appear_in_parent_tasks_and_peek_live() {
        let parent_id = SessionId::new_random();
        let child_id = SessionId::new_random();
        let child_hosted = ipc::HostedId::default().next();
        let proj = PathBuf::from("/tmp/proj-parent");
        let parent_name = MessagingName::of(&parent_id, &proj).to_string();

        let mut test = TestApp::start(Some(proj.clone()), Settings::default());
        test.app.begin(Vec::new(), Vec::new(), None, None, None);
        test.app.location = Location::Session(proj.clone());
        test.app.column.status.session_id = Some(parent_id);
        drop(test.drain_daemon());

        test.send(Event::Hosted(vec![Hosted {
            id: child_hosted,
            session: child_id,
            cwd: proj,
            backend: provider::Backend::Claude,
            sign_in: provider::SignInWith::Account,
            attached: false,
            parent: Some(parent_name),
            doing: "Read: crates/core/src/ipc.rs".to_owned(),
            steps: 2,
            state: ipc::HostedState::Busy,
        }]));

        test.send(Event::Action(Action::OpenHostedPeek(child_hosted)));
        assert!(test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::PeekHosted { hosted, .. } if *hosted == child_hosted
        )));

        test.send(Event::HostedPeek {
            hosted: child_hosted,
            steps: vec![
                ipc::HostedStep {
                    kind: ipc::HostedStepKind::Asked,
                    title: String::new(),
                    text: "Review the codebase".to_owned(),
                },
                ipc::HostedStep {
                    kind: ipc::HostedStepKind::Called,
                    title: "Read".to_owned(),
                    text: "crates/core/src/ipc.rs".to_owned(),
                },
            ],
        });
        let Some(Peek {
            target: PeekTarget::Hosted(id),
            view: PeekView::Hosted(peek),
            ..
        }) = &test.app.column.peek
        else {
            panic!("expected hosted peek");
        };
        assert_eq!(*id, child_hosted);
        assert_eq!(peek.steps.len(), 2);

        test.send(Event::Action(Action::OpenPeekedSession));
        assert!(test.app.column.peek.is_none());
        assert!(test.drain_daemon().iter().any(|msg| matches!(
            msg,
            ToDaemon::Attach { hosted, .. } if *hosted == child_hosted
        )));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn user_message_delivery_indicators_and_acp_queue_edit_cancel() {
        use crate::chat::{Body, Delivery};

        // Claude Code preserves mid-turn steering: shows Waiting -> Queued -> Seen, no queue edit.
        let (mut driven, generation) = started();
        driven.take(Event::Action(Action::Send("First prompt".to_owned())));
        let sent = driven.sent();
        let first_id = sent
            .iter()
            .find_map(|msg| {
                let ToDaemon::Command { text, .. } = msg else {
                    return None;
                };
                match serde_json::from_str(text) {
                    Ok(agent::Command::Prompt { id, .. }) => Some(id),
                    Ok(_) | Err(_) => None,
                }
            })
            .expect("first prompt");
        assert!(matches!(
            driven
                .app
                .column
                .chat
                .entries
                .last()
                .map(|entry| &entry.body),
            Some(Body::User {
                delivery: Some(Delivery::Waiting),
                ..
            })
        ));
        assert!(!driven.app.column.status.capabilities().editable_queue);

        driven.take(Event::Agent {
            generation,
            output: Output::Event(agent::Event::CommandLifecycle {
                prompt: first_id,
                state: wire::CommandState::Queued,
            }),
        });
        assert!(matches!(
            driven
                .app
                .column
                .chat
                .entries
                .last()
                .map(|entry| &entry.body),
            Some(Body::User {
                delivery: Some(Delivery::Queued),
                ..
            })
        ));
        driven.take(Event::Agent {
            generation,
            output: Output::Event(agent::Event::CommandLifecycle {
                prompt: first_id,
                state: wire::CommandState::Started,
            }),
        });
        assert!(matches!(
            driven
                .app
                .column
                .chat
                .entries
                .last()
                .map(|entry| &entry.body),
            Some(Body::User {
                delivery: Some(Delivery::Seen),
                ..
            })
        ));

        // On ACP (opencode), follow-ups sent while a turn is running stay pinned in `chat.queued`
        // (never polluting `chat.entries` or hijacking `last_prompt`) until picked up or cancelled.
        driven.app.column.status.backend = provider::Backend::Opencode;
        assert!(driven.app.column.status.capabilities().editable_queue);
        let entries_before = driven.app.column.chat.entries.len();
        driven.take(Event::Action(Action::Send("Queued follow-up".to_owned())));
        assert_eq!(driven.app.column.chat.entries.len(), entries_before);
        assert_eq!(driven.app.column.chat.queued.len(), 1);
        let follow_id = driven
            .app
            .column
            .chat
            .queued
            .first()
            .map(|item| item.id)
            .expect("queued item");
        assert_eq!(
            driven
                .app
                .column
                .chat
                .queued
                .first()
                .map(|item| item.status),
            Some(crate::chat::QueuedStatus::Sending)
        );
        driven.sent();
        driven.take(Event::Agent {
            generation,
            output: Output::Event(agent::Event::CommandLifecycle {
                prompt: follow_id,
                state: wire::CommandState::Queued,
            }),
        });
        assert_eq!(
            driven
                .app
                .column
                .chat
                .queued
                .first()
                .map(|item| item.status),
            Some(crate::chat::QueuedStatus::Queued)
        );

        driven.take(Event::Action(Action::EditLastQueuedPrompt));
        assert_eq!(driven.app.column.chat.editing_queued, Some(follow_id));
        driven.take(Event::Action(Action::SaveQueuedPrompt(
            follow_id,
            "Revised follow-up".to_owned(),
        )));
        assert!(driven.app.column.chat.editing_queued.is_none());
        assert!(driven.sent().iter().any(|msg| matches!(
            msg,
            ToDaemon::Command { text, .. }
                if matches!(
                    serde_json::from_str(text),
                    Ok(agent::Command::EditQueued { id, ref text })
                        if id == follow_id && text == "Revised follow-up"
                )
        )));

        // ACP confirms the edit -> queued dock updates; then user cancels cleanly.
        driven.take(Event::Agent {
            generation,
            output: Output::Event(agent::Event::PromptEdited {
                prompt: follow_id,
                text: "Revised follow-up".to_owned(),
            }),
        });
        assert_eq!(
            driven
                .app
                .column
                .chat
                .queued
                .first()
                .map(|item| item.text.as_str()),
            Some("Revised follow-up")
        );

        driven.take(Event::Action(Action::CancelQueuedPrompt(follow_id)));
        assert!(driven.sent().iter().any(|msg| matches!(
            msg,
            ToDaemon::Command { text, .. }
                if matches!(
                    serde_json::from_str(text),
                    Ok(agent::Command::CancelQueued { id }) if id == follow_id
                )
        )));
        driven.take(Event::Agent {
            generation,
            output: Output::Event(agent::Event::CommandLifecycle {
                prompt: follow_id,
                state: wire::CommandState::Cancelled,
            }),
        });
        assert!(driven.app.column.chat.queued.is_empty());
        assert_eq!(driven.app.column.chat.entries.len(), entries_before);

        // A queued follow-up promoted on `Started` enters the transcript at the tail as `Seen`.
        driven.take(Event::Action(Action::Send("Promoted follow-up".to_owned())));
        let promoted_id = driven
            .app
            .column
            .chat
            .queued
            .first()
            .map(|item| item.id)
            .expect("queued item");
        driven.sent();
        driven.take(Event::Agent {
            generation,
            output: Output::Event(agent::Event::CommandLifecycle {
                prompt: promoted_id,
                state: wire::CommandState::Started,
            }),
        });
        assert!(driven.app.column.chat.queued.is_empty());
        assert!(matches!(
            driven.app.column.chat.entries.last().map(|entry| &entry.body),
            Some(Body::User {
                text,
                delivery: Some(Delivery::Seen),
                ..
            }) if text == "Promoted follow-up"
        ));

        // An unrequested cancel (e.g. Stop) keeps the item as `NotSent` and Restore puts it back.
        driven.take(Event::Action(Action::Send("Stopped follow-up".to_owned())));
        let stopped_id = driven
            .app
            .column
            .chat
            .queued
            .first()
            .map(|item| item.id)
            .expect("queued item");
        driven.sent();
        driven.take(Event::Agent {
            generation,
            output: Output::Event(agent::Event::CommandLifecycle {
                prompt: stopped_id,
                state: wire::CommandState::Cancelled,
            }),
        });
        assert_eq!(
            driven
                .app
                .column
                .chat
                .queued
                .first()
                .map(|item| item.status),
            Some(crate::chat::QueuedStatus::NotSent)
        );
        driven.commands();
        driven.take(Event::Action(Action::RestoreQueuedPrompt(stopped_id)));
        assert!(driven.app.column.chat.queued.is_empty());
        let commands = driven.commands();
        assert!(commands.iter().any(
            |cmd| matches!(cmd, present::Command::SetDraft(text) if text == "Stopped follow-up")
        ));
        assert!(
            commands
                .iter()
                .any(|cmd| matches!(cmd, present::Command::FocusComposer))
        );

        // If the session process ends while a follow-up is still queued, it stays visible as
        // `NotSent` rather than disappearing.
        driven.take(Event::Action(Action::Send("After exit".to_owned())));
        assert_eq!(driven.app.column.chat.queued.len(), 1);
        driven.take(Event::Agent {
            generation,
            output: Output::Ended(Some(0)),
        });
        assert_eq!(
            driven
                .app
                .column
                .chat
                .queued
                .first()
                .map(|item| item.status),
            Some(crate::chat::QueuedStatus::NotSent)
        );
    }

    fn in_trusted_project() -> Driven {
        let mut driven = Driven::new();
        driven
            .app
            .settings
            .apply(settings::Change::Trust(driven.cwd.clone()));
        driven.take(Event::Action(Action::EnterProject(driven.cwd.clone())));
        driven.sent();
        driven
    }

    #[test]
    fn cleanup_session_starts_provider_with_scoped_prompt_and_protects_running() {
        let mut driven = in_trusted_project();
        let running_id = SessionId::new_random();
        driven.app.live = vec![LiveSession {
            pid: 77,
            started: "1".to_owned(),
            id: running_id.clone(),
            cwd: driven.cwd.clone(),
            name: "calm-fox-repo-77".to_owned(),
            title: Some("Keep me alive".to_owned()),
            kind: crate::sessions::LiveKind::Interactive,
            status: LiveStatus::Idle,
            worktree: None,
            agents: 0,
            backend: provider::Backend::Agy,
        }];
        driven.sent();

        driven.take(Event::Action(Action::CleanUpSessions(
            provider::Backend::Agy,
        )));

        assert_eq!(driven.app.column.status.backend, provider::Backend::Agy);
        let sent = driven.sent();
        assert!(sent.iter().any(|msg| matches!(
            msg,
            ToDaemon::Start { launch, .. } if launch.backend == provider::Backend::Agy
        )));
        let prompt_sent = sent.iter().any(|msg| {
            let ToDaemon::Command { text, .. } = msg else {
                return false;
            };
            text.contains("agy conversations clean")
                && text.contains("Keep me alive")
                && text.contains(running_id.as_str())
        });
        assert!(prompt_sent, "expected cleanup prompt in {sent:?}");
    }

    #[test]
    fn secondary_session_delete_requires_confirmation_and_skips_claude() {
        let mut driven = in_trusted_project();
        let claude_id = SessionId::new_random();
        let agy_id = SessionId::new_random();
        let opencode_id = SessionId::new_random();
        driven.app.sessions = vec![
            SessionInfo {
                backend: provider::Backend::Claude,
                id: claude_id.clone(),
                title: "Claude work".to_owned(),
                modified: None,
                worktree: None,
                last_said: None,
            },
            SessionInfo {
                backend: provider::Backend::Agy,
                id: agy_id.clone(),
                title: "Old agy chat".to_owned(),
                modified: None,
                worktree: None,
                last_said: None,
            },
            SessionInfo {
                backend: provider::Backend::Opencode,
                id: opencode_id.clone(),
                title: "Old opencode chat".to_owned(),
                modified: None,
                worktree: None,
                last_said: None,
            },
        ];
        driven.sent();

        // Claude Code has no clean single-session delete, so requesting delete is ignored.
        driven.take(Event::Action(Action::RequestDeleteSession(claude_id)));
        assert_eq!(driven.app.deleting, Deleting::Not);

        // Requesting delete for agy opens confirmation and cancel clears it without IPC.
        driven.take(Event::Action(Action::RequestDeleteSession(agy_id.clone())));
        assert!(matches!(
            &driven.app.deleting,
            Deleting::Confirming(pending) if pending.id == agy_id
        ));
        driven.take(Event::Action(Action::CancelDeleteSession));
        assert_eq!(driven.app.deleting, Deleting::Not);
        assert!(driven.sent().is_empty());

        // Confirming delete for opencode sends Act::DeleteSession and removes it on Ok(()).
        driven.take(Event::Action(Action::RequestDeleteSession(
            opencode_id.clone(),
        )));
        driven.take(Event::Action(Action::ConfirmDeleteSession));
        let request = driven
            .sent()
            .into_iter()
            .find_map(|msg| {
                let ToDaemon::Local(Local::Act {
                    request,
                    act:
                        LocalAct::DeleteSession {
                            backend: provider::Backend::Opencode,
                            session,
                        },
                }) = msg
                else {
                    return None;
                };
                (session == opencode_id).then_some(request)
            })
            .expect("LocalAct::DeleteSession sent");
        driven.take(Event::Acted {
            request,
            result: Ok(()),
        });
        assert!(!driven.app.sessions.iter().any(|s| s.id == opencode_id));
        assert_eq!(driven.app.deleting, Deleting::Not);

        // A failure surfaces the error message and keeps the session listed.
        driven.take(Event::Action(Action::RequestDeleteSession(agy_id.clone())));
        driven.take(Event::Action(Action::ConfirmDeleteSession));
        let request = driven
            .sent()
            .into_iter()
            .find_map(|msg| {
                let ToDaemon::Local(Local::Act {
                    request,
                    act:
                        LocalAct::DeleteSession {
                            backend: provider::Backend::Agy,
                            session,
                        },
                }) = msg
                else {
                    return None;
                };
                (session == agy_id).then_some(request)
            })
            .expect("LocalAct::DeleteSession sent");
        driven.take(Event::Acted {
            request,
            result: Err(ActFailure::DeleteSession(
                "conversation not found".to_owned(),
            )),
        });
        assert!(driven.app.sessions.iter().any(|s| s.id == agy_id));
        assert!(matches!(
            &driven.app.deleting,
            Deleting::Failed(why) if why.contains("conversation not found")
        ));
    }

    #[test]
    fn toggle_older_sessions_flips_and_resets_on_project_entry() {
        let mut driven = in_trusted_project();
        assert!(!driven.app.show_older_sessions);
        driven.take(Event::Action(Action::ToggleOlderSessions));
        assert!(driven.app.show_older_sessions);
        driven.take(Event::Action(Action::EnterProject(PathBuf::from(
            "/work/other",
        ))));
        assert!(!driven.app.show_older_sessions);
    }
}
