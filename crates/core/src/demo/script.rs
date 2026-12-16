//! The demo's Claude: one session as a script plays it, saying what `claude -p` would.

use std::collections::HashMap;
use std::path::PathBuf;

use async_channel::{Receiver, Sender};
use serde::Serialize;
use serde_json::{Map, Value};
use web_time::Duration;

use super::scenarios;
use crate::agent::{self, Command, Output};
use crate::app::{Event, Mode, PermissionMode};
use crate::external::wire::{
    ApiMessage, AppliedSettings, ContentBlock, ContextReport, ControlRequest, ControlResponse,
    Delta, Effort, EffortLevel, IncomingRequest, MessageStart, ModelUsage, PermissionResult, Reply,
    ResultKind, SettingsAnswer, SideAnswer, StreamEvent, Suggestion, System, ToolName, TurnResult,
    Usage, UserContent, UserLine,
};
use crate::ids::{MessageId, RequestId, SessionId, ToolUseId};
use crate::ipc::Generation;
#[cfg(not(target_arch = "wasm32"))]
use crate::ipc::{self, FromDaemon, Stream};
use crate::provider::Launch;

/// What the demo's Claude says it runs as.
const MODEL: &str = "claude-opus-5-5";
/// The pid the demo's sessions run as, in the window's eyes.
pub const PID: u32 = 4242;

/// Where what the demo's Claude says goes.
#[derive(Debug, Clone)]
pub enum Sink {
    /// To the window's app as its events: the browser demo, whose daemon is in the page.
    Events(Sender<Event>),
    /// To a line's window as the daemon's messages: wartend's demo.
    #[cfg(not(target_arch = "wasm32"))]
    Line(tokio::sync::mpsc::Sender<FromDaemon>),
}

impl Sink {
    /// Sends a line the session wrote, as the window takes it.
    fn line(&self, key: Generation, text: String) {
        let told = match self {
            Self::Events(events) => events
                .try_send(Event::Agent {
                    generation: key,
                    output: Output::of_line(text),
                })
                .is_ok(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Line(outbox) => {
                let mut pieces = ipc::chunks(&text).peekable();
                let mut told = true;
                while let Some(piece) = pieces.next() {
                    let last = pieces.peek().is_none();
                    told &= outbox
                        .try_send(FromDaemon::Output {
                            key,
                            stream: Stream::Out,
                            text: piece.to_owned(),
                            last,
                        })
                        .is_ok();
                }
                told
            }
        };
        if !told {
            tracing::debug!("the window is gone");
        }
    }

    fn started(&self, key: Generation) {
        let told = match self {
            Self::Events(events) => events
                .try_send(Event::Agent {
                    generation: key,
                    output: Output::Started {
                        pid: PID,
                        turns: crate::turns::Turns::default(),
                    },
                })
                .is_ok(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Line(outbox) => outbox
                .try_send(FromDaemon::Started {
                    key,
                    pid: PID,
                    turns: crate::turns::Turns::default(),
                })
                .is_ok(),
        };
        if !told {
            tracing::debug!("the window is gone");
        }
    }

    /// Tells the window the session ended, as it asked.
    pub fn ended(&self, key: Generation) {
        let told = match self {
            Self::Events(events) => events
                .try_send(Event::Agent {
                    generation: key,
                    output: Output::Ended(Some(0)),
                })
                .is_ok(),
            #[cfg(not(target_arch = "wasm32"))]
            Self::Line(outbox) => outbox
                .try_send(FromDaemon::Ended { key, code: Some(0) })
                .is_ok(),
        };
        if !told {
            tracing::debug!("the window is gone");
        }
    }
}

/// Something a session has started that takes time: to be run, by whoever has the executor.
#[derive(Debug)]
pub enum Task {
    /// A turn, playing the scenario its prompt picks.
    Turn { turn: Turn, prompt: String },
    /// A side question, answered after a moment.
    Side {
        out: Out,
        request_id: RequestId,
        question: String,
    },
}

impl Task {
    pub async fn run(self) {
        match self {
            Self::Turn { turn, prompt } => scenarios::play(turn, prompt).await,
            Self::Side {
                out,
                request_id,
                question,
            } => {
                pause(Duration::from_millis(900)).await;
                let answer = SideAnswer {
                    response: scenarios::side_answer(&question).to_owned(),
                    synthetic: false,
                };
                out.respond(request_id, &answer);
            }
        }
    }
}

/// Where the demo's Claude writes: the window, as one session's output.
#[derive(Debug, Clone)]
pub struct Out {
    key: Generation,
    sink: Sink,
    session: SessionId,
    cwd: PathBuf,
}

impl Out {
    /// Sends an event to the session's window.
    pub fn event(&self, event: &agent::Event) {
        match serde_json::to_string(event) {
            Ok(line) => self.sink.line(self.key, line),
            Err(error) => tracing::warn!(%error, "an event the demo can't write"),
        }
    }

    /// Answers request `request_id` with `response`, or with why it can't be written.
    fn respond(&self, request_id: RequestId, response: &impl Serialize) {
        let response = match serde_json::to_value(response) {
            Ok(response) => ControlResponse::Success {
                request_id,
                response,
            },
            Err(error) => ControlResponse::Error {
                request_id,
                error: error.to_string(),
            },
        };
        self.event(&agent::Event::ControlAnswered(response));
    }
}

/// What the window says to a turn under way.
#[derive(Debug)]
pub enum Said {
    /// The answer to the permission request or question it waits on.
    Answer(PermissionResult),
    Interrupt,
}

/// One session the demo's Claude runs.
#[derive(Debug)]
pub struct Session {
    out: Out,
    model: String,
    mode: PermissionMode,
    effort: EffortLevel,
    turns: u32,
    /// The turn under way, to tell what the window says to it.
    turn: Option<Sender<Said>>,
    /// A line coming in pieces, up to `ipc::MAX_LINE`: `wartend --demo` takes them from anyone.
    pieces: crate::ipc::Assembler<()>,
}

impl Session {
    #[must_use]
    pub fn start(key: Generation, sink: Sink, launch: &Launch) -> Self {
        sink.started(key);
        Self {
            out: Out {
                key,
                sink,
                session: launch.conversation.id().clone(),
                cwd: launch.cwd.clone(),
            },
            model: launch.model.clone().unwrap_or_else(|| MODEL.to_owned()),
            mode: PermissionMode::Default,
            effort: EffortLevel::Known(Effort::High),
            turns: 0,
            turn: None,
            pieces: crate::ipc::Assembler::default(),
        }
    }

    /// Takes a piece of a line the window wrote to the process. The last piece ends the line,
    /// which may start something to run (see [`Task`]).
    pub fn take(&mut self, text: &str, last: bool) -> Option<Task> {
        match self.pieces.push((), text, last) {
            Ok(Some(line)) => self.line(&line),
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(%error, "a line from the window too long for the demo");
                None
            }
        }
    }

    fn line(&mut self, line: &str) -> Option<Task> {
        let command = match serde_json::from_str::<Command>(line) {
            Ok(command) => command,
            Err(error) => {
                tracing::warn!(%error, "a command from the window the demo can't read");
                return None;
            }
        };
        match command {
            Command::ControlRequest {
                request_id,
                request,
            } => self.control(request_id, request),
            Command::ControlResponse {
                response: Reply::Success { response, .. },
            } => {
                self.tell_turn(Said::Answer(response));
                None
            }
            Command::ControlResponse {
                response: Reply::Error { error, .. },
            } => {
                tracing::warn!(%error, "the window turned a request down");
                None
            }
            Command::Prompt { text, .. } => Some(self.prompt_text(text)),
            Command::Shell { command } => {
                scenarios::shell(&self.out, &command);
                None
            }
            // The demo plays Claude Code, which offers no choices or editable queue of an ACP agent's.
            Command::Choose { .. } | Command::EditQueued { .. } | Command::CancelQueued { .. } => {
                tracing::warn!("a command the demo doesn't support");
                None
            }
        }
    }

    fn tell_turn(&self, said: Said) {
        if let Some(turn) = &self.turn
            && turn.try_send(said).is_err()
        {
            tracing::debug!("no turn is under way");
        }
    }

    fn control(&mut self, request_id: RequestId, request: ControlRequest) -> Option<Task> {
        let nothing = Map::new();
        match request {
            ControlRequest::Initialize { .. } => {
                self.out.respond(request_id, &scenarios::initialized());
            }
            ControlRequest::Interrupt => {
                self.tell_turn(Said::Interrupt);
                self.out.respond(request_id, &nothing);
            }
            ControlRequest::SetModel { model } => {
                self.model = Some(model)
                    .filter(|model| !model.is_empty())
                    .unwrap_or_else(|| MODEL.to_owned());
                self.out.respond(request_id, &nothing);
            }
            ControlRequest::SetPermissionMode { mode } => {
                self.mode = mode;
                self.out.respond(request_id, &nothing);
            }
            ControlRequest::ApplyFlagSettings { settings } => {
                self.effort = settings.effort;
                self.out.respond(request_id, &nothing);
            }
            ControlRequest::GetSettings => {
                let answer = SettingsAnswer {
                    applied: AppliedSettings {
                        model: Some(self.model.clone()),
                        effort: Some(self.effort.clone()),
                        effort_levels: None,
                    },
                };
                self.out.respond(request_id, &answer);
            }
            ControlRequest::SideQuestion { question, .. } => {
                // Answered after a moment, as a model would; the window waits for it.
                return Some(Task::Side {
                    out: self.out.clone(),
                    request_id,
                    question,
                });
            }
            ControlRequest::GetContextUsage => {
                let report = ContextReport {
                    categories: Vec::new(),
                    total_tokens: 38_200,
                    max_tokens: 200_000,
                };
                self.out.respond(request_id, &report);
            }
            ControlRequest::StopTask { .. }
            | ControlRequest::GetTaskOutput { .. }
            | ControlRequest::SetProgramMode { .. }
            | ControlRequest::RenameSession { .. }
            | ControlRequest::GetUsage => self.out.respond(request_id, &nothing),
        }
        None
    }

    /// Takes a prompt, whose turn plays the scenario it picks.
    fn prompt_text(&mut self, prompt: String) -> Task {
        self.turns += 1;
        let (said, inbox) = async_channel::unbounded();
        self.turn = Some(said);
        let turn = Turn {
            out: self.out.clone(),
            inbox,
            model: self.model.clone(),
            number: self.turns,
        };
        self.out.event(&agent::Event::System(System::Init {
            session_id: self.out.session.clone(),
            model: self.model.clone(),
            permission_mode: Mode::Known(self.mode),
            cwd: self.out.cwd.clone(),
        }));
        Task::Turn { turn, prompt }
    }
}

/// Writes a tool's input from its type in [`crate::external::tool_input`] or the wire's. That
/// fails only for a path that isn't UTF-8, which the demo's aren't; the failure is logged and
/// the call shows no input.
pub fn input(typed: &impl Serialize) -> Value {
    serde_json::to_value(typed).unwrap_or_else(|error| {
        tracing::warn!(%error, "a tool input the demo can't write");
        Value::Null
    })
}

/// The turn under way: where it writes, and what the window says to it.
#[derive(Debug)]
pub struct Turn {
    pub out: Out,
    inbox: Receiver<Said>,
    model: String,
    number: u32,
}

/// The window interrupted the turn.
#[derive(Debug)]
pub struct Interrupted;

impl Turn {
    /// Stops at an interrupt the window sent meanwhile.
    fn heard(&self) -> Result<(), Interrupted> {
        match self.inbox.try_recv() {
            Ok(Said::Interrupt) => Err(Interrupted),
            Ok(Said::Answer(_)) | Err(_) => Ok(()),
        }
    }

    pub async fn wait(&self, milliseconds: u64) -> Result<(), Interrupted> {
        pause(Duration::from_millis(milliseconds)).await;
        self.heard()
    }

    fn assistant(&self, content: Vec<ContentBlock>, id: MessageId) {
        self.out.event(&agent::Event::Assistant {
            message: ApiMessage {
                id,
                content,
                usage: Usage {
                    input_tokens: 2400,
                    cache_creation_input_tokens: 0,
                    cache_read_input_tokens: 18_000,
                    output_tokens: 350,
                },
            },
            parent_tool_use_id: None,
            error: None,
        });
    }

    /// Says text, streamed as it is written and then whole.
    pub async fn say(&self, text: &str) -> Result<(), Interrupted> {
        let id = MessageId::from(format!("msg_{}", uuid::Uuid::new_v4().simple()));
        let event = |event: StreamEvent| {
            self.out.event(&agent::Event::Stream {
                event,
                parent_tool_use_id: None,
            });
        };
        event(StreamEvent::MessageStart {
            message: MessageStart { id: id.clone() },
        });
        event(StreamEvent::ContentBlockStart {
            index: 0,
            content_block: ContentBlock::Text {
                text: String::new(),
            },
        });
        let characters: Vec<char> = text.chars().collect();
        for piece in characters.chunks(24) {
            event(StreamEvent::ContentBlockDelta {
                index: 0,
                delta: Delta::Text {
                    text: piece.iter().collect(),
                },
            });
            self.wait(20).await?;
        }
        event(StreamEvent::ContentBlockStop { index: 0 });
        self.assistant(
            vec![ContentBlock::Text {
                text: text.to_owned(),
            }],
            id,
        );
        Ok(())
    }

    /// Makes a tool call and returns its id, for its result.
    pub fn call(&self, name: ToolName, input: Value) -> ToolUseId {
        let id = ToolUseId::from(format!("toolu_{}", uuid::Uuid::new_v4().simple()));
        self.assistant(
            vec![ContentBlock::ToolUse {
                id: id.clone(),
                name,
                input,
            }],
            MessageId::from(format!("msg_{}", uuid::Uuid::new_v4().simple())),
        );
        id
    }

    pub fn result(&self, id: &ToolUseId, content: UserContent, is_error: bool) {
        self.out.event(&agent::Event::User(UserLine::of_session(
            UserContent::Blocks(vec![ContentBlock::ToolResult {
                tool_use_id: id.clone(),
                content: Some(content),
                is_error,
            }]),
        )));
    }

    /// Runs a tool call that needs no asking, with its result after `milliseconds`.
    pub async fn run(
        &self,
        name: ToolName,
        input: Value,
        output: &str,
        milliseconds: u64,
    ) -> Result<(), Interrupted> {
        let id = self.call(name, input);
        self.wait(milliseconds).await?;
        self.result(&id, UserContent::Text(output.to_owned()), false);
        Ok(())
    }

    /// Asks the window to allow tool call `id`; its answer, as the window gave it.
    pub async fn ask(
        &self,
        name: ToolName,
        input: Value,
        id: &ToolUseId,
        suggestions: &[Suggestion],
    ) -> Result<PermissionResult, Interrupted> {
        self.out.event(&agent::Event::ControlRequest {
            request_id: RequestId::for_tool_use(id),
            request: IncomingRequest::CanUseTool {
                tool_name: name,
                input,
                permission_suggestions: suggestions.iter().map(self::input).collect(),
                description: String::new(),
                tool_use_id: Some(id.clone()),
                suppress_always_allow_rule: false,
            },
        });
        match self.inbox.recv().await {
            Ok(Said::Answer(answer)) => Ok(answer),
            Ok(Said::Interrupt) | Err(_) => Err(Interrupted),
        }
    }

    /// Ends the turn.
    pub fn finish(&self, text: &str) {
        self.out.event(&agent::Event::Result(TurnResult {
            subtype: ResultKind::Success,
            is_error: false,
            result: Some(text.to_owned()),
            errors: Vec::new(),
            total_cost_usd: Some(0.0123 * f64::from(self.number)),
            model_usage: HashMap::from([(
                self.model.clone(),
                ModelUsage {
                    context_window: Some(200_000),
                },
            )]),
            api_error_status: None,
            duration_ms: Some(4200),
            usage: Usage {
                input_tokens: 2400,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                output_tokens: 350,
            },
        }));
    }

    /// Ends the turn as an interrupt does.
    pub fn interrupted(&self) {
        self.out.event(&agent::Event::User(UserLine::of_session(
            UserContent::Blocks(vec![ContentBlock::Text {
                text: "[Request interrupted by user]".to_owned(),
            }]),
        )));
        self.finish("interrupted");
    }

    /// Returns `relative` in the folder the turn works in, for the paths its tools name.
    pub fn path(&self, relative: &str) -> PathBuf {
        self.out.cwd.join(relative)
    }
}

/// Waits `duration` on the page's clock.
#[cfg(target_arch = "wasm32")]
pub async fn pause(duration: Duration) {
    gloo_timers::future::sleep(duration).await;
}

/// Waits `duration`.
#[cfg(not(target_arch = "wasm32"))]
pub async fn pause(duration: Duration) {
    tokio::time::sleep(duration).await;
}
