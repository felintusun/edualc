//! The demo's daemon: answers a window as the daemon does, from the script and the demo project.

use std::collections::HashMap;
use std::path::Path;

use crate::daemon::Line;
use crate::ipc::{
    Act, ActFailure, ActId, Answer, DevicesRefused, FromDaemon, Generation, Local, LocalAct,
    LocalRead, PROTOCOL, Place, Read, Serving, StartFailure, ToDaemon,
};
use crate::settings::Settings;
use edualc_core::demo::script::{Session, Sink};
use edualc_core::demo::world as demo;
use tokio::sync::mpsc::Sender;

/// Answers a window until it hangs up.
pub async fn run(line: Line) {
    let Line {
        mut requests,
        outbox,
        ..
    } = line;
    let mut sessions: HashMap<Generation, Session> = HashMap::new();
    while let Some(request) = requests.recv().await {
        match request {
            ToDaemon::Hello { .. } => greet(&outbox),
            ToDaemon::Start { key, launch } => {
                let session = Session::start(key, Sink::Line(outbox.clone()), &launch);
                sessions.insert(key, session);
            }
            ToDaemon::Command { key, text, last } => {
                if let Some(session) = sessions.get_mut(&key)
                    && let Some(task) = session.take(&text, last)
                {
                    tokio::spawn(task.run());
                }
            }
            ToDaemon::End { key } => {
                if sessions.remove(&key).is_some() {
                    Sink::Line(outbox.clone()).ended(key);
                }
            }
            ToDaemon::Attach { key, .. } => tell(
                &outbox,
                FromDaemon::Failed {
                    key,
                    failure: StartFailure::NotHosted,
                },
            ),
            ToDaemon::Spawn { request, .. } => tell(
                &outbox,
                FromDaemon::Spawned {
                    request,
                    result: Err(StartFailure::Acp(
                        "the demo starts no detached sessions".to_owned(),
                    )),
                },
            ),
            ToDaemon::Act { request, act } => acted(&outbox, request, act),
            ToDaemon::Read { request, read } => read_for(&outbox, request, read),
            ToDaemon::Local(Local::Act { request, act }) => acted_here(&outbox, request, &act),
            ToDaemon::Local(Local::Read { request, read }) => read_here(&outbox, request, read),
            // Nothing is kept, and nothing changes on its own; the demo ends with edualcd. It
            // hosts no session apart from the window's.
            ToDaemon::Local(Local::ShutDown | Local::ChangeSettings(_))
            | ToDaemon::EndHosted { .. }
            | ToDaemon::AnswerHosted { .. }
            | ToDaemon::PeekHosted { .. }
            | ToDaemon::Watch { .. }
            | ToDaemon::Unwatch(_)
            | ToDaemon::Detach { .. }
            | ToDaemon::Identify { .. }
            | ToDaemon::Wake { .. } => {}
        }
    }
}

/// Sends the hello and the sessions the demo runs: none, but four "run in other terminals".
fn greet(outbox: &Sender<FromDaemon>) {
    let mut settings = Settings::default();
    settings.trusted_folders = vec![
        demo::Folder::FeatureShowcase.path().to_path_buf(),
        demo::Folder::Trailhead.path().to_path_buf(),
    ];
    settings.project_marks.insert(
        demo::Folder::FeatureShowcase.path().to_path_buf(),
        crate::settings::ProjectMark::Pinned,
    );
    tell(
        outbox,
        FromDaemon::Hello {
            protocol: PROTOCOL,
            settings: Ok(settings),
            live: demo::running(),
            home: Some(demo::Folder::Trailhead.path().to_path_buf()),
            backends: vec![crate::provider::Backend::Claude],
        },
    );
    tell(outbox, FromDaemon::Hosted(Vec::new()));
}

/// Answers what a window reads from the demo project.
fn read_for(outbox: &Sender<FromDaemon>, request: ActId, read: Read) {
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
                    for piece in crate::ipc::chunks(rest).filter(|piece| !piece.is_empty()) {
                        tell(
                            outbox,
                            FromDaemon::Lines {
                                request,
                                text: piece.to_owned(),
                            },
                        );
                    }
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
        // The demo keeps nothing between its runs: a session shown before isn't there.
        Read::Saved(_) => Answer::Saved(crate::sessions::Saved::Nowhere),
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
            note: Some("The demo has no program settings to edit.".to_owned()),
        }),
        Read::Doctor => Answer::Doctor(demo_doctor()),
        Read::MarkdownFile { path, .. } => Answer::MarkdownFile(demo::markdown_file(&path)),
        Read::Serving => Answer::Serving(Serving::default()),
    };
    tell(outbox, FromDaemon::Answer { request, answer });
}

fn read_here(outbox: &Sender<FromDaemon>, request: ActId, read: LocalRead) {
    let answer = match read {
        LocalRead::TypedFolder(typed) => Answer::Folder(demo_folder(Path::new(typed.trim()))),
        LocalRead::Devices => Answer::Devices(Err(DevicesRefused::Within)),
    };
    tell(outbox, FromDaemon::Answer { request, answer });
}

/// Returns what the demo's daemon finds: no programs and no files, as it runs none.
pub(crate) fn demo_doctor() -> crate::ipc::Doctor {
    let none = || Err("The demo keeps nothing.".to_owned());
    crate::ipc::Doctor {
        programs: crate::provider::Backend::ALL
            .into_iter()
            .map(|backend| crate::ipc::FoundProgram {
                backend,
                found: crate::ipc::ProgramFound::NotOnPath,
            })
            .collect(),
        files: Some(crate::ipc::DaemonFiles {
            daemon: none(),
            config: none(),
            state: none(),
        }),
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

fn tell(outbox: &Sender<FromDaemon>, message: FromDaemon) {
    if outbox.try_send(message).is_err() {
        tracing::debug!("the window is gone");
    }
}

/// Answers what the daemon is asked to do, as far as the demo can.
fn acted(outbox: &Sender<FromDaemon>, request: ActId, act: Act) {
    let message = match act {
        Act::CheckTrust { folder } => FromDaemon::Trusted {
            request,
            trust: match demo::untrusted(&folder) {
                Some(runs) => crate::ipc::FolderTrust::Untrusted(runs),
                None => crate::ipc::FolderTrust::Accepted,
            },
        },
        // The demo has no Claude Code to trust anything: it never asks.
        Act::CheckClaudeTrust { .. } => FromDaemon::ClaudeTrust {
            request,
            trusted: Ok(true),
        },
        // Not answered.
        Act::ChangesLooked { .. } | Act::MarkReviewed { .. } | Act::UnmarkReviewed { .. } => {
            return;
        }
        // The demo has no keyring to keep a key in.
        Act::CheckApiKey => FromDaemon::ApiKeyStored {
            request,
            stored: Ok(false),
        },
    };
    tell(outbox, message);
}

/// Answers what only a window on edualcd's machine may ask, as far as the demo can.
fn acted_here(outbox: &Sender<FromDaemon>, request: ActId, act: &LocalAct) {
    let message = match act {
        LocalAct::TrustForClaudeCode { .. } => FromDaemon::Done {
            request,
            result: Ok(()),
        },
        LocalAct::CreateProject { .. } => FromDaemon::Created {
            request,
            result: Err(crate::ipc::CreateProjectError::InBrowser),
        },
        LocalAct::SetProgramDefault { .. } => FromDaemon::Done {
            request,
            result: Err(ActFailure::ProgramDefault(
                "the demo edits no program settings".to_owned(),
            )),
        },
        LocalAct::DeleteSession { .. } => FromDaemon::Done {
            request,
            result: Err(ActFailure::DeleteSession(
                "the demo deletes no sessions".to_owned(),
            )),
        },
        LocalAct::StoreApiKey(_) | LocalAct::RemoveApiKey => FromDaemon::Done {
            request,
            result: Err(ActFailure::Keyring("the demo keeps no API key".to_owned())),
        },
        // No device joins the demo.
        LocalAct::Invite => FromDaemon::Invited {
            request,
            result: Err(DevicesRefused::Within),
        },
        LocalAct::ForgetDevice(_) => FromDaemon::Done {
            request,
            result: Err(DevicesRefused::Within.into()),
        },
    };
    tell(outbox, message);
}
