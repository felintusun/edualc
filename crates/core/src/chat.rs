//! The conversation as the window shows it, and which entries changed since it last looked.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use crate::call::{AcpCall, AcpStatus, Call};
use crate::decode::Picture;
use crate::external::wire::{
    ApiMessage, CommandState, ContentBlock, Delta, MessageOrigin, ReceivedImage, StreamEvent,
    System, ToolName, TranscriptLine, UserContent, UserMessage,
};
use crate::external::wire::{DENIED, DENIED_SAYING, DENIED_STOP};
use crate::ids::{MessageId, PromptId, ToolUseId};
use crate::tools;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
    /// Its input is still arriving.
    Streaming,
    Running,
    /// Waiting for the user to allow or deny it.
    Awaiting,
    Done,
    Failed,
    Denied,
    /// The turn ended (interrupted) before it did.
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct Tool {
    pub call: Call,
    partial_input: String,
    pub output: String,
    /// The images it returned (a file read, a screenshot).
    pub images: Vec<ImageKey>,
    pub state: ToolState,
}

/// An image in the conversation, known by its content: the same image twice is one image. The
/// key is a 64-bit hash of the bytes, so two different images share one only if their hashes
/// collide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ImageKey(u64);

impl ImageKey {
    fn of(bytes: &[u8]) -> Self {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::hash::DefaultHasher::new();
        bytes.hash(&mut hasher);
        Self(hasher.finish())
    }
}

/// An image's bytes, to be decoded for showing: as a message holds them, or as the composer
/// sent them (already decoded and encoded again once).
#[derive(Debug, Clone)]
pub enum ImageBytes {
    Base64(String),
    Sent(Vec<u8>),
}

/// A command the user ran with `!`, as Claude Code ran it, and what it printed.
#[derive(Debug, Clone)]
pub struct Shell {
    pub command: String,
    pub output: String,
    pub state: ShellState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellState {
    Running,
    /// It exited with 0 (or, as the terminal saves it, without telling how).
    Done,
    /// It exited otherwise, or wasn't run.
    Failed,
    /// An interrupt stopped it; or its process ended, or its session was saved, first.
    Stopped,
}

/// How far a live message the user sent has got with the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Sent from the window; not yet acknowledged as queued or picked up.
    Waiting,
    /// Queued behind an active turn, waiting for the agent to pick it up.
    Queued,
    /// Picked up and seen by the agent.
    Seen,
    /// Dropped before the agent picked it up.
    Cancelled,
}

impl Delivery {
    /// Returns whether the message is still waiting to be picked up by the agent.
    pub fn is_pending(self) -> bool {
        matches!(self, Self::Waiting | Self::Queued)
    }
}

/// Status of a user prompt held in the bottom queue dock until the agent picks it up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuedStatus {
    /// Sent while a turn was running; awaiting acknowledgement.
    Sending,
    /// Confirmed queued behind the active turn.
    Queued,
    /// User asked ACP to cancel this item; removed once confirmed.
    Cancelling,
    /// Stopped or process ended before the agent picked this up.
    NotSent,
}

impl QueuedStatus {
    /// Returns whether the queued prompt is still pending pickup by the agent.
    pub fn is_pending(self) -> bool {
        matches!(self, Self::Sending | Self::Queued)
    }
}

/// A user prompt staged in the bottom dock until the agent picks it up into the chat stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedPrompt {
    pub id: PromptId,
    pub text: String,
    pub images: Vec<Picture>,
    pub status: QueuedStatus,
}

/// Outcome of a `command_lifecycle` update on the conversation and its bottom queue dock.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LifecycleEffect {
    /// A queued prompt moved into `entries`.
    pub promoted: bool,
    /// An open inline editor closed because the prompt was picked up or cancelled.
    pub editor_closed: bool,
}

#[derive(Debug, Clone)]
pub enum Body {
    User {
        text: String,
        prompt: Option<PromptId>,
        delivery: Option<Delivery>,
    },
    Assistant(String),
    Thinking {
        text: String,
        expanded: bool,
    },
    Tool {
        tool: Tool,
        expanded: bool,
    },
    /// Beside Claude's tool calls, never folded into their runs, and not ended with a turn:
    /// it runs beside the turns.
    Shell {
        shell: Shell,
        expanded: bool,
    },
    /// An image the user sent.
    Image(ImageKey),
    /// A message another session sent, by the name it gave, if any.
    Peer {
        from: Option<String>,
        text: String,
    },
    Info(String),
    /// Where `/compact` replaced the conversation before with its summary, which unfolds here.
    Compacted {
        summary: String,
        expanded: bool,
    },
    Error(String),
    /// The end of a turn of the conversation shown.
    TurnEnd(TurnEnd),
}

/// A turn as it ended: its number in the conversation shown, how long it took, the tokens it
/// sent and got, and what it changed in the session's folder, once the daemon says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnEnd {
    pub number: usize,
    pub duration_ms: Option<u64>,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub changed: Option<crate::changes::Summary>,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub body: Body,
    /// Made by a subagent (its messages carry the tool call that started it).
    pub nested: bool,
}

impl Entry {
    /// Returns what copying the whole entry takes: a message's Markdown, a tool call's whole
    /// output.
    pub fn copy_text(&self) -> &str {
        match &self.body {
            Body::User { text, .. }
            | Body::Assistant(text)
            | Body::Info(text)
            | Body::Error(text)
            | Body::Thinking { text, .. }
            | Body::Peer { text, .. }
            | Body::Compacted { summary: text, .. } => text,
            Body::Tool { tool, .. } => &tool.output,
            Body::Shell { shell, .. } => &shell.output,
            Body::Image(_) | Body::TurnEnd(_) => "",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Reset,
    Pushed(usize),
    /// Only the text grew (streaming).
    Grew(usize),
    Updated(usize),
}

#[derive(Debug, Default)]
pub struct Chat {
    pub entries: Vec<Entry>,
    changes: Vec<Change>,
    tools: HashMap<ToolUseId, usize>,
    /// Streamed content blocks: (message, block index) → entry.
    blocks: HashMap<(MessageId, u64), usize>,
    /// Messages seen as stream events: their complete copies only add tool input.
    streamed: HashSet<MessageId>,
    /// The message being streamed, by subagent (`None` for the main conversation).
    current: HashMap<Option<ToolUseId>, MessageId>,
    /// Images come since the window last took them, to be decoded for showing.
    new_images: Vec<(ImageKey, ImageBytes)>,
    /// Prompts sent while a turn was running, pinned above the composer until picked up.
    pub queued: Vec<QueuedPrompt>,
    /// The queued prompt currently being edited inline in the bottom dock, if any.
    pub editing_queued: Option<PromptId>,
}

/// Where messages come from: the process as it runs, or a saved transcript, where the user's
/// own prompts are among them. A transcript's call without a result runs until a later prompt
/// or an interruption shows it was cut off; a session that runs nowhere ends its last turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Live,
    Transcript,
}

/// What the text of a user message is: a prompt, or one of the wrappers Claude Code puts its
/// own doings in.
#[derive(Debug, PartialEq, Eq)]
pub enum UserText<'a> {
    Prompt(&'a str),
    Command {
        name: &'a str,
        args: &'a str,
    },
    /// A shell command the user ran with `!`.
    Shell(&'a str),
    /// How a `!` command ended. No `stdout` is a command Claude Code didn't run, its `stderr`
    /// saying why; the terminal saves no exit code.
    ShellOutput {
        stdout: Option<&'a str>,
        stderr: &'a str,
        exit_code: Option<&'a str>,
    },
    /// A slash command's output.
    Stdout(&'a str),
    Stderr(&'a str),
    Interrupted,
    /// Caveats, system reminders, task notifications: meant for the model.
    ForModel,
    Empty,
}

/// How Claude Code's own texts for the model start, as its transcripts of 2026-11 have them
/// without `isMeta`, or with it. Any other text is the user's, `<` or not.
const FOR_MODEL: [&str; 4] = [
    "<task-notification>",
    "<system-reminder>",
    "<local-command-caveat>",
    "<fork-boilerplate>",
];

impl<'a> UserText<'a> {
    /// Claude Code's wrappers count only at the start of the text, where it puts them; a prompt
    /// that quotes one stays a prompt.
    pub fn of(text: &'a str) -> Self {
        let text = text.trim();
        if text.is_empty() {
            Self::Empty
        } else if text.starts_with("[Request interrupted") {
            Self::Interrupted
        } else if text.starts_with("<bash-stdout>") || text.starts_with("<bash-stderr>") {
            Self::ShellOutput {
                stdout: between(text, "<bash-stdout>", "</bash-stdout>"),
                stderr: between(text, "<bash-stderr>", "</bash-stderr>").unwrap_or(""),
                exit_code: between(text, "<bash-exit-code>", "</bash-exit-code>"),
            }
        } else if text.starts_with("<local-command-stdout>")
            && let Some(output) = between(text, "<local-command-stdout>", "</local-command-stdout>")
        {
            Self::Stdout(output.trim())
        } else if text.starts_with("<local-command-stderr>")
            && let Some(output) = between(text, "<local-command-stderr>", "</local-command-stderr>")
        {
            Self::Stderr(output.trim())
        } else if (text.starts_with("<command-message>") || text.starts_with("<command-name>"))
            && let Some(name) = between(text, "<command-name>", "</command-name>")
        {
            let args = between(text, "<command-args>", "</command-args>").unwrap_or("");
            Self::Command { name, args }
        } else if text.starts_with("<bash-input>")
            && let Some(input) = between(text, "<bash-input>", "</bash-input>")
        {
            Self::Shell(input)
        } else if FOR_MODEL.iter().any(|tag| text.starts_with(tag)) {
            Self::ForModel
        } else {
            Self::Prompt(text)
        }
    }
}

impl Chat {
    /// Returns your newest non-cancelled message: its place in the conversation, and its text.
    pub fn last_prompt(&self) -> Option<(usize, &str)> {
        self.entries
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, entry)| {
                if let Body::User { text, delivery, .. } = &entry.body
                    && *delivery != Some(Delivery::Cancelled)
                {
                    Some((index, text.as_str()))
                } else {
                    None
                }
            })
    }

    pub fn take_changes(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.changes)
    }

    pub fn clear(&mut self) {
        *self = Chat::default();
        self.changes.push(Change::Reset);
    }

    /// Marks every entry changed, to be drawn again (in another font, say).
    pub fn touch_all(&mut self) {
        self.changes
            .extend((0..self.entries.len()).map(Change::Updated));
    }

    fn push(&mut self, body: Body, nested: bool) -> usize {
        let index = self.entries.len();
        self.entries.push(Entry { body, nested });
        self.changes.push(Change::Pushed(index));
        index
    }

    pub fn user(&mut self, text: impl Into<String>) {
        self.push(
            Body::User {
                text: text.into(),
                prompt: None,
                delivery: None,
            },
            false,
        );
    }

    /// Adds a live prompt the user just sent, marked as waiting until the agent acknowledges it.
    pub fn send_user(&mut self, prompt: PromptId, text: impl Into<String>) -> usize {
        self.push(
            Body::User {
                text: text.into(),
                prompt: Some(prompt),
                delivery: Some(Delivery::Waiting),
            },
            false,
        )
    }

    /// Stages a prompt sent while a turn is already running in the bottom queue dock until the
    /// agent picks it up.
    pub fn queue_user(&mut self, prompt: PromptId, text: impl Into<String>, images: Vec<Picture>) {
        self.queued.push(QueuedPrompt {
            id: prompt,
            text: text.into(),
            images,
            status: QueuedStatus::Sending,
        });
    }

    /// Updates a live prompt's delivery status from `command_lifecycle`.
    pub fn prompt_lifecycle(&mut self, prompt: PromptId, state: CommandState) -> LifecycleEffect {
        if let Some(position) = self.queued.iter().position(|item| item.id == prompt) {
            return self.queued_lifecycle(position, state);
        }
        let next = match state {
            CommandState::Queued => Delivery::Queued,
            CommandState::Started | CommandState::Completed => Delivery::Seen,
            CommandState::Cancelled => Delivery::Cancelled,
            CommandState::Other => return LifecycleEffect::default(),
        };
        let Some((index, entry)) = self.entries.iter_mut().enumerate().rev().find(
            |(_, entry)| matches!(entry.body, Body::User { prompt: Some(id), .. } if id == prompt),
        ) else {
            return LifecycleEffect::default();
        };
        let Body::User { delivery, .. } = &mut entry.body else {
            return LifecycleEffect::default();
        };
        // Never regress a prompt that was already seen back to queued.
        if next == Delivery::Queued && *delivery == Some(Delivery::Seen) {
            return LifecycleEffect::default();
        }
        if *delivery != Some(next) {
            *delivery = Some(next);
            self.changes.push(Change::Updated(index));
        }
        LifecycleEffect::default()
    }

    fn queued_lifecycle(&mut self, position: usize, state: CommandState) -> LifecycleEffect {
        let mut effect = LifecycleEffect::default();
        match state {
            CommandState::Queued => {
                if let Some(item) = self.queued.get_mut(position)
                    && item.status == QueuedStatus::Sending
                {
                    item.status = QueuedStatus::Queued;
                }
            }
            CommandState::Started | CommandState::Completed => {
                let item = self.queued.remove(position);
                if self.editing_queued == Some(item.id) {
                    self.editing_queued = None;
                    effect.editor_closed = true;
                }
                self.user_images(&item.images);
                if !item.text.is_empty() {
                    self.push(
                        Body::User {
                            text: item.text,
                            prompt: Some(item.id),
                            delivery: Some(Delivery::Seen),
                        },
                        false,
                    );
                }
                effect.promoted = true;
            }
            CommandState::Cancelled => {
                let Some(item) = self.queued.get_mut(position) else {
                    return effect;
                };
                if self.editing_queued == Some(item.id) {
                    self.editing_queued = None;
                    effect.editor_closed = true;
                }
                if item.status == QueuedStatus::Cancelling {
                    self.queued.remove(position);
                } else {
                    item.status = QueuedStatus::NotSent;
                }
            }
            CommandState::Other => {}
        }
        effect
    }

    /// Marks `prompt` as seen if it was still waiting or queued (used when a turn finishes
    /// without an explicit `command_lifecycle` event).
    pub fn mark_prompt_seen(&mut self, prompt: PromptId) -> LifecycleEffect {
        self.prompt_lifecycle(prompt, CommandState::Started)
    }

    /// Updates the text of a live queued prompt once the ACP adapter confirms the edit.
    pub fn update_queued_prompt(&mut self, prompt: PromptId, new_text: String) -> bool {
        if let Some(item) = self.queued.iter_mut().find(|item| item.id == prompt) {
            if item.text != new_text {
                item.text = new_text;
            }
            return true;
        }
        let Some((index, entry)) = self.entries.iter_mut().enumerate().rev().find(
            |(_, entry)| matches!(entry.body, Body::User { prompt: Some(id), .. } if id == prompt),
        ) else {
            return false;
        };
        let Body::User { text, .. } = &mut entry.body else {
            return false;
        };
        if *text != new_text {
            *text = new_text;
            self.changes.push(Change::Updated(index));
        }
        true
    }

    /// Marks any still-waiting or queued prompts as not sent / cancelled (for example when the
    /// session process exits before picking them up).
    pub fn cancel_waiting_prompts(&mut self) -> bool {
        let mut editor_closed = false;
        self.queued
            .retain(|item| item.status != QueuedStatus::Cancelling);
        for item in &mut self.queued {
            if item.status.is_pending() {
                item.status = QueuedStatus::NotSent;
                if self.editing_queued == Some(item.id) {
                    self.editing_queued = None;
                    editor_closed = true;
                }
            }
        }
        for (index, entry) in self.entries.iter_mut().enumerate() {
            if let Body::User { delivery, .. } = &mut entry.body
                && delivery.is_some_and(Delivery::is_pending)
            {
                *delivery = Some(Delivery::Cancelled);
                self.changes.push(Change::Updated(index));
            }
        }
        editor_closed
    }

    /// Opens the inline editor for queued prompt `prompt`, if it is still pending.
    pub fn start_edit_queued(&mut self, prompt: PromptId) {
        if self.editable_queued(prompt).is_none() {
            return;
        }
        self.editing_queued = Some(prompt);
    }

    /// Closes any active inline queued-prompt editor.
    pub fn cancel_edit_queued(&mut self) -> bool {
        self.editing_queued.take().is_some()
    }

    /// Returns the text of queued prompt `prompt` if it is still pending pickup.
    pub fn editable_queued(&self, prompt: PromptId) -> Option<&str> {
        self.queued
            .iter()
            .find(|item| item.id == prompt && item.status.is_pending())
            .map(|item| item.text.as_str())
    }

    /// Returns the id of the newest pending queued prompt, if any.
    pub fn last_editable_queued(&self) -> Option<PromptId> {
        self.queued
            .iter()
            .rev()
            .find(|item| item.status.is_pending())
            .map(|item| item.id)
    }

    /// Marks a pending queued prompt as cancelling (while waiting for ACP confirmation) or
    /// removes a `NotSent` item immediately. Returns `true` if a cancel command should be sent to
    /// the ACP process.
    pub fn begin_cancel_queued(&mut self, prompt: PromptId) -> bool {
        let Some(position) = self.queued.iter().position(|item| item.id == prompt) else {
            return false;
        };
        if self.editing_queued == Some(prompt) {
            self.editing_queued = None;
        }
        let Some(item) = self.queued.get_mut(position) else {
            return false;
        };
        match item.status {
            QueuedStatus::NotSent => {
                self.queued.remove(position);
                false
            }
            QueuedStatus::Sending | QueuedStatus::Queued => {
                item.status = QueuedStatus::Cancelling;
                true
            }
            QueuedStatus::Cancelling => false,
        }
    }

    /// Takes a `NotSent` queued prompt out of the dock, or marks a pending ACP item as cancelling
    /// and clones its text and images so they can be restored to the composer. Returns
    /// `(text, images, send_cancel)`.
    pub fn take_for_restore(&mut self, prompt: PromptId) -> Option<(String, Vec<Picture>, bool)> {
        let position = self.queued.iter().position(|item| item.id == prompt)?;
        if self.editing_queued == Some(prompt) {
            self.editing_queued = None;
        }
        let item = self.queued.get_mut(position)?;
        match item.status {
            QueuedStatus::NotSent => {
                let item = self.queued.remove(position);
                Some((item.text, item.images, false))
            }
            QueuedStatus::Sending | QueuedStatus::Queued => {
                let text = item.text.clone();
                let images = item.images.clone();
                item.status = QueuedStatus::Cancelling;
                Some((text, images, true))
            }
            QueuedStatus::Cancelling => None,
        }
    }

    /// Adds a message another session sent: its `body`, or the whole text Claude was given for
    /// one that came without an envelope.
    pub fn peer_message(&mut self, message: &UserMessage, from: Option<&str>, body: Option<&str>) {
        let text = body.map_or_else(|| tools::result_text(Some(&message.content)), str::to_owned);
        self.push(
            Body::Peer {
                from: from.map(str::to_owned),
                text,
            },
            false,
        );
    }

    pub fn info(&mut self, text: impl Into<String>) {
        self.push(Body::Info(text.into()), false);
    }

    /// Marks where `/compact` replaced the conversation before; its summary comes next.
    pub fn compacted(&mut self) {
        self.push(
            Body::Compacted {
                summary: String::new(),
                expanded: false,
            },
            false,
        );
    }

    /// Adds the summary `/compact` left, under its mark, or on its own if no mark came first.
    pub fn compact_summary(&mut self, text: &str) {
        if !self.summarise_compaction(text) {
            self.push(
                Body::Compacted {
                    summary: text.to_owned(),
                    expanded: false,
                },
                false,
            );
        }
    }

    /// Takes text Claude Code wrote in your place as the summary of a compaction just marked;
    /// any other such text isn't shown, as Claude Code's own app doesn't show it.
    pub fn synthetic(&mut self, text: &str) {
        self.summarise_compaction(text);
    }

    /// Fills the summary of a compaction marked last, if it has none yet.
    fn summarise_compaction(&mut self, text: &str) -> bool {
        let last = self.entries.len().saturating_sub(1);
        match self.entries.last_mut().map(|entry| &mut entry.body) {
            Some(Body::Compacted { summary, .. }) if summary.is_empty() => {
                text.clone_into(summary);
                self.changes.push(Change::Updated(last));
                true
            }
            Some(_) | None => false,
        }
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.push(Body::Error(text.into()), false);
    }

    fn push_tool(&mut self, id: &ToolUseId, call: Call, state: ToolState, nested: bool) -> usize {
        let expanded = call.opens_expanded();
        let tool = Tool {
            call,
            partial_input: String::new(),
            output: String::new(),
            images: Vec::new(),
            state,
        };
        let index = self.push(Body::Tool { tool, expanded }, nested);
        self.tools.insert(id.clone(), index);
        index
    }

    /// Shows the tool call a permission request is about, with the input asked about, so the
    /// card shows what you approve. The call is added if the stream hasn't shown it, and takes
    /// the asked input if it differs from what streamed, as a hook may have changed it. An ACP
    /// agent's call shows as the agent gave it, which is what it asks about.
    pub fn show_asked(&mut self, id: &ToolUseId, name: &ToolName, input: &Value) {
        match self.tool_mut(id) {
            Some((index, tool)) => {
                if let Call::Named { input: shown, .. } = &mut tool.call
                    && shown != input
                {
                    shown.clone_from(input);
                    self.changes.push(Change::Updated(index));
                }
            }
            None => {
                let call = Call::Named {
                    name: name.clone(),
                    input: input.clone(),
                };
                self.push_tool(id, call, ToolState::Running, false);
            }
        }
    }

    /// Adds or updates an ACP agent's tool call, with its result once it ended. A call you
    /// denied stays denied, however the agent ends it.
    pub fn acp_call(&mut self, id: &ToolUseId, call: &AcpCall, parent: Option<&ToolUseId>) {
        let state_after = |state| match (call.status, state) {
            (_, ToolState::Denied) => ToolState::Denied,
            (AcpStatus::Completed, _) => ToolState::Done,
            (AcpStatus::Failed, _) => ToolState::Failed,
            (AcpStatus::Pending | AcpStatus::InProgress, ToolState::Streaming) => {
                ToolState::Running
            }
            (AcpStatus::Pending | AcpStatus::InProgress, state) => state,
        };
        let output = call.output.clone().unwrap_or_default();
        match self.tool_mut(id) {
            Some((index, tool)) => {
                let state = state_after(tool.state);
                if matches!(&tool.call, Call::Acp(shown) if shown == call) && tool.state == state {
                    return;
                }
                tool.call = Call::Acp(call.clone());
                tool.output = output;
                tool.state = state;
                self.changes.push(Change::Updated(index));
            }
            None => {
                let shown = Call::Acp(call.clone());
                let state = state_after(ToolState::Running);
                self.push_tool(id, shown, state, parent.is_some());
                if let Some((_, tool)) = self.tool_mut(id) {
                    tool.output = output;
                }
            }
        }
    }

    /// Returns where the call's card is in the conversation.
    pub fn tool_index(&self, id: &ToolUseId) -> Option<usize> {
        self.tools.get(id).copied()
    }

    fn tool_mut(&mut self, id: &ToolUseId) -> Option<(usize, &mut Tool)> {
        let index = *self.tools.get(id)?;
        match &mut self.entries.get_mut(index)?.body {
            Body::Tool { tool, .. } => Some((index, tool)),
            Body::User { .. }
            | Body::Assistant(_)
            | Body::Thinking { .. }
            | Body::Shell { .. }
            | Body::Image(_)
            | Body::Peer { .. }
            | Body::Info(_)
            | Body::Compacted { .. }
            | Body::Error(_)
            | Body::TurnEnd(_) => None,
        }
    }

    /// Adds the images you sent from the composer, each a row of its own.
    pub fn user_images(&mut self, pictures: &[Picture]) {
        for picture in pictures {
            let key = ImageKey::of(&picture.bytes);
            self.new_images
                .push((key, ImageBytes::Sent(picture.bytes.clone())));
            self.push(Body::Image(key), false);
        }
    }

    /// Takes the images that came since the last call, to be decoded for showing.
    pub fn take_images(&mut self) -> Vec<(ImageKey, ImageBytes)> {
        std::mem::take(&mut self.new_images)
    }

    /// Redraws the rows showing image `key`, once its pixels came or it can't be shown.
    pub fn image_shown(&mut self, key: ImageKey) {
        for (index, entry) in self.entries.iter().enumerate() {
            let shows = match &entry.body {
                Body::Image(shown) => *shown == key,
                Body::Tool { tool, .. } => tool.images.contains(&key),
                Body::User { .. }
                | Body::Assistant(_)
                | Body::Thinking { .. }
                | Body::Shell { .. }
                | Body::Peer { .. }
                | Body::Info(_)
                | Body::Compacted { .. }
                | Body::Error(_)
                | Body::TurnEnd(_) => false,
            };
            if shows {
                self.changes.push(Change::Updated(index));
            }
        }
    }

    /// Returns the images the conversation shows.
    pub fn image_keys(&self) -> HashSet<ImageKey> {
        self.entries
            .iter()
            .flat_map(|entry| match &entry.body {
                Body::Image(key) => std::slice::from_ref(key),
                Body::Tool { tool, .. } => tool.images.as_slice(),
                Body::User { .. }
                | Body::Assistant(_)
                | Body::Thinking { .. }
                | Body::Shell { .. }
                | Body::Peer { .. }
                | Body::Info(_)
                | Body::Compacted { .. }
                | Body::Error(_)
                | Body::TurnEnd(_) => &[],
            })
            .copied()
            .collect()
    }

    /// Adds a `!` command as Claude Code echoed it, running until its output comes. Its card
    /// opens, as the command was run to see what it prints.
    fn shell(&mut self, input: &str) {
        let shell = Shell {
            command: unescaped(input),
            output: String::new(),
            state: ShellState::Running,
        };
        self.push(
            Body::Shell {
                shell,
                expanded: true,
            },
            false,
        );
    }

    /// Ends the latest `!` command running. One runs at a time, and one refused meanwhile is
    /// told of at once, before the one running ends. `stdout` is `None` for a command that
    /// wasn't run, and `stderr` says why.
    fn shell_ended(&mut self, stdout: Option<&str>, stderr: &str, exit_code: Option<&str>) {
        let state = match (stdout, exit_code.map(str::trim)) {
            (Some(_), None | Some("0")) => ShellState::Done,
            (Some(_), Some("130")) if stderr.trim() == "[interrupted]" => ShellState::Stopped,
            (None, _) | (Some(_), Some(_)) => ShellState::Failed,
        };
        let mut output: Vec<String> = [stdout.unwrap_or(""), stderr]
            .into_iter()
            .map(|text| strip_ansi(&unescaped(text.trim_end())))
            .filter(|text| !text.is_empty())
            .collect();
        if let (ShellState::Failed, Some(code)) = (state, exit_code) {
            output.push(format!("Exit code {}", code.trim()));
        }
        let output = output.join("\n");
        let running = self
            .entries
            .iter_mut()
            .enumerate()
            .rev()
            .find_map(|(index, entry)| match &mut entry.body {
                Body::Shell { shell, .. } if shell.state == ShellState::Running => {
                    Some((index, shell))
                }
                Body::Shell { .. }
                | Body::User { .. }
                | Body::Assistant(_)
                | Body::Thinking { .. }
                | Body::Tool { .. }
                | Body::Image(_)
                | Body::Peer { .. }
                | Body::Info(_)
                | Body::Compacted { .. }
                | Body::Error(_)
                | Body::TurnEnd(_) => None,
            });
        match running {
            Some((index, shell)) => {
                shell.output = output;
                shell.state = state;
                self.changes.push(Change::Updated(index));
            }
            None if output.is_empty() => {}
            None if state == ShellState::Failed => self.error(output),
            None => self.info(output),
        }
    }

    pub fn shell_running(&self) -> bool {
        self.entries.iter().any(|entry| {
            matches!(&entry.body, Body::Shell { shell, .. } if shell.state == ShellState::Running)
        })
    }

    /// Ends the `!` commands still running, after their process ended or their session was
    /// saved without their end.
    pub fn stop_shells(&mut self) {
        for (index, entry) in self.entries.iter_mut().enumerate() {
            if let Body::Shell { shell, .. } = &mut entry.body
                && shell.state == ShellState::Running
            {
                shell.state = ShellState::Stopped;
                self.changes.push(Change::Updated(index));
            }
        }
    }

    pub fn set_tool_state(&mut self, id: &ToolUseId, state: ToolState) {
        if let Some((index, tool)) = self.tool_mut(id)
            && tool.state != state
        {
            tool.state = state;
            self.changes.push(Change::Updated(index));
        }
    }

    /// Marks what never finished in the turn as cut off.
    pub fn end_turn(&mut self) {
        for (index, entry) in self.entries.iter_mut().enumerate() {
            if let Body::Tool { tool, .. } = &mut entry.body
                && matches!(
                    tool.state,
                    ToolState::Streaming | ToolState::Running | ToolState::Awaiting
                )
            {
                tool.state = ToolState::Cancelled;
                self.changes.push(Change::Updated(index));
            }
        }
    }

    /// Adds a line under a turn that ended, numbered by the messages that started turns: your
    /// prompts and other sessions' messages, the saved transcript's among them.
    pub fn turn_ended(&mut self, duration_ms: Option<u64>, tokens_in: u64, tokens_out: u64) {
        let number = self
            .entries
            .iter()
            .filter(|entry| {
                !entry.nested && matches!(entry.body, Body::User { .. } | Body::Peer { .. })
            })
            .count()
            .max(1);
        self.push(
            Body::TurnEnd(TurnEnd {
                number,
                duration_ms,
                tokens_in,
                tokens_out,
                changed: None,
            }),
            false,
        );
    }

    /// Adds what the last turn changed in the session's folder, as the daemon says after it
    /// ended.
    pub fn turn_changed(&mut self, summary: crate::changes::Summary) {
        let last = self
            .entries
            .iter_mut()
            .enumerate()
            .rev()
            .find_map(|(index, entry)| match &mut entry.body {
                Body::TurnEnd(turn) => Some((index, turn)),
                Body::User { .. }
                | Body::Assistant(_)
                | Body::Thinking { .. }
                | Body::Tool { .. }
                | Body::Shell { .. }
                | Body::Image(_)
                | Body::Peer { .. }
                | Body::Info(_)
                | Body::Compacted { .. }
                | Body::Error(_) => None,
            });
        if let Some((index, turn)) = last {
            turn.changed = Some(summary);
            self.changes.push(Change::Updated(index));
        }
    }

    pub fn toggle(&mut self, index: usize) {
        let Some(entry) = self.entries.get_mut(index) else {
            return;
        };
        match &mut entry.body {
            Body::Thinking { expanded, .. }
            | Body::Tool { expanded, .. }
            | Body::Shell { expanded, .. }
            | Body::Compacted { expanded, .. } => *expanded = !*expanded,
            Body::User { .. }
            | Body::Assistant(_)
            | Body::Image(_)
            | Body::Peer { .. }
            | Body::Info(_)
            | Body::Error(_)
            | Body::TurnEnd(_) => return,
        }
        self.changes.push(Change::Updated(index));
    }

    fn grow(&mut self, slot: &(MessageId, u64), text: &str) {
        let Some(&index) = self.blocks.get(slot) else {
            return;
        };
        if let Some(Entry {
            body: Body::Assistant(body) | Body::Thinking { text: body, .. },
            ..
        }) = self.entries.get_mut(index)
        {
            body.push_str(text);
            self.changes.push(Change::Grew(index));
        }
    }

    /// Takes a piece of what an ACP agent says: it goes on with the message shown last, or
    /// starts one.
    pub fn agent_message_chunk(&mut self, text: &str) {
        let last = self.entries.len().checked_sub(1);
        if let Some(Entry {
            body: Body::Assistant(said),
            nested: false,
        }) = self.entries.last_mut()
            && let Some(last) = last
        {
            said.push_str(text);
            self.changes.push(Change::Grew(last));
        } else if !text.is_empty() {
            self.push(Body::Assistant(text.to_owned()), false);
        }
    }

    /// Takes a piece of what an ACP agent thinks: it goes on with the thought shown last, or
    /// starts one.
    pub fn agent_thought_chunk(&mut self, text: &str) {
        let last = self.entries.len().checked_sub(1);
        if let Some(Entry {
            body: Body::Thinking { text: thought, .. },
            nested: false,
        }) = self.entries.last_mut()
            && let Some(last) = last
        {
            thought.push_str(text);
            self.changes.push(Change::Grew(last));
        } else if !text.is_empty() {
            let body = Body::Thinking {
                text: text.to_owned(),
                expanded: false,
            };
            self.push(body, false);
        }
    }

    /// Takes a raw API stream event, from `--include-partial-messages`.
    pub fn stream_event(&mut self, event: &StreamEvent, parent: Option<&ToolUseId>) {
        let key = parent.cloned();
        let nested = parent.is_some();
        match event {
            StreamEvent::MessageStart { message } => {
                self.streamed.insert(message.id.clone());
                self.current.insert(key, message.id.clone());
            }
            StreamEvent::ContentBlockStart {
                index,
                content_block,
            } => {
                let Some(message) = self.current.get(&key).cloned() else {
                    return;
                };
                let entry = match content_block {
                    ContentBlock::Text { text } => {
                        Some(self.push(Body::Assistant(text.clone()), nested))
                    }
                    ContentBlock::ToolUse { id, name, .. }
                    | ContentBlock::ServerToolUse { id, name, .. } => {
                        let call = Call::Named {
                            name: name.clone(),
                            input: Value::Object(Map::new()),
                        };
                        Some(self.push_tool(id, call, ToolState::Streaming, nested))
                    }
                    // Thinking gets an entry once it has text: often it arrives redacted.
                    ContentBlock::Thinking { .. }
                    | ContentBlock::ToolResult { .. }
                    | ContentBlock::Image { .. }
                    | ContentBlock::Other => None,
                };
                if let Some(entry) = entry {
                    self.blocks.insert((message, *index), entry);
                }
            }
            StreamEvent::ContentBlockDelta { index, delta } => {
                let Some(message) = self.current.get(&key).cloned() else {
                    return;
                };
                let slot = (message, *index);
                match delta {
                    Delta::Text { text } => self.grow(&slot, text),
                    Delta::Thinking { thinking } if !thinking.is_empty() => {
                        if !self.blocks.contains_key(&slot) {
                            let body = Body::Thinking {
                                text: String::new(),
                                expanded: false,
                            };
                            let entry = self.push(body, nested);
                            self.blocks.insert(slot.clone(), entry);
                        }
                        self.grow(&slot, thinking);
                    }
                    Delta::InputJson { partial_json } => {
                        if let Some(&entry) = self.blocks.get(&slot)
                            && let Some(Entry {
                                body: Body::Tool { tool, .. },
                                ..
                            }) = self.entries.get_mut(entry)
                        {
                            tool.partial_input.push_str(partial_json);
                        }
                    }
                    Delta::Thinking { .. } | Delta::Other => {}
                }
            }
            StreamEvent::ContentBlockStop { index } => {
                let Some(message) = self.current.get(&key).cloned() else {
                    return;
                };
                let Some(&entry) = self.blocks.get(&(message, *index)) else {
                    return;
                };
                if let Some(Entry {
                    body: Body::Tool { tool, .. },
                    ..
                }) = self.entries.get_mut(entry)
                {
                    match serde_json::from_str(&tool.partial_input) {
                        Ok(streamed) => {
                            if let Call::Named { input, .. } = &mut tool.call {
                                *input = streamed;
                            }
                        }
                        Err(error) => {
                            tracing::debug!(%error, "a streamed tool input that doesn't parse");
                        }
                    }
                    if tool.state == ToolState::Streaming {
                        tool.state = ToolState::Running;
                    }
                    self.changes.push(Change::Updated(entry));
                }
            }
            StreamEvent::Other => {}
        }
    }

    /// Takes a complete assistant message, of one content block as the CLI sends them.
    pub fn assistant_message(&mut self, message: &ApiMessage, parent: Option<&ToolUseId>) {
        let nested = parent.is_some();
        let streamed = self.streamed.contains(&message.id);
        for block in &message.content {
            match block {
                ContentBlock::Text { text } if !streamed && !text.trim().is_empty() => {
                    self.push(Body::Assistant(text.clone()), nested);
                }
                ContentBlock::Thinking { thinking } if !streamed && !thinking.trim().is_empty() => {
                    let body = Body::Thinking {
                        text: thinking.clone(),
                        expanded: false,
                    };
                    self.push(body, nested);
                }
                ContentBlock::ToolUse { id, name, input }
                | ContentBlock::ServerToolUse { id, name, input } => match self.tool_mut(id) {
                    Some((index, tool)) => {
                        if let Call::Named { input: shown, .. } = &mut tool.call {
                            shown.clone_from(input);
                        }
                        if tool.state == ToolState::Streaming {
                            tool.state = ToolState::Running;
                        }
                        self.changes.push(Change::Updated(index));
                    }
                    None => {
                        let call = Call::Named {
                            name: name.clone(),
                            input: input.clone(),
                        };
                        self.push_tool(id, call, ToolState::Running, nested);
                    }
                },
                ContentBlock::Text { .. }
                | ContentBlock::Thinking { .. }
                | ContentBlock::ToolResult { .. }
                | ContentBlock::Image { .. }
                | ContentBlock::Other => {}
            }
        }
    }

    /// Takes a user-role message: a tool's result, an interruption, what a slash command
    /// printed, or in a transcript a prompt.
    pub fn user_message(&mut self, message: &UserMessage, origin: Origin) {
        match &message.content {
            UserContent::Text(text) => self.user_text(text, origin),
            UserContent::Blocks(blocks) => {
                for block in blocks {
                    match block {
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                        } => self.tool_result(tool_use_id, content.as_ref(), *is_error),
                        ContentBlock::Text { text } => self.user_text(text, origin),
                        ContentBlock::Image { source } => match received(source.as_ref()) {
                            Some((key, bytes)) => {
                                self.new_images.push((key, bytes));
                                self.push(Body::Image(key), false);
                            }
                            None => self.user("[image]"),
                        },
                        ContentBlock::Thinking { .. }
                        | ContentBlock::ToolUse { .. }
                        | ContentBlock::ServerToolUse { .. }
                        | ContentBlock::Other => {}
                    }
                }
            }
        }
    }

    /// Adds a tool's result; a card with images in it opens to show them.
    fn tool_result(&mut self, id: &ToolUseId, content: Option<&UserContent>, failed: bool) {
        let images: Vec<(ImageKey, ImageBytes)> = match content {
            Some(UserContent::Blocks(blocks)) => blocks
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Image { source } => received(source.as_ref()),
                    ContentBlock::Text { .. }
                    | ContentBlock::Thinking { .. }
                    | ContentBlock::ToolUse { .. }
                    | ContentBlock::ServerToolUse { .. }
                    | ContentBlock::ToolResult { .. }
                    | ContentBlock::Other => None,
                })
                .collect(),
            Some(UserContent::Text(_)) | None => Vec::new(),
        };
        let Some(index) = self.tools.get(id).copied() else {
            return;
        };
        let Some(Entry {
            body: Body::Tool { tool, expanded },
            ..
        }) = self.entries.get_mut(index)
        else {
            return;
        };
        let output = tools::result_text(content);
        // A saved session has no answer of the window's to tell a denied call by, only the
        // text Claude Code gave Claude for it.
        let rejected = output.starts_with(DENIED);
        // Of a denial, the card shows only what the user said with it.
        tool.output = match output.strip_prefix(DENIED_SAYING) {
            Some(said) => said.to_owned(),
            None if output == DENIED_STOP => String::new(),
            None => output,
        };
        tool.state = match (failed, tool.state) {
            (true, ToolState::Denied) => ToolState::Denied,
            (true, _) if rejected => ToolState::Denied,
            (true, _) => ToolState::Failed,
            (false, _) => ToolState::Done,
        };
        if !images.is_empty() {
            tool.images = images.iter().map(|(key, _)| *key).collect();
            *expanded = true;
            self.new_images.extend(images);
        }
        self.changes.push(Change::Updated(index));
    }

    fn user_text(&mut self, text: &str, origin: Origin) {
        let shown = UserText::of(text);
        if origin == Origin::Transcript
            && matches!(shown, UserText::Interrupted | UserText::Prompt(_))
        {
            self.end_turn();
        }
        match shown {
            UserText::Interrupted => self.info("Interrupted"),
            UserText::Stdout(output) if !output.is_empty() => self.info(strip_ansi(output)),
            UserText::Stderr(output) if !output.is_empty() => self.error(strip_ansi(output)),
            UserText::Command { name, args } => self.user(format!("{name} {args}").trim()),
            UserText::Shell(input) => self.shell(input),
            UserText::ShellOutput {
                stdout,
                stderr,
                exit_code,
            } => self.shell_ended(stdout, stderr, exit_code),
            UserText::Prompt(text) => match origin {
                Origin::Transcript => self.user(text),
                Origin::Live => self.info(text),
            },
            UserText::Stdout(_) | UserText::Stderr(_) | UserText::ForModel | UserText::Empty => {}
        }
    }

    /// Makes a conversation of a saved session's messages, to show in place of the current one.
    pub fn from_transcript(lines: &[TranscriptLine]) -> Self {
        let mut chat = Self::default();
        chat.replay(lines);
        chat.stop_shells();
        // Loading built every row: the window rebuilds once instead.
        chat.changes = vec![Change::Reset];
        chat
    }

    /// Adds more of a saved session's messages after those shown, as a session running
    /// elsewhere writes them.
    pub fn replay(&mut self, lines: &[TranscriptLine]) {
        for line in lines {
            match line {
                TranscriptLine::User {
                    message,
                    is_sidechain: false,
                    origin: Some(MessageOrigin::Peer { name, body }),
                    ..
                } => self.peer_message(message, name.as_deref(), body.as_deref()),
                TranscriptLine::User {
                    message,
                    is_sidechain: false,
                    is_compact_summary: true,
                    ..
                } => self.compact_summary(&tools::result_text(Some(&message.content))),
                TranscriptLine::User {
                    message,
                    is_meta: false,
                    is_sidechain: false,
                    ..
                } => self.user_message(message, Origin::Transcript),
                TranscriptLine::Assistant {
                    message,
                    is_sidechain: false,
                } => self.assistant_message(message, None),
                TranscriptLine::System(System::CompactBoundary) => self.compacted(),
                TranscriptLine::User { .. }
                | TranscriptLine::Assistant { .. }
                | TranscriptLine::System(_)
                | TranscriptLine::CustomTitle { .. }
                | TranscriptLine::AiTitle { .. }
                | TranscriptLine::Summary { .. }
                | TranscriptLine::WorktreeState { .. }
                | TranscriptLine::Other => {}
            }
        }
    }
}

/// Returns an image a message holds, if it holds its bytes rather than, say, a link.
fn received(source: Option<&ReceivedImage>) -> Option<(ImageKey, ImageBytes)> {
    match source? {
        ReceivedImage::Base64 { data } => Some((
            ImageKey::of(data.as_bytes()),
            ImageBytes::Base64(data.clone()),
        )),
        ReceivedImage::Other => None,
    }
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = text.find(open)? + open.len();
    let rest = text.get(start..)?;
    Some(
        rest.find(close)
            .and_then(|end| rest.get(..end))
            .unwrap_or(rest),
    )
}

/// Unescapes the text of a `!` row. Claude Code escapes `&`, `<` and `>` in it, so that what a
/// command printed can't close the row's tags.
fn unescaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('&') {
        out.push_str(before);
        let (character, after) = [("lt;", '<'), ("gt;", '>'), ("amp;", '&')]
            .into_iter()
            .find_map(|(entity, character)| Some((character, after.strip_prefix(entity)?)))
            .unwrap_or(('&', after));
        out.push(character);
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Strips a terminal's escape sequences from what a command printed.
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character != '\u{1b}' {
            out.push(character);
        } else if chars.peek() == Some(&'[') {
            chars.next();
            for code in chars.by_ref() {
                if code.is_ascii_alphabetic() {
                    break;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_prompt_that_starts_with_a_tag_is_a_prompt() {
        for prompt in [
            "<Esc> doesn't close the menu",
            "<pasted_content>a log</pasted_content> what does this say?",
            "Why does <command-name>/clear</command-name> show up in my transcript?",
            "Print <bash-input>ls</bash-input> literally",
        ] {
            assert_eq!(UserText::of(prompt), UserText::Prompt(prompt), "{prompt}");
        }
        for for_model in [
            "<task-notification><task-id>t1</task-id></task-notification>",
            "<system-reminder>Remember</system-reminder>",
            "<local-command-caveat>Caveat</local-command-caveat>",
            "<fork-boilerplate>You are a worker fork.</fork-boilerplate>",
        ] {
            assert_eq!(UserText::of(for_model), UserText::ForModel, "{for_model}");
        }
        assert_eq!(
            UserText::of(
                "<command-message>clear</command-message>\n<command-name>/clear</command-name>\n<command-args></command-args>"
            ),
            UserText::Command {
                name: "/clear",
                args: ""
            }
        );
        assert_eq!(
            UserText::of("<bash-input>ls</bash-input>"),
            UserText::Shell("ls")
        );
        assert_eq!(
            UserText::of("<local-command-stdout>Done</local-command-stdout>"),
            UserText::Stdout("Done")
        );
    }

    fn stream(chat: &mut Chat, event: Value) {
        let event: StreamEvent = serde_json::from_value(event).expect("a stream event");
        chat.stream_event(&event, None);
    }

    fn texts(chat: &Chat) -> Vec<&str> {
        chat.entries.iter().map(Entry::copy_text).collect()
    }

    fn first_tool(chat: &Chat) -> &Tool {
        match chat.entries.first().map(|entry| &entry.body) {
            Some(Body::Tool { tool, .. }) => tool,
            other => panic!("a tool call, not {other:?}"),
        }
    }

    #[test]
    fn the_last_prompt_is_the_users_newest_message() {
        let mut chat = Chat::default();
        chat.info("Started");
        assert_eq!(chat.last_prompt(), None);
        chat.user("first");
        chat.error("It failed");
        chat.user("second");
        chat.push(
            Body::Peer {
                from: Some("other-session".to_owned()),
                text: "from elsewhere".to_owned(),
            },
            false,
        );
        chat.info("Done");
        assert_eq!(chat.last_prompt(), Some((3, "second")));
    }

    #[test]
    fn streamed_text_is_not_duplicated_by_the_complete_message() {
        let mut chat = Chat::default();
        stream(
            &mut chat,
            json!({ "type": "message_start", "message": { "id": "m1" } }),
        );
        stream(
            &mut chat,
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "text", "text": "" },
            }),
        );
        for text in ["Hel", "lo"] {
            stream(
                &mut chat,
                json!({
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": { "type": "text_delta", "text": text },
                }),
            );
        }
        let message: ApiMessage = serde_json::from_value(json!({
            "id": "m1",
            "content": [{ "type": "text", "text": "Hello" }],
        }))
        .expect("a message");
        chat.assistant_message(&message, None);
        stream(
            &mut chat,
            json!({ "type": "content_block_stop", "index": 0 }),
        );
        assert_eq!(texts(&chat), ["Hello"]);
    }

    #[test]
    fn tool_calls_stream_their_input_then_take_their_result() {
        let mut chat = Chat::default();
        stream(
            &mut chat,
            json!({ "type": "message_start", "message": { "id": "m1" } }),
        );
        stream(
            &mut chat,
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": { "type": "tool_use", "id": "t1", "name": "Bash", "input": {} },
            }),
        );
        // The input arrives as pieces of its JSON text.
        let input = json!({ "command": "ls" });
        for piece in input.to_string().split_inclusive(':') {
            stream(
                &mut chat,
                json!({
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": { "type": "input_json_delta", "partial_json": piece },
                }),
            );
        }
        stream(
            &mut chat,
            json!({ "type": "content_block_stop", "index": 0 }),
        );
        let streamed = Call::Named {
            name: ToolName::Bash,
            input,
        };
        assert_eq!(first_tool(&chat).call, streamed);
        assert_eq!(first_tool(&chat).state, ToolState::Running);

        let result: UserMessage = serde_json::from_value(json!({
            "content": [{
                "type": "tool_result",
                "tool_use_id": "t1",
                "content": "a.txt",
                "is_error": false,
            }],
        }))
        .expect("a tool result");
        chat.user_message(&result, Origin::Live);
        assert_eq!(first_tool(&chat).output, "a.txt");
        assert_eq!(first_tool(&chat).state, ToolState::Done);
    }

    #[test]
    fn an_acp_call_ends_with_its_own_update() {
        let call = |status, output: Option<&str>| AcpCall {
            title: "wc -l notes.txt".to_owned(),
            kind: None,
            locations: Vec::new(),
            diffs: Vec::new(),
            input: None,
            status,
            output: output.map(str::to_owned),
        };
        let id = ToolUseId::from("c1".to_owned());
        let mut chat = Chat::default();
        chat.acp_call(&id, &call(AcpStatus::InProgress, None), None);
        assert_eq!(first_tool(&chat).state, ToolState::Running);
        chat.acp_call(&id, &call(AcpStatus::Completed, Some("3 notes.txt")), None);
        assert_eq!(
            (first_tool(&chat).state, first_tool(&chat).output.as_str()),
            (ToolState::Done, "3 notes.txt")
        );

        let mut chat = Chat::default();
        chat.acp_call(&id, &call(AcpStatus::Pending, None), None);
        chat.set_tool_state(&id, ToolState::Denied);
        chat.acp_call(&id, &call(AcpStatus::Failed, None), None);
        assert_eq!(first_tool(&chat).state, ToolState::Denied);
    }

    #[test]
    fn an_acp_agents_chunks_grow_what_they_continue() {
        let mut chat = Chat::default();
        chat.user("Count the lines");
        chat.agent_thought_chunk("Read");
        chat.agent_thought_chunk("ing.");
        chat.agent_message_chunk("");
        chat.agent_message_chunk("Let me ");
        chat.agent_message_chunk("count.");
        let call = AcpCall {
            title: "wc -l notes.txt".to_owned(),
            kind: None,
            locations: Vec::new(),
            diffs: Vec::new(),
            input: None,
            status: AcpStatus::Completed,
            output: None,
        };
        chat.acp_call(&ToolUseId::from("c1".to_owned()), &call, None);
        chat.agent_message_chunk("Three.");
        let shown: Vec<(&str, &str)> = chat
            .entries
            .iter()
            .map(|entry| match &entry.body {
                Body::User { text, .. } => ("user", text.as_str()),
                Body::Thinking { text, .. } => ("thought", text.as_str()),
                Body::Assistant(text) => ("said", text.as_str()),
                Body::Tool { tool, .. } => ("call", tool.output.as_str()),
                other @ (Body::Shell { .. }
                | Body::Image(_)
                | Body::Peer { .. }
                | Body::Info(_)
                | Body::Compacted { .. }
                | Body::Error(_)
                | Body::TurnEnd(_)) => panic!("not shown here: {other:?}"),
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("user", "Count the lines"),
                ("thought", "Reading."),
                ("said", "Let me count."),
                ("call", ""),
                ("said", "Three."),
            ]
        );
    }

    fn said(chat: &mut Chat, content: Value, origin: Origin) {
        let message = Map::from_iter([("content".to_owned(), content)]);
        let message: UserMessage =
            serde_json::from_value(Value::Object(message)).expect("a user message");
        chat.user_message(&message, origin);
    }

    fn shells(chat: &Chat) -> Vec<(&str, &str, ShellState)> {
        chat.entries
            .iter()
            .filter_map(|entry| match &entry.body {
                Body::Shell { shell, .. } => {
                    Some((shell.command.as_str(), shell.output.as_str(), shell.state))
                }
                Body::User { .. }
                | Body::Assistant(_)
                | Body::Thinking { .. }
                | Body::Tool { .. }
                | Body::Image(_)
                | Body::Peer { .. }
                | Body::Info(_)
                | Body::Compacted { .. }
                | Body::Error(_)
                | Body::TurnEnd(_) => None,
            })
            .collect()
    }

    #[test]
    fn shell_commands_run_until_their_output_comes() {
        let mut chat = Chat::default();
        said(
            &mut chat,
            json!("<bash-input>sleep 4; echo first</bash-input>"),
            Origin::Live,
        );
        assert!(chat.shell_running());
        said(
            &mut chat,
            json!("<bash-input>printf '&lt;b&gt;&amp;amp;&lt;/b&gt;\\n'; true</bash-input>"),
            Origin::Live,
        );
        said(
            &mut chat,
            json!("<bash-stderr>Not run: another '!' command is still running.</bash-stderr>"),
            Origin::Live,
        );
        assert!(chat.shell_running(), "the first still runs");
        chat.end_turn();
        assert!(chat.shell_running(), "a turn's end doesn't end it");
        said(
            &mut chat,
            json!(
                "<bash-stdout>first</bash-stdout><bash-stderr></bash-stderr><bash-exit-code>0</bash-exit-code>"
            ),
            Origin::Live,
        );
        assert!(!chat.shell_running());
        assert_eq!(
            shells(&chat),
            [
                ("sleep 4; echo first", "first", ShellState::Done),
                (
                    "printf '<b>&amp;</b>\\n'; true",
                    "Not run: another '!' command is still running.",
                    ShellState::Failed
                ),
            ]
        );
    }

    #[test]
    fn shell_commands_end_as_they_ended() {
        let mut chat = Chat::default();
        for (command, output) in [
            (
                "false",
                "<bash-stdout>out\nno newline</bash-stdout><bash-stderr>err &amp; more</bash-stderr><bash-exit-code>3</bash-exit-code>",
            ),
            (
                "sleep 20",
                "<bash-stdout></bash-stdout><bash-stderr>[interrupted]</bash-stderr><bash-exit-code>130</bash-exit-code>",
            ),
        ] {
            said(
                &mut chat,
                json!(format!("<bash-input>{command}</bash-input>")),
                Origin::Live,
            );
            said(&mut chat, json!(output), Origin::Live);
        }
        said(
            &mut chat,
            json!("<bash-input>swayimg</bash-input>"),
            Origin::Live,
        );
        chat.stop_shells();
        assert_eq!(
            shells(&chat),
            [
                (
                    "false",
                    "out\nno newline\nerr & more\nExit code 3",
                    ShellState::Failed
                ),
                ("sleep 20", "[interrupted]", ShellState::Stopped),
                ("swayimg", "", ShellState::Stopped),
            ]
        );
    }

    #[test]
    fn messages_from_other_sessions_show_who_sent_them() {
        let message = |content: &str| -> UserMessage {
            serde_json::from_value(json!({ "content": content })).expect("a user message")
        };
        let peers = |chat: &Chat| -> Vec<(Option<String>, String)> {
            chat.entries
                .iter()
                .map(|entry| {
                    let Body::Peer { from, text } = &entry.body else {
                        panic!("another session's message, not {:?}", entry.body);
                    };
                    (from.clone(), text.clone())
                })
                .collect()
        };
        let mut chat = Chat::default();
        chat.peer_message(
            &message("<cross-session-message from-name=\"b\">\nhi\n</cross-session-message>"),
            Some("b"),
            Some("hi"),
        );
        chat.peer_message(&message("[A message from c]\n\nhello"), None, None);
        assert_eq!(
            peers(&chat),
            [
                (Some("b".to_owned()), "hi".to_owned()),
                (None, "[A message from c]\n\nhello".to_owned()),
            ]
        );

        let lines: Vec<TranscriptLine> = [json!({
            "type": "user",
            "isMeta": true,
            "message": { "role": "user", "content": "Another Claude session sent a message: …" },
            "origin": { "kind": "peer", "from": "unknown", "name": "b", "body": "hi" },
        })]
        .into_iter()
        .map(|line| serde_json::from_value(line).expect("a transcript line"))
        .collect();
        let saved = Chat::from_transcript(&lines);
        assert_eq!(peers(&saved), [(Some("b".to_owned()), "hi".to_owned())]);
    }

    #[test]
    fn a_saved_compaction_folds_its_summary_under_its_note() {
        fn shown(chat: &Chat) -> Vec<(&str, bool)> {
            chat.entries
                .iter()
                .map(|entry| {
                    let expanded = matches!(entry.body, Body::Compacted { expanded: true, .. });
                    (entry.copy_text(), expanded)
                })
                .collect()
        }
        // As Claude Code 2.1.329 writes them.
        let lines: Vec<TranscriptLine> = [
            json!({ "type": "user", "message": { "role": "user", "content": "Hi" } }),
            json!({ "type": "system", "subtype": "compact_boundary", "content": "Conversation compacted" }),
            json!({
                "type": "user",
                "message": { "role": "user", "content": "This session is being continued…" },
                "isVisibleInTranscriptOnly": true,
                "isCompactSummary": true,
            }),
        ]
        .into_iter()
        .map(|line| serde_json::from_value(line).expect("a transcript line"))
        .collect();
        let mut chat = Chat::from_transcript(&lines);
        assert!(matches!(
            chat.entries.as_slice(),
            [
                Entry {
                    body: Body::User { .. },
                    ..
                },
                Entry {
                    body: Body::Compacted { .. },
                    ..
                },
            ]
        ));
        assert_eq!(
            shown(&chat),
            [("Hi", false), ("This session is being continued…", false)]
        );
        chat.toggle(1);
        assert_eq!(
            shown(&chat),
            [("Hi", false), ("This session is being continued…", true)]
        );
    }

    #[test]
    fn a_saved_denied_call_shows_denied() {
        let call = |id: &str| {
            json!({ "type": "assistant", "message": { "id": format!("m{id}"), "content": [
                { "type": "tool_use", "id": id, "name": "Bash", "input": { "command": "rm -r x" } },
            ] } })
        };
        let result = |id: &str, text: &str| {
            json!({ "type": "user", "message": { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": id, "content": text, "is_error": true },
            ] } })
        };
        let lines: Vec<TranscriptLine> = [
            call("t1"),
            result(
                "t1",
                "The user doesn't want to proceed with this tool use. The tool use was rejected \
                 (eg. if it was a file edit, the new_string was NOT written to the file). STOP \
                 what you are doing and wait for the user to tell you how to proceed.",
            ),
            call("t2"),
            result(
                "t2",
                "Exit code 1\nrm: cannot remove 'x': No such file or directory",
            ),
            call("t3"),
            result(
                "t3",
                "The user doesn't want to proceed with this tool use. The tool use was rejected \
                 (eg. if it was a file edit, the new_string was NOT written to the file). To tell \
                 you how to proceed, the user said:\nName it pow",
            ),
        ]
        .into_iter()
        .map(|line| serde_json::from_value(line).expect("a transcript line"))
        .collect();
        let chat = Chat::from_transcript(&lines);
        let states: Vec<(ToolState, &str)> = chat
            .entries
            .iter()
            .filter_map(|entry| match &entry.body {
                Body::Tool { tool, .. } => Some((tool.state, tool.output.as_str())),
                Body::User { .. }
                | Body::Assistant(_)
                | Body::Thinking { .. }
                | Body::Shell { .. }
                | Body::Image(_)
                | Body::Peer { .. }
                | Body::Info(_)
                | Body::Compacted { .. }
                | Body::Error(_)
                | Body::TurnEnd(_) => None,
            })
            .collect();
        assert_eq!(
            states,
            [
                (ToolState::Denied, ""),
                (
                    ToolState::Failed,
                    "Exit code 1\nrm: cannot remove 'x': No such file or directory"
                ),
                (ToolState::Denied, "Name it pow"),
            ]
        );
    }

    #[test]
    fn a_saved_call_without_a_result_waits_until_the_turn_is_over() {
        let call = |id: &str| {
            json!({ "type": "assistant", "message": { "id": format!("m{id}"), "content": [
                { "type": "tool_use", "id": id, "name": "Bash", "input": { "command": "ls" } },
            ] } })
        };
        let prompt = json!({ "type": "user", "message": { "role": "user", "content": "Go on" } });
        let lines: Vec<TranscriptLine> = [call("t1"), prompt, call("t2")]
            .into_iter()
            .map(|line| serde_json::from_value(line).expect("a transcript line"))
            .collect();
        let states = |chat: &Chat| -> Vec<ToolState> {
            chat.entries
                .iter()
                .filter_map(|entry| match &entry.body {
                    Body::Tool { tool, .. } => Some(tool.state),
                    Body::User { .. }
                    | Body::Assistant(_)
                    | Body::Thinking { .. }
                    | Body::Shell { .. }
                    | Body::Image(_)
                    | Body::Peer { .. }
                    | Body::Info(_)
                    | Body::Compacted { .. }
                    | Body::Error(_)
                    | Body::TurnEnd(_) => None,
                })
                .collect()
        };
        let mut chat = Chat::from_transcript(&lines);
        assert_eq!(states(&chat), [ToolState::Cancelled, ToolState::Running]);
        chat.end_turn();
        assert_eq!(states(&chat), [ToolState::Cancelled, ToolState::Cancelled]);
    }

    #[test]
    fn saved_shell_commands_show_as_they_ran() {
        let lines: Vec<TranscriptLine> = [
            json!({ "type": "user", "message": { "content": "<bash-input>rg \"let _\"</bash-input>" } }),
            json!({ "type": "user", "message": {
                "content": "<bash-stdout>stream.write_all(&amp;response);</bash-stdout><bash-stderr></bash-stderr>" } }),
            json!({ "type": "user", "message": { "content": [
                { "type": "text", "text": "<bash-input>ls</bash-input>" },
                { "type": "text", "text": "<bash-stdout>a</bash-stdout><bash-stderr></bash-stderr><bash-exit-code>0</bash-exit-code>" },
                { "type": "text", "text": "Why a?" },
            ] } }),
            json!({ "type": "user", "message": { "content": "<bash-input>swayimg</bash-input>" } }),
        ]
        .into_iter()
        .map(|line| serde_json::from_value(line).expect("a transcript line"))
        .collect();
        let chat = Chat::from_transcript(&lines);
        assert_eq!(
            shells(&chat),
            [
                (
                    "rg \"let _\"",
                    "stream.write_all(&response);",
                    ShellState::Done
                ),
                ("ls", "a", ShellState::Done),
                ("swayimg", "", ShellState::Stopped),
            ]
        );
        assert_eq!(
            texts(&chat),
            ["stream.write_all(&response);", "a", "Why a?", ""]
        );
    }

    fn image_block(data: &str) -> Value {
        json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": data } })
    }

    #[test]
    fn images_go_where_they_were_sent_and_are_decoded_by_content() {
        let lines: Vec<TranscriptLine> = [
            json!({ "type": "user", "message": { "content": [
                image_block("QUJD"),
                { "type": "text", "text": "What is this?" },
            ] } }),
            json!({ "type": "assistant", "message": { "id": "m1", "content": [
                { "type": "tool_use", "id": "t1", "name": "Read", "input": { "file_path": "/a.png" } },
            ] } }),
            json!({ "type": "user", "message": { "content": [
                { "type": "tool_result", "tool_use_id": "t1",
                  "content": [image_block("REVG"), { "type": "text", "text": "a.png" }] },
            ] } }),
            json!({ "type": "user", "message": { "content": [
                image_block("QUJD"),
                { "type": "image", "source": { "type": "url", "url": "https://example.com/a.png" } },
            ] } }),
        ]
        .into_iter()
        .map(|line| serde_json::from_value(line).expect("a transcript line"))
        .collect();
        let mut chat = Chat::from_transcript(&lines);
        let sent = ImageKey::of(b"QUJD");
        let read = ImageKey::of(b"REVG");
        let bodies: Vec<String> = chat
            .entries
            .iter()
            .map(|entry| match &entry.body {
                Body::Image(key) if *key == sent => "sent image".to_owned(),
                Body::Tool { tool, expanded } => {
                    format!(
                        "tool {:?} {expanded} {}",
                        tool.images == [read],
                        tool.output
                    )
                }
                Body::User { .. }
                | Body::Assistant(_)
                | Body::Thinking { .. }
                | Body::Shell { .. }
                | Body::Image(_)
                | Body::Peer { .. }
                | Body::Info(_)
                | Body::Compacted { .. }
                | Body::Error(_)
                | Body::TurnEnd(_) => format!("{:?}", entry.copy_text()),
            })
            .collect();
        assert_eq!(
            bodies,
            [
                "sent image",
                "\"What is this?\"",
                "tool true true a.png",
                "sent image",
                "\"[image]\"",
            ]
        );
        let taken: Vec<ImageKey> = chat.take_images().into_iter().map(|(key, _)| key).collect();
        assert_eq!(taken, [sent, read, sent]);
        assert!(chat.take_images().is_empty(), "taken once");
        assert_eq!(chat.image_keys(), HashSet::from([sent, read]));
        chat.take_changes();
        chat.image_shown(sent);
        assert_eq!(
            chat.take_changes(),
            [Change::Updated(0), Change::Updated(3)],
            "the rows showing it"
        );
        chat.image_shown(read);
        assert_eq!(chat.take_changes(), [Change::Updated(2)]);
    }

    #[test]
    fn rows_are_unescaped_once() {
        assert_eq!(
            unescaped("&amp;lt; &lt;b&gt; & &x; &amp"),
            "&lt; <b> & &x; &amp"
        );
    }

    #[test]
    fn interruptions_and_command_output_become_notes() {
        let mut chat = Chat::default();
        for message in [
            json!({ "content": [{ "type": "text", "text": "[Request interrupted by user]" }] }),
            json!({ "content": "<local-command-stdout>Set model to `sonnet`</local-command-stdout>" }),
        ] {
            chat.user_message(
                &serde_json::from_value(message).expect("a user message"),
                Origin::Live,
            );
        }
        assert!(
            chat.entries
                .iter()
                .all(|entry| matches!(entry.body, Body::Info(_)))
        );
        assert_eq!(texts(&chat), ["Interrupted", "Set model to `sonnet`"]);
    }

    #[test]
    fn transcripts_show_prompts_and_skip_meta() {
        let lines: Vec<TranscriptLine> = [
            json!({
                "type": "user",
                "isMeta": true,
                "message": { "content": "<local-command-caveat>x</local-command-caveat>" },
            }),
            json!({ "type": "user", "message": { "content": "Fix the bug" } }),
            json!({
                "type": "assistant",
                "message": {
                    "id": "m1",
                    "content": [{
                        "type": "tool_use",
                        "id": "t1",
                        "name": "Read",
                        "input": { "file_path": "/a" },
                    }],
                },
            }),
            json!({
                "type": "user",
                "message": {
                    "content": [{ "type": "tool_result", "tool_use_id": "t1", "content": "..." }],
                },
            }),
            json!({
                "type": "assistant",
                "message": { "id": "m2", "content": [{ "type": "text", "text": "Done." }] },
            }),
            json!({
                "type": "user",
                "isSidechain": true,
                "message": { "content": "subagent prompt" },
            }),
            json!({ "type": "ai-title", "aiTitle": "Bug fix" }),
        ]
        .into_iter()
        .map(|line| serde_json::from_value(line).expect("a transcript line"))
        .collect();
        let mut chat = Chat::from_transcript(&lines);
        assert_eq!(texts(&chat), ["Fix the bug", "...", "Done."]);
        assert!(matches!(
            chat.entries.get(1).map(|entry| &entry.body),
            Some(Body::Tool { tool, .. }) if tool.state == ToolState::Done
        ));
        assert_eq!(chat.take_changes(), [Change::Reset]);
    }

    #[test]
    fn turns_are_numbered_and_take_their_changes() {
        let mut chat = Chat::default();
        chat.user("from the transcript");
        chat.user("also from the transcript");
        chat.user("now");
        chat.turn_ended(Some(1000), 10, 2);
        chat.user("again");
        chat.turn_ended(None, 20, 4);
        drop(chat.take_changes());
        let summary = crate::changes::Summary {
            files: 2,
            added: 5,
            removed: 0,
        };
        chat.turn_changed(summary);
        let turns: Vec<TurnEnd> = chat
            .entries
            .iter()
            .filter_map(|entry| match entry.body {
                Body::TurnEnd(turn) => Some(turn),
                Body::User { .. }
                | Body::Assistant(_)
                | Body::Thinking { .. }
                | Body::Tool { .. }
                | Body::Shell { .. }
                | Body::Image(_)
                | Body::Peer { .. }
                | Body::Info(_)
                | Body::Compacted { .. }
                | Body::Error(_) => None,
            })
            .collect();
        assert_eq!(
            turns
                .iter()
                .map(|turn| (turn.number, turn.changed))
                .collect::<Vec<_>>(),
            [(3, None), (4, Some(summary))]
        );
        assert_eq!(chat.take_changes(), [Change::Updated(5)]);
    }
}
