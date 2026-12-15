//! The browser demo's daemon: Claude Code played by a script, or by an optional in-browser
//! WebGPU language model when loaded by the user; nothing leaves the page.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use async_channel::{Receiver, Sender};

use super::llm::{self, ChatMessage, Role, TurnId, TurnOutcome};
use crate::agent::Command;
use crate::app::Event;
use crate::demo::script::{Session, Sink};
use crate::demo::world as demo;
use crate::external::wire::ControlRequest;
use crate::ids::SessionId;
use crate::ipc::{
    Act, ActFailure, ActId, Answer, Assembler, DevicesRefused, Generation, Local, LocalAct,
    LocalRead, Place, Read, ToDaemon,
};

/// Maximum chat turns retained in memory per browser session (system message + 24 turns).
const MAX_HISTORY_MESSAGES: usize = 25;

struct DemoSession {
    script: Session,
    session_id: SessionId,
    cwd: PathBuf,
    history: Vec<ChatMessage>,
    in_flight: Option<TurnId>,
    pieces: Assembler<()>,
}

/// Answers the window until it closes.
pub(crate) async fn run(requests: Receiver<ToDaemon>, events: Sender<Event>) {
    let mut sessions: HashMap<Generation, DemoSession> = HashMap::new();
    let (done_tx, done_rx) = async_channel::unbounded::<(Generation, TurnId, TurnOutcome)>();
    let mut next_turn_id = TurnId::FIRST;

    while let Ok(request) = requests.recv().await {
        drain_finished(&done_rx, &mut sessions);

        match request {
            ToDaemon::Start { key, launch } => {
                let script = Session::start(key, Sink::Events(events.clone()), &launch);
                let history = vec![llm::system_message(&launch.cwd)];
                sessions.insert(
                    key,
                    DemoSession {
                        script,
                        session_id: launch.conversation.id().clone(),
                        cwd: launch.cwd,
                        history,
                        in_flight: None,
                        pieces: Assembler::default(),
                    },
                );
            }
            ToDaemon::Command { key, text, last } => {
                let Some(session) = sessions.get_mut(&key) else {
                    continue;
                };
                // Always reassemble lines in one place so toggling WebLLM mid-command never desyncs.
                let line = match session.pieces.push((), &text, last) {
                    Ok(Some(line)) => line,
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::warn!(%error, "command from window exceeded demo limit");
                        continue;
                    }
                };
                if llm::is_ready() {
                    if let Ok(Command::Prompt { text: prompt, .. }) =
                        serde_json::from_str::<Command>(&line)
                    {
                        if let Some(previous) = session.in_flight.take() {
                            llm::abort(previous);
                        }
                        let turn_id = next_turn_id;
                        next_turn_id = next_turn_id.next();
                        session.in_flight = Some(turn_id);
                        session.history.push(ChatMessage {
                            role: Role::User,
                            content: prompt,
                        });
                        trim_history(&mut session.history);
                        let task = llm::run_turn(
                            key,
                            turn_id,
                            session.session_id.clone(),
                            session.cwd.clone(),
                            session.history.clone(),
                            events.clone(),
                            done_tx.clone(),
                        );
                        if let Err(error) = slint::spawn_local(task) {
                            tracing::warn!(%error, "in-browser model turn couldn't start");
                            session.in_flight = None;
                            session.history.pop();
                        }
                        continue;
                    }
                    if matches!(
                        serde_json::from_str::<Command>(&line),
                        Ok(Command::ControlRequest {
                            request: ControlRequest::Interrupt,
                            ..
                        })
                    ) && let Some(active) = session.in_flight.take()
                    {
                        llm::abort(active);
                    }
                }
                if let Some(task) = session.script.take(&line, true)
                    && let Err(error) = slint::spawn_local(task.run())
                {
                    tracing::warn!(%error, "what the script does couldn't start");
                }
            }
            ToDaemon::End { key } => {
                if let Some(session) = sessions.remove(&key) {
                    if let Some(active) = session.in_flight {
                        llm::abort(active);
                    }
                    Sink::Events(events.clone()).ended(key);
                }
            }
            ToDaemon::Act { request, act } => acted(&events, request, act),
            ToDaemon::Read { request, read } => read_for(&events, request, read),
            ToDaemon::Local(Local::Act { request, act }) => acted_here(&events, request, &act),
            ToDaemon::Local(Local::Read { request, read }) => read_here(&events, request, read),
            // Nothing is written to a disk, and nothing in the demo changes but by the script;
            // the page's daemon serves this window alone, and ends with the page.
            ToDaemon::Hello { .. }
            | ToDaemon::Spawn { .. }
            | ToDaemon::Attach { .. }
            | ToDaemon::Detach { .. }
            | ToDaemon::EndHosted { .. }
            | ToDaemon::AnswerHosted { .. }
            | ToDaemon::PeekHosted { .. }
            | ToDaemon::Identify { .. }
            | ToDaemon::Local(Local::ShutDown | Local::ChangeSettings(_))
            | ToDaemon::Watch { .. }
            | ToDaemon::Unwatch(_)
            | ToDaemon::Wake { .. } => {}
        }
    }
}

/// Answers what a window reads from the demo project.
fn read_for(events: &Sender<Event>, request: ActId, read: Read) {
    let mut lines = Vec::new();
    let answer = match read {
        Read::Live => Answer::Live(demo::running()),
        Read::Projects => Answer::Projects(demo::projects()),
        Read::Overview { .. } => Answer::Overview(demo::overview()),
        Read::Sessions { cwd, limit, .. } => {
            let mut sessions = demo::saved(&cwd);
            sessions.truncate(limit);
            Answer::Sessions(sessions)
        }
        Read::Transcript { place, from } => {
            let path = match place {
                Place::Path(path) => path,
                Place::Session { cwd, id } => cwd.join(format!("{}.jsonl", id.as_str())),
                // Beside its session's, as Claude Code keeps it: not its session's own.
                Place::Subagent { cwd, id, task, .. } => crate::sessions::transcript_of(
                    &cwd.join(format!("{}.jsonl", id.as_str())),
                    &task,
                ),
            };
            let read = match demo::transcript(&path) {
                Some(text) => {
                    let rest = usize::try_from(from)
                        .ok()
                        .and_then(|at| text.get(at..))
                        .unwrap_or_default();
                    lines = rest.lines().map(str::to_owned).collect();
                    Ok(u64::try_from(text.len()).unwrap_or(u64::MAX))
                }
                None => Err(crate::ipc::Unread::NotWritten),
            };
            Answer::Transcript { path, read }
        }
        Read::WorktreeOf { .. } | Read::LinkedWorktree { .. } => Answer::Worktree(None),
        Read::Folder(path) => Answer::Folder(demo_folder(&path)),
        Read::Changes { session, .. } => Answer::Changes(Ok(demo::changes(&session))),
        Read::Diff { session, path, .. } => Answer::Diff(Ok(demo::diff(&session, &path))),
        Read::ProviderUsage { backend, .. } => Answer::ProviderUsage(match backend {
            crate::provider::Backend::Claude => {
                crate::ipc::ProviderUsage::noted("The browser demo shows no live usage.")
            }
            crate::provider::Backend::Agy
            | crate::provider::Backend::Opencode
            | crate::provider::Backend::Cursor => crate::ipc::ProviderUsage::Unavailable,
        }),
        Read::ProgramDefaults { backend } => Answer::ProgramDefaults(crate::ipc::ProgramDefaults {
            backend,
            available: false,
            writable: false,
            model: None,
            models: Vec::new(),
            mode: None,
            modes: Vec::new(),
            note: Some("The browser demo has no program settings to edit.".to_owned()),
        }),
        // The demo keeps nothing between its runs: a session shown before isn't there.
        Read::Saved(_) => Answer::Saved(crate::sessions::Saved::Nowhere),
        Read::Doctor => Answer::Doctor(crate::ipc::Doctor {
            programs: crate::provider::Backend::ALL
                .into_iter()
                .map(|backend| crate::ipc::FoundProgram {
                    backend,
                    found: crate::ipc::ProgramFound::NotOnPath,
                })
                .collect(),
            files: Some(crate::ipc::DaemonFiles {
                daemon: Err("The browser demo runs no wartend.".to_owned()),
                config: Err("The browser demo keeps nothing.".to_owned()),
                state: Err("The browser demo keeps nothing.".to_owned()),
            }),
        }),
        Read::MarkdownFile { path, .. } => Answer::MarkdownFile(demo::markdown_file(&path)),
        Read::Serving => Answer::Serving(crate::ipc::Serving::default()),
    };
    let event = Event::Answered {
        request,
        answer,
        lines: crate::sessions::parse_lines(&lines),
    };
    if events.try_send(event).is_err() {
        tracing::debug!("the window is gone");
    }
}

fn read_here(events: &Sender<Event>, request: ActId, read: LocalRead) {
    let answer = match read {
        LocalRead::TypedFolder(typed) => Answer::Folder(demo_folder(Path::new(typed.trim()))),
        // No device joins the browser demo.
        LocalRead::Devices => Answer::Devices(Err(DevicesRefused::Within)),
    };
    let event = Event::Answered {
        request,
        answer,
        lines: Vec::new(),
    };
    if events.try_send(event).is_err() {
        tracing::debug!("the window is gone");
    }
}

/// Returns one of the demo's folders, or why a path isn't one.
fn demo_folder(path: &Path) -> Result<std::path::PathBuf, String> {
    demo::projects()
        .into_iter()
        .map(|project| project.path)
        .find(|project| project == path)
        .ok_or_else(|| format!("{} isn't one of the demo's folders", path.display()))
}

/// Answers what the daemon is asked to do, as far as a browser can.
fn acted(events: &Sender<Event>, request: ActId, act: Act) {
    let event = match act {
        Act::CheckTrust { folder } => Event::Trusted {
            request,
            trust: match demo::untrusted(&folder) {
                Some(runs) => crate::ipc::FolderTrust::Untrusted(runs),
                None => crate::ipc::FolderTrust::Accepted,
            },
        },
        // The page has no Claude Code to trust anything: it never asks.
        Act::CheckClaudeTrust { .. } => Event::ClaudeTrustRead {
            request,
            trusted: Ok(true),
        },
        // A page has no keyring to keep a key in.
        Act::CheckApiKey => Event::ApiKeyStored(Ok(false)),
        // Not answered.
        Act::ChangesLooked { .. } | Act::MarkReviewed { .. } | Act::UnmarkReviewed { .. } => {
            return;
        }
    };
    if events.try_send(event).is_err() {
        tracing::debug!("the window is gone");
    }
}

/// Answers what only a window on wartend's machine may ask, as far as a browser can.
fn acted_here(events: &Sender<Event>, request: ActId, act: &LocalAct) {
    let event = match act {
        LocalAct::StoreApiKey(_) | LocalAct::RemoveApiKey => Event::Acted {
            request,
            result: Err(ActFailure::Keyring(
                "the browser demo keeps no API key".to_owned(),
            )),
        },
        LocalAct::CreateProject { .. } => Event::ProjectCreated {
            request,
            result: Err(crate::ipc::CreateProjectError::InBrowser),
        },
        LocalAct::SetProgramDefault { .. } => Event::Acted {
            request,
            result: Err(ActFailure::ProgramDefault(
                "the browser demo edits no program settings".to_owned(),
            )),
        },
        LocalAct::DeleteSession { .. } => Event::Acted {
            request,
            result: Err(ActFailure::DeleteSession(
                "the browser demo deletes no sessions".to_owned(),
            )),
        },
        // A window asks for no join code, nor does the page.
        LocalAct::Invite => return,
        LocalAct::TrustForClaudeCode { .. } => Event::Acted {
            request,
            result: Ok(()),
        },
        LocalAct::ForgetDevice(_) => Event::Acted {
            request,
            result: Err(DevicesRefused::Within.into()),
        },
    };
    if events.try_send(event).is_err() {
        tracing::debug!("the window is gone");
    }
}

fn drain_finished(
    done_rx: &Receiver<(Generation, TurnId, TurnOutcome)>,
    sessions: &mut HashMap<Generation, DemoSession>,
) {
    while let Ok((finished_key, turn_id, outcome)) = done_rx.try_recv() {
        let Some(session) = sessions.get_mut(&finished_key) else {
            continue;
        };
        if session.in_flight == Some(turn_id) {
            session.in_flight = None;
        }
        match outcome {
            TurnOutcome::Completed(reply) if !reply.is_empty() => {
                session.history.push(ChatMessage {
                    role: Role::Assistant,
                    content: reply,
                });
                trim_history(&mut session.history);
            }
            TurnOutcome::Completed(_) | TurnOutcome::Aborted | TurnOutcome::Failed => {
                // Avoid leaving an unpaired trailing user message after an aborted or failed turn.
                if matches!(session.history.last(), Some(msg) if matches!(msg.role, Role::User)) {
                    session.history.pop();
                }
            }
        }
    }
}

fn trim_history(history: &mut Vec<ChatMessage>) {
    if history.len() > MAX_HISTORY_MESSAGES {
        let drop_count = history.len() - MAX_HISTORY_MESSAGES;
        // Keep index 0 (system message) and drop the oldest user/assistant turns.
        history.drain(1..=drop_count);
    }
}
