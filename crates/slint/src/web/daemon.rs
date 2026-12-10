//! The browser demo's daemon: Claude Code played by a script, or by an optional in-browser
//! WebGPU language model when loaded by the user; nothing leaves the page.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use async_channel::{Receiver, Sender};

use super::llm::{self, ChatMessage, Role};
use crate::agent::Command;
use crate::app::Event;
use crate::demo::script::{Session, Sink};
use crate::demo::world as demo;
use crate::external::wire::ControlRequest;
use crate::ids::SessionId;
use crate::ipc::{Act, ActFailure, ActId, Answer, Assembler, Generation, Place, Read, ToDaemon};

struct DemoSession {
    script: Session,
    session_id: SessionId,
    cwd: PathBuf,
    history: Vec<ChatMessage>,
    pieces: Assembler<()>,
}

/// Answers the window until it closes.
pub(crate) async fn run(requests: Receiver<ToDaemon>, events: Sender<Event>) {
    let mut sessions: HashMap<Generation, DemoSession> = HashMap::new();
    let (done_tx, done_rx) = async_channel::unbounded::<(Generation, String)>();

    while let Ok(request) = requests.recv().await {
        while let Ok((finished_key, reply)) = done_rx.try_recv() {
            if let Some(session) = sessions.get_mut(&finished_key)
                && !reply.is_empty()
            {
                session.history.push(ChatMessage {
                    role: Role::Assistant,
                    content: reply,
                });
            }
        }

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
                        pieces: Assembler::default(),
                    },
                );
            }
            ToDaemon::Command { key, text, last } => {
                let Some(session) = sessions.get_mut(&key) else {
                    continue;
                };
                if llm::is_ready() {
                    let Ok(Some(line)) = session.pieces.push((), &text, last) else {
                        continue;
                    };
                    if let Ok(Command::Prompt { text: prompt, .. }) =
                        serde_json::from_str::<Command>(&line)
                    {
                        session.history.push(ChatMessage {
                            role: Role::User,
                            content: prompt,
                        });
                        let task = llm::run_turn(
                            key,
                            session.session_id.clone(),
                            session.cwd.clone(),
                            session.history.clone(),
                            events.clone(),
                            done_tx.clone(),
                        );
                        if let Err(error) = slint::spawn_local(task) {
                            tracing::warn!(%error, "in-browser model turn couldn't start");
                        }
                        continue;
                    }
                    if matches!(
                        serde_json::from_str::<Command>(&line),
                        Ok(Command::ControlRequest {
                            request: ControlRequest::Interrupt,
                            ..
                        })
                    ) {
                        llm::abort();
                    }
                    if let Some(task) = session.script.take(&line, true)
                        && let Err(error) = slint::spawn_local(task.run())
                    {
                        tracing::warn!(%error, "what the script does couldn't start");
                    }
                } else if let Some(task) = session.script.take(&text, last)
                    && let Err(error) = slint::spawn_local(task.run())
                {
                    tracing::warn!(%error, "what the script does couldn't start");
                }
            }
            ToDaemon::End { key } => {
                if sessions.remove(&key).is_some() {
                    if llm::is_ready() {
                        llm::abort();
                    }
                    Sink::Events(events.clone()).ended(key);
                }
            }
            ToDaemon::Act { request, act } => acted(&events, request, act),
            ToDaemon::Read { request, read } => read_for(&events, request, read),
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
            | ToDaemon::ShutDown
            | ToDaemon::ChangeSettings(_)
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
        Read::TypedFolder(typed) => Answer::Folder(demo_folder(Path::new(typed.trim()))),
        Read::Folder(path) => Answer::Folder(demo_folder(&path)),
        Read::Changes { session, .. } => Answer::Changes(Ok(demo::changes(&session))),
        Read::Diff { session, path, .. } => Answer::Diff(Ok(demo::diff(&session, &path))),
        Read::ProviderUsage { backend, .. } => Answer::ProviderUsage(match backend {
            crate::provider::Backend::Claude => {
                crate::ipc::ProviderUsage::noted("The browser demo shows no live usage.")
            }
            crate::provider::Backend::Agy | crate::provider::Backend::Opencode => {
                crate::ipc::ProviderUsage::Unavailable
            }
        }),
        Read::ProgramDefaults { backend } => Answer::ProgramDefaults(crate::ipc::ProgramDefaults {
            backend,
            available: false,
            model: None,
            models: Vec::new(),
            mode: None,
            modes: Vec::new(),
            note: Some("The browser demo has no program settings to edit.".to_owned()),
        }),
        // The demo keeps nothing between its runs: a session shown before isn't there.
        Read::Saved(_) => Answer::Saved(crate::sessions::Saved::Nowhere),
        Read::Doctor => Answer::Doctor(crate::ipc::Doctor {
            daemon: Err("The browser demo runs no edualcd.".to_owned()),
            programs: crate::provider::Backend::ALL
                .into_iter()
                .map(|backend| crate::ipc::FoundProgram {
                    backend,
                    found: crate::ipc::ProgramFound::NotOnPath,
                })
                .collect(),
            config: Err("The browser demo keeps nothing.".to_owned()),
            state: Err("The browser demo keeps nothing.".to_owned()),
        }),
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
        Act::StoreApiKey(_) | Act::RemoveApiKey => Event::Acted {
            request,
            result: Err(ActFailure::Keyring(
                "the browser demo keeps no API key".to_owned(),
            )),
        },
        Act::CreateProject { .. } => Event::ProjectCreated {
            request,
            result: Err(crate::ipc::CreateProjectError::InBrowser),
        },
        Act::SetProgramDefault { .. } => Event::Acted {
            request,
            result: Err(ActFailure::ProgramDefault(
                "the browser demo edits no program settings".to_owned(),
            )),
        },
        Act::DeleteSession { .. } => Event::Acted {
            request,
            result: Err(ActFailure::DeleteSession(
                "the browser demo deletes no sessions".to_owned(),
            )),
        },
        // Not answered.
        Act::ChangesLooked { .. } | Act::MarkReviewed { .. } | Act::UnmarkReviewed { .. } => {
            return;
        }
        Act::TrustForClaudeCode { .. } => Event::Acted {
            request,
            result: Ok(()),
        },
    };
    if events.try_send(event).is_err() {
        tracing::debug!("the window is gone");
    }
}
