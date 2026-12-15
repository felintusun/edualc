//! What wartend takes from a window here and from a device.

use std::collections::BTreeSet;
use std::path::PathBuf;

use crate::external::wire::SubagentTask;
use crate::ids::SessionId;
use crate::ipc::{
    Act, ActId, Asked, Generation, Local, LocalAct, LocalRead, Place, Read, Refused, Target,
    ToDaemon, Watched,
};
use crate::provider::{Conversation, FolderConfiguration, Launch, Origin};
use crate::settings;

use super::{Offered, Refusal, admit};

#[cfg(not(windows))]
const PROJECT: &str = "/work/app";
#[cfg(windows)]
const PROJECT: &str = r"C:\work\app";

#[cfg(not(windows))]
const OUTSIDE_FILE: &str = "/home/you/notes.md";
#[cfg(windows)]
const OUTSIDE_FILE: &str = r"C:\other\notes.md";

fn session() -> SessionId {
    SessionId::try_from("11111111-2222-4333-8444-555555555555".to_owned()).expect("a session id")
}

fn launch_in(cwd: &str) -> Launch {
    Launch {
        backend: crate::provider::Backend::Claude,
        cwd: PathBuf::from(cwd),
        conversation: Conversation::New(session()),
        model: None,
        folder_configuration: FolderConfiguration::Read,
        sign_in: crate::provider::SignInWith::Account,
        origin: crate::provider::Origin::User,
        reply_language: None,
    }
}

fn offered(trusted: bool) -> Offered {
    let worked_in = BTreeSet::from([PathBuf::from(PROJECT)]);
    let trusted = if trusted {
        worked_in.clone()
    } else {
        BTreeSet::new()
    };
    Offered::Projects { worked_in, trusted }
}

fn request() -> ActId {
    ActId::default().next()
}

fn read(read: Read) -> ToDaemon {
    ToDaemon::Read {
        request: request(),
        read,
    }
}

/// Returns the request wartend goes on with, in its Debug form: `ToDaemon` has no `PartialEq`
/// outside warte-core.
fn admitted(request: ToDaemon, offered: &Offered) -> Result<String, Refusal> {
    admit(request, offered).map(|admitted| format!("{:?}", admitted.into_request()))
}

fn taken(request: &ToDaemon) -> Result<String, Refusal> {
    Ok(format!("{request:?}"))
}

fn refused_request(why: Refused) -> Result<String, Refusal> {
    Err(Refusal::Asked {
        asked: Asked::Request(request()),
        why,
    })
}

fn start_in(cwd: &str) -> ToDaemon {
    ToDaemon::Start {
        key: Generation::default(),
        launch: launch_in(cwd),
    }
}

fn local_asks() -> [(ToDaemon, Asked); 5] {
    [
        (ToDaemon::Local(Local::ShutDown), Asked::ShutDown),
        (
            ToDaemon::Local(Local::ChangeSettings(settings::Change::Notifications(
                false,
            ))),
            Asked::Settings,
        ),
        (
            ToDaemon::Local(Local::Act {
                request: request(),
                act: LocalAct::RemoveApiKey,
            }),
            Asked::Request(request()),
        ),
        (
            ToDaemon::Local(Local::Act {
                request: request(),
                act: LocalAct::TrustForClaudeCode {
                    folder: PathBuf::from(PROJECT),
                },
            }),
            Asked::Request(request()),
        ),
        (
            ToDaemon::Local(Local::Read {
                request: request(),
                read: LocalRead::TypedFolder("~".to_owned()),
            }),
            Asked::Request(request()),
        ),
    ]
}

#[test]
fn a_window_on_this_machine_is_refused_nothing() {
    for (asked, _) in local_asks() {
        let expected = taken(&asked);
        assert_eq!(admitted(asked, &Offered::Everything), expected);
    }
    assert_eq!(
        admitted(start_in("/anywhere"), &Offered::Everything),
        taken(&start_in("/anywhere"))
    );
}

#[test]
fn a_device_is_refused_what_only_this_machine_may_ask() {
    for offered in [offered(true), Offered::Unlisted] {
        for (asked, told) in local_asks() {
            assert_eq!(
                admitted(asked, &offered),
                Err(Refusal::Asked {
                    asked: told,
                    why: Refused::NotThisMachine,
                })
            );
        }
    }
}

#[test]
fn a_device_starts_with_the_folders_settings_only_where_this_machine_trusts_it() {
    assert_eq!(
        admitted(start_in(PROJECT), &offered(true)),
        taken(&start_in(PROJECT))
    );
    let mut untrusted = launch_in(PROJECT);
    untrusted.folder_configuration = FolderConfiguration::Skipped;
    assert_eq!(
        admitted(start_in(PROJECT), &offered(false)),
        taken(&ToDaemon::Start {
            key: Generation::default(),
            launch: untrusted,
        })
    );
}

#[test]
fn a_device_starts_a_session_as_the_users_own_never_as_another_sessions() {
    let started_by = |origin| {
        let mut launch = launch_in(PROJECT);
        launch.origin = origin;
        launch
    };
    let parent = || Origin::Session {
        parent: "brave-otter".to_owned(),
    };
    let start = |origin| ToDaemon::Start {
        key: Generation::default(),
        launch: started_by(origin),
    };
    let spawn = |origin| ToDaemon::Spawn {
        request: request(),
        launch: started_by(origin),
        prompt: None,
    };
    assert_eq!(
        admitted(start(parent()), &offered(true)),
        taken(&start(Origin::User))
    );
    assert_eq!(
        admitted(spawn(parent()), &offered(true)),
        taken(&spawn(Origin::User))
    );
    assert_eq!(
        admitted(spawn(parent()), &Offered::Everything),
        taken(&spawn(parent())),
        "a session on this machine starts another as its own"
    );
}

#[test]
fn a_device_spawns_without_the_folders_settings_where_this_machine_doesnt_trust_it() {
    let spawn = |folder_configuration| {
        let mut launch = launch_in(PROJECT);
        launch.folder_configuration = folder_configuration;
        ToDaemon::Spawn {
            request: request(),
            launch,
            prompt: None,
        }
    };
    assert_eq!(
        admitted(spawn(FolderConfiguration::Read), &offered(false)),
        taken(&spawn(FolderConfiguration::Skipped))
    );
    assert_eq!(
        admitted(spawn(FolderConfiguration::Read), &offered(true)),
        taken(&spawn(FolderConfiguration::Read))
    );
}

#[test]
fn a_device_is_refused_an_untrusted_folder_for_a_program_that_reads_its_settings_anyway() {
    for backend in [
        crate::provider::Backend::Agy,
        crate::provider::Backend::Cursor,
    ] {
        let start = || {
            let mut launch = launch_in(PROJECT);
            launch.backend = backend;
            ToDaemon::Start {
                key: Generation::default(),
                launch,
            }
        };
        assert_eq!(
            admitted(start(), &offered(false)),
            Err(Refusal::Start {
                key: Generation::default(),
                why: Refused::FolderNotTrusted,
            })
        );
        assert_eq!(admitted(start(), &offered(true)), taken(&start()));
        let spawn = || {
            let mut launch = launch_in(PROJECT);
            launch.backend = backend;
            ToDaemon::Spawn {
                request: request(),
                launch,
                prompt: None,
            }
        };
        assert_eq!(
            admitted(spawn(), &offered(false)),
            refused_request(Refused::FolderNotTrusted)
        );
    }
}

#[test]
fn a_device_is_refused_a_folder_this_machine_never_worked_in() {
    assert_eq!(
        admitted(start_in("/home/you/.ssh"), &offered(true)),
        Err(Refusal::Start {
            key: Generation::default(),
            why: Refused::FolderNotOffered,
        })
    );
    for elsewhere in [
        Read::Sessions {
            cwd: PathBuf::from("/etc"),
            limit: 5,
            known: Vec::new(),
        },
        Read::Folder(PathBuf::from("/work")),
        Read::LinkedWorktree {
            cwd: PathBuf::from("/work/app/.."),
        },
        Read::Transcript {
            place: Place::Session {
                cwd: PathBuf::from("/work/other"),
                id: session(),
            },
            from: 0,
        },
    ] {
        assert_eq!(
            admitted(read(elsewhere), &offered(true)),
            refused_request(Refused::FolderNotOffered)
        );
    }
    let check = ToDaemon::Act {
        request: request(),
        act: Act::CheckTrust {
            folder: PathBuf::from("/"),
        },
    };
    assert_eq!(
        admitted(check, &offered(true)),
        refused_request(Refused::FolderNotOffered)
    );
}

#[test]
fn a_device_reads_and_watches_a_project_it_was_offered() {
    let transcript = || Place::Session {
        cwd: PathBuf::from(PROJECT),
        id: session(),
    };
    let reading = || {
        read(Read::Transcript {
            place: transcript(),
            from: 0,
        })
    };
    assert_eq!(admitted(reading(), &offered(false)), taken(&reading()));
    let watched = Watched::new();
    let watch = || ToDaemon::Watch {
        watched,
        target: Target::Transcript(transcript()),
    };
    assert_eq!(admitted(watch(), &offered(false)), taken(&watch()));
}

#[test]
fn a_device_names_a_transcript_by_its_session_not_its_path() {
    let by_path = || Place::Path(PathBuf::from("/work/app/../../home/you/notes.jsonl"));
    assert_eq!(
        admitted(
            read(Read::Transcript {
                place: by_path(),
                from: 0
            }),
            &offered(true)
        ),
        refused_request(Refused::TranscriptByPath)
    );
    let watched = Watched::new();
    assert_eq!(
        admitted(
            ToDaemon::Watch {
                watched,
                target: Target::Transcript(by_path()),
            },
            &offered(true)
        ),
        Err(Refusal::Asked {
            asked: Asked::Watch(watched),
            why: Refused::TranscriptByPath,
        })
    );
}

#[test]
fn a_device_names_a_subagents_transcript_by_a_plain_task() {
    let subagent = |task: SubagentTask| {
        read(Read::Transcript {
            place: Place::Subagent {
                cwd: PathBuf::from(PROJECT),
                id: session(),
                task,
            },
            from: 0,
        })
    };
    let plain = SubagentTask::try_from("abd53f17ea727bd1f".to_owned()).expect("plain task");
    assert_eq!(
        admitted(subagent(plain.clone()), &offered(true)),
        taken(&subagent(plain))
    );
    for path in ["x/../../../../home/you/notes", "..\\notes", ""] {
        assert!(
            SubagentTask::try_from(path.to_owned()).is_err(),
            "{path:?} rejected at type boundary"
        );
        assert!(
            serde_json::from_str::<SubagentTask>(&serde_json::to_string(path).expect("json"))
                .is_err(),
            "{path:?} rejected on deserialization"
        );
    }
}

#[test]
fn a_device_reads_a_markdown_file_only_inside_its_project() {
    let project = PathBuf::from(PROJECT);
    let markdown = |path: PathBuf| {
        read(Read::MarkdownFile {
            root: project.clone(),
            path,
        })
    };
    for inside in [PathBuf::from("docs/plan.md"), project.join("README.md")] {
        assert_eq!(
            admitted(markdown(inside.clone()), &offered(true)),
            taken(&markdown(inside))
        );
    }
    for outside in ["../other/notes.md", OUTSIDE_FILE, "docs/../../x.md"] {
        assert_eq!(
            admitted(markdown(PathBuf::from(outside)), &offered(true)),
            refused_request(Refused::FolderNotOffered),
            "{outside}"
        );
    }
}

#[test]
fn a_device_is_refused_every_folder_while_the_projects_are_unlisted() {
    assert_eq!(
        admitted(
            read(Read::Folder(PathBuf::from(PROJECT))),
            &Offered::Unlisted
        ),
        refused_request(Refused::ProjectsUnlisted)
    );
    assert_eq!(
        admitted(start_in(PROJECT), &Offered::Unlisted),
        Err(Refusal::Start {
            key: Generation::default(),
            why: Refused::ProjectsUnlisted,
        })
    );
    assert_eq!(
        admitted(read(Read::Projects), &Offered::Unlisted),
        taken(&read(Read::Projects))
    );
}

#[test]
fn a_device_drives_the_sessions_it_was_offered() {
    for driving in [
        ToDaemon::End {
            key: Generation::default(),
        },
        read(Read::Projects),
        read(Read::Live),
        ToDaemon::Act {
            request: request(),
            act: Act::CheckApiKey,
        },
    ] {
        let expected = taken(&driving);
        assert_eq!(admitted(driving, &offered(false)), expected);
    }
}
