//! A project's list of sessions: those running now, then its earlier ones.

use std::path::Path;
use web_time::SystemTime;

use crate::ids::SessionId;
use crate::ipc::{Hosted, HostedState};
use crate::provider::{Backend, Program, SignInWith};
use crate::sessions::{self, LiveSession, LiveStatus, SessionInfo};

/// The session this window's own process runs.
#[derive(Debug)]
pub struct Own<'a> {
    pub id: &'a SessionId,
    pub title: &'a str,
    /// The name other sessions message it by.
    pub name: String,
    pub state: LiveStatus,
    pub worktree: Option<&'a str>,
    /// Its subagents running now.
    pub agents: usize,
    pub program: Program,
}

/// How many earlier sessions show before older ones fold behind a toggle.
pub const RECENT_EARLIER: usize = 10;

/// What the list is made from.
#[derive(Debug)]
pub struct Listing<'a> {
    pub own: Option<Own<'a>>,
    /// What other Claude Code processes run, in any folder.
    pub live: &'a [LiveSession],
    /// What edualc's daemon runs: it alone knows what each signed in with. Claude Code and
    /// agy's adapter write a record of each, so these are among `live` too, once it is written.
    pub hosted: &'a [Hosted],
    /// The project's saved sessions, the newest first.
    pub saved: &'a [SessionInfo],
    /// The session the window shows: its own, or one it follows.
    pub shown: Option<&'a SessionId>,
    /// The project's folder.
    pub folder: &'a Path,
    pub filter: &'a str,
    /// Whether sessions older than [`RECENT_EARLIER`] are unfolded.
    pub show_older: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Row {
    /// Over the running sessions: how many are listed, and how many of those wait for their
    /// user.
    RunningHeading {
        running: usize,
        waiting: usize,
    },
    /// Over the project's earlier sessions.
    EarlierHeading {
        folder: String,
    },
    Running(Running),
    Earlier(Earlier),
    /// Unfolds or folds earlier sessions beyond [`RECENT_EARLIER`].
    OlderToggle {
        hidden: usize,
        expanded: bool,
    },
}

/// A session some process runs now: this window's, another window's, a terminal's, or edualc's
/// daemon's with no window showing it.
#[derive(Debug, PartialEq, Eq)]
pub struct Running {
    pub id: SessionId,
    pub title: String,
    /// The name other sessions message it by.
    pub name: String,
    pub state: LiveStatus,
    pub worktree: Option<String>,
    pub agents: usize,
    pub shown: bool,
    pub program: Program,
    pub run_by: RunBy,
}

/// What runs a session, and so whether edualc can end it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunBy {
    /// edualc's daemon, for this window or another.
    Edualc,
    /// A terminal, an editor or another program.
    Elsewhere,
}

impl Running {
    /// Returns the name to show beside its title; `None` where the title is that name, as for a
    /// session with no title yet, or one you titled as it is named.
    pub fn name_beside_title(&self) -> Option<&str> {
        (self.title != self.name).then_some(self.name.as_str())
    }
}

/// A session of the project that no process runs: continued when opened.
#[derive(Debug, PartialEq, Eq)]
pub struct Earlier {
    pub id: SessionId,
    pub title: String,
    pub modified: Option<SystemTime>,
    pub worktree: Option<String>,
    pub shown: bool,
    /// Its backend; a saved transcript doesn't say what Claude Code signed in with.
    pub backend: Backend,
}

/// How many earlier (non-running) sessions a program holds in the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CleanupCount {
    pub backend: Backend,
    pub count: usize,
}

/// Returns how many earlier (non-running) sessions each program holds in the project, ordered
/// from most to fewest, omitting programs with none.
pub fn cleanup_counts(listing: &Listing<'_>) -> Vec<CleanupCount> {
    let own_id = listing.own.as_ref().map(|own| own.id);
    let in_project = |cwd: &Path, id: &SessionId| {
        cwd.starts_with(listing.folder) || listing.saved.iter().any(|saved| &saved.id == id)
    };
    let is_running = |id: &SessionId| {
        own_id == Some(id)
            || listing
                .live
                .iter()
                .any(|live| &live.id == id && in_project(&live.cwd, &live.id))
            || listing
                .hosted
                .iter()
                .any(|hosted| &hosted.session == id && in_project(&hosted.cwd, &hosted.session))
    };
    let mut counts: Vec<CleanupCount> = Backend::ALL
        .into_iter()
        .filter_map(|backend| {
            let count = listing
                .saved
                .iter()
                .filter(|saved| saved.backend == backend && !is_running(&saved.id))
                .count();
            (count > 0).then_some(CleanupCount { backend, count })
        })
        .collect();
    counts.sort_by_key(|item| std::cmp::Reverse(item.count));
    counts
}

/// Returns the rows in order: the project's running sessions (those waiting for you first, then
/// the others by title), then its earlier ones as saved. A part with nothing to list has no
/// heading.
pub fn rows(listing: &Listing<'_>) -> Vec<Row> {
    let own_id = listing.own.as_ref().map(|own| own.id);
    let saved_title = |id: &SessionId| {
        listing
            .saved
            .iter()
            .find(|saved| &saved.id == id)
            .map(|saved| saved.title.clone())
    };
    // A session in one of the project's worktrees runs in a folder inside it, or in one its
    // saved sessions say it moved to.
    let in_project = |cwd: &Path, id: &SessionId| {
        cwd.starts_with(listing.folder) || listing.saved.iter().any(|saved| &saved.id == id)
    };
    let mut running: Vec<Running> = listing
        .own
        .iter()
        .map(|own| Running {
            id: own.id.clone(),
            title: own.title.to_owned(),
            name: own.name.clone(),
            state: own.state,
            worktree: own.worktree.map(str::to_owned),
            agents: own.agents,
            shown: listing.shown == Some(own.id),
            program: own.program,
            run_by: RunBy::Edualc,
        })
        .collect();
    running.extend(
        listing
            .live
            .iter()
            .filter(|session| Some(&session.id) != own_id && in_project(&session.cwd, &session.id))
            .map(|session| {
                let hosted = listing
                    .hosted
                    .iter()
                    .find(|hosted| hosted.session == session.id);
                // What edualc's daemon hosts has live state and backend straight from the process;
                // a session record on disk lags or defaults to Claude when there is no Claude
                // transcript (agy, opencode).
                let state = hosted.map_or(session.status, |hosted| match hosted.state {
                    HostedState::Waiting { .. } => LiveStatus::Waiting,
                    HostedState::Busy => LiveStatus::Busy,
                    HostedState::Idle => LiveStatus::Idle,
                });
                let backend = hosted.map_or(session.backend, |hosted| hosted.backend);
                Running {
                    id: session.id.clone(),
                    title: session
                        .title
                        .clone()
                        .or_else(|| saved_title(&session.id))
                        .unwrap_or_else(|| session.name.clone()),
                    name: session.name.clone(),
                    state,
                    worktree: session
                        .worktree
                        .as_ref()
                        .map(|worktree| worktree.name.clone()),
                    agents: session.agents,
                    shown: listing.shown == Some(&session.id),
                    program: Program::of(
                        backend,
                        hosted.map_or(SignInWith::Account, |hosted| hosted.sign_in),
                    ),
                    run_by: if hosted.is_some() {
                        RunBy::Edualc
                    } else {
                        RunBy::Elsewhere
                    },
                }
            }),
    );
    // What the daemon runs that no record lists yet, as just after it started.
    let unlisted: Vec<Running> = listing
        .hosted
        .iter()
        .filter(|hosted| {
            let id = &hosted.session;
            let listed = Some(id) == own_id || running.iter().any(|row| &row.id == id);
            !listed && in_project(&hosted.cwd, id)
        })
        .map(|hosted| {
            let id = &hosted.session;
            let saved = listing.saved.iter().find(|saved| &saved.id == id);
            let name = sessions::MessagingName::of(id, &hosted.cwd).to_string();
            Running {
                id: id.clone(),
                title: saved.map_or_else(|| name.clone(), |saved| saved.title.clone()),
                name,
                state: match hosted.state {
                    HostedState::Idle => LiveStatus::Idle,
                    HostedState::Busy => LiveStatus::Busy,
                    HostedState::Waiting { .. } => LiveStatus::Waiting,
                },
                worktree: saved
                    .and_then(|saved| saved.worktree.as_ref())
                    .map(|worktree| worktree.name.clone()),
                agents: 0,
                shown: listing.shown == Some(id),
                program: Program::of(hosted.backend, hosted.sign_in),
                run_by: RunBy::Edualc,
            }
        })
        .collect();
    running.extend(unlisted);
    // Running, a session isn't among the earlier ones, whether or not the filter shows it.
    let earlier: Vec<Earlier> = listing
        .saved
        .iter()
        .filter(|saved| !running.iter().any(|row| row.id == saved.id))
        .filter(|saved| matches(listing.filter, [saved.title.as_str()]))
        .map(|saved| Earlier {
            id: saved.id.clone(),
            title: saved.title.clone(),
            modified: saved.modified,
            worktree: saved
                .worktree
                .as_ref()
                .map(|worktree| worktree.name.clone()),
            shown: listing.shown == Some(&saved.id),
            backend: saved.backend,
        })
        .collect();
    running.retain(|row| matches(listing.filter, [row.title.as_str(), row.name.as_str()]));
    // Only waiting moves a session up: one that starts or ends a turn keeps its place, so the
    // rows don't move under the pointer every few seconds.
    running.sort_by_key(|row| (row.state != LiveStatus::Waiting, row.title.to_lowercase()));
    let mut rows = Vec::with_capacity(running.len() + earlier.len() + 2);
    if !running.is_empty() {
        rows.push(Row::RunningHeading {
            running: running.len(),
            waiting: running
                .iter()
                .filter(|row| row.state == LiveStatus::Waiting)
                .count(),
        });
        rows.extend(running.into_iter().map(Row::Running));
    }
    if !earlier.is_empty() {
        rows.push(Row::EarlierHeading {
            folder: sessions::folder_name(listing.folder),
        });
        // Only fold when hiding at least two rows: replacing one session with a toggle saves no
        // space, and an active filter always searches all earlier sessions.
        let foldable = listing.filter.trim().is_empty() && earlier.len() > RECENT_EARLIER + 1;
        if foldable && !listing.show_older {
            let hidden = earlier.len() - RECENT_EARLIER;
            rows.extend(earlier.into_iter().take(RECENT_EARLIER).map(Row::Earlier));
            rows.push(Row::OlderToggle {
                hidden,
                expanded: false,
            });
        } else {
            let hidden = earlier.len().saturating_sub(RECENT_EARLIER);
            rows.extend(earlier.into_iter().map(Row::Earlier));
            if foldable {
                rows.push(Row::OlderToggle {
                    hidden,
                    expanded: true,
                });
            }
        }
    }
    rows
}

/// Returns whether any of `texts` holds `filter`, ignoring case; an empty filter lets all
/// through.
fn matches<'a>(filter: &str, texts: impl IntoIterator<Item = &'a str>) -> bool {
    let filter = filter.trim().to_lowercase();
    filter.is_empty()
        || texts
            .into_iter()
            .any(|text| text.to_lowercase().contains(&filter))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::sessions::LiveKind;
    use crate::sessions::LiveStatus::{Busy, Idle, Waiting};

    fn id(number: u8) -> SessionId {
        SessionId::try_from(format!("00000000-0000-4000-8000-0000000000{number:02}"))
            .expect("a session id")
    }

    fn saved(number: u8, title: &str) -> SessionInfo {
        SessionInfo {
            backend: crate::provider::Backend::Claude,
            id: id(number),
            title: title.to_owned(),
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(u64::from(number))),
            worktree: None,
            last_said: None,
        }
    }

    /// A session another process runs, with no title yet.
    fn live(number: u8, name: &str, cwd: &str, status: LiveStatus) -> LiveSession {
        LiveSession {
            pid: u32::from(number),
            started: "1".to_owned(),
            id: id(number),
            cwd: PathBuf::from(cwd),
            name: name.to_owned(),
            title: None,
            kind: LiveKind::Interactive,
            status,
            worktree: None,
            agents: 0,
            backend: Backend::Claude,
        }
    }

    fn titled(session: LiveSession, title: &str) -> LiveSession {
        LiveSession {
            title: Some(title.to_owned()),
            ..session
        }
    }

    fn listing<'a>(
        own: Option<Own<'a>>,
        live: &'a [LiveSession],
        saved: &'a [SessionInfo],
        filter: &'a str,
    ) -> Listing<'a> {
        Listing {
            own,
            live,
            hosted: &[],
            saved,
            shown: None,
            folder: Path::new("/code/beep"),
            filter,
            show_older: false,
        }
    }

    fn titles(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                Row::RunningHeading { running, waiting } => {
                    format!("# running {running}, {waiting} waiting")
                }
                Row::EarlierHeading { folder } => format!("# earlier in {folder}"),
                Row::Running(row) => format!("> {}", row.title),
                Row::Earlier(row) => row.title.clone(),
                Row::OlderToggle { hidden, expanded } => {
                    if *expanded {
                        "Show fewer".to_owned()
                    } else {
                        format!("Show {hidden} older")
                    }
                }
            })
            .collect()
    }

    #[test]
    fn running_sessions_are_listed_apart_from_earlier_ones_and_once() {
        let saved = [saved(1, "Attach"), saved(2, "React"), saved(3, "Thread")];
        let live = [titled(live(2, "beep-2a", "/code/beep", Idle), "React")];
        assert_eq!(
            titles(&rows(&listing(None, &live, &saved, ""))),
            [
                "# running 1, 0 waiting",
                "> React",
                "# earlier in beep",
                "Attach",
                "Thread"
            ]
        );
    }

    #[test]
    fn the_windows_own_session_is_running_with_its_state() {
        let saved = [saved(1, "Attachments"), saved(2, "Reactions")];
        let own_id = id(1);
        let own = Own {
            id: &own_id,
            title: "Attachments",
            name: "proud-moth-beep-27".to_owned(),
            state: Busy,
            worktree: None,
            agents: 2,
            program: Program::Claude,
        };
        let rows = rows(&Listing {
            shown: Some(&own_id),
            ..listing(Some(own), &[], &saved, "")
        });
        let Some(Row::Running(row)) = rows.get(1) else {
            panic!("the own session runs: {rows:?}");
        };
        assert_eq!((row.state, row.agents, row.shown), (Busy, 2, true));
        assert_eq!(
            titles(&rows),
            [
                "# running 1, 0 waiting",
                "> Attachments",
                "# earlier in beep",
                "Reactions"
            ]
        );
    }

    #[test]
    fn only_the_projects_running_sessions_are_listed() {
        let saved = [saved(5, "Moved to a worktree")];
        let live = [
            titled(live(1, "dotfiles-9c", "/code/dotfiles", Waiting), "niri"),
            titled(live(2, "beep-2a", "/code/beep", Idle), "Threads"),
            titled(live(3, "beep-old-4f", "/code/beep-old", Busy), "Old"),
            titled(
                live(4, "beep-7d", "/code/beep/.claude/worktrees/w", Busy),
                "Attachments",
            ),
            live(5, "beep-1e", "/elsewhere/w", Idle),
        ];
        assert_eq!(
            titles(&rows(&listing(None, &live, &saved, ""))),
            [
                "# running 3, 0 waiting",
                "> Attachments",
                "> Moved to a worktree",
                "> Threads",
            ]
        );
    }

    #[test]
    fn those_waiting_for_their_user_come_first() {
        let live = [
            titled(live(1, "beep-1c", "/code/beep", Busy), "Attachments"),
            titled(live(2, "beep-2a", "/code/beep", Waiting), "Threads"),
        ];
        assert_eq!(
            titles(&rows(&listing(None, &live, &[], ""))),
            ["# running 2, 1 waiting", "> Threads", "> Attachments"]
        );
    }

    #[test]
    fn a_session_the_daemon_runs_is_running() {
        let saved = [
            saved(1, "Left running"),
            saved(2, "In another window"),
            saved(5, "Not running"),
        ];
        let hosted = |number: u8, cwd: &str, attached: bool, state| Hosted {
            id: crate::ipc::HostedId::default(),
            session: id(number),
            cwd: PathBuf::from(cwd),
            backend: Backend::Claude,
            sign_in: SignInWith::Account,
            attached,
            parent: None,
            doing: String::new(),
            steps: 0,
            state,
        };
        // A new one, with no transcript yet, that Claude Code's record lists too: once.
        let live = [live(4, "keen-owl-beep-04", "/code/beep", Idle)];
        let hosted = [
            hosted(
                1,
                "/code/beep",
                false,
                crate::ipc::HostedState::Waiting {
                    question: "Run cargo test?".to_owned(),
                    since: SystemTime::UNIX_EPOCH,
                    approval: None,
                },
            ),
            hosted(2, "/code/beep", true, crate::ipc::HostedState::Busy),
            hosted(3, "/code/dotfiles", false, crate::ipc::HostedState::Idle),
            hosted(4, "/code/beep", false, crate::ipc::HostedState::Idle),
        ];
        assert_eq!(
            titles(&rows(&Listing {
                hosted: &hosted,
                ..listing(None, &live, &saved, "")
            })),
            [
                "# running 3, 1 waiting",
                "> Left running",
                "> In another window",
                "> keen-owl-beep-04",
                "# earlier in beep",
                "Not running"
            ]
        );
    }

    #[test]
    fn working_or_idle_a_session_keeps_its_place() {
        let order = |states: [LiveStatus; 2]| {
            let live = [
                titled(live(1, "beep-2a", "/code/beep", states[0]), "Attachments"),
                titled(live(2, "beep-7d", "/code/beep", states[1]), "Threads"),
            ];
            titles(&rows(&listing(None, &live, &[], "")))
        };
        assert_eq!(order([Idle, Busy]), order([Busy, Idle]));
        let waiting_first = order([Idle, Waiting]);
        assert_eq!(waiting_first.get(1).map(String::as_str), Some("> Threads"));
    }

    #[test]
    fn a_session_without_a_title_yet_goes_by_its_saved_title_or_its_name() {
        let saved = [saved(1, "From the folder's list")];
        let live = [
            live(1, "beep-2a", "/code/beep", Idle),
            live(2, "beep-7d", "/code/beep", Idle),
        ];
        assert_eq!(
            titles(&rows(&listing(None, &live, &saved, ""))),
            [
                "# running 2, 0 waiting",
                "> beep-7d",
                "> From the folder's list"
            ]
        );
    }

    #[test]
    fn a_running_session_is_marked_with_its_program() {
        let live = [
            LiveSession {
                backend: Backend::Agy,
                ..live(1, "ripe-lynx-beep-3", "/code/beep", Idle)
            },
            live(2, "keyed-owl-beep-4", "/code/beep", Idle),
            live(3, "plain-elk-beep-5", "/code/beep", Idle),
        ];
        let hosted = [Hosted {
            id: crate::ipc::HostedId::default(),
            session: id(2),
            cwd: PathBuf::from("/code/beep"),
            backend: Backend::Claude,
            sign_in: SignInWith::ApiKey,
            attached: false,
            parent: None,
            doing: String::new(),
            steps: 0,
            state: crate::ipc::HostedState::Idle,
        }];
        let rows = rows(&Listing {
            hosted: &hosted,
            ..listing(None, &live, &[], "")
        });
        let programs: Vec<(SessionId, Program, RunBy)> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Running(running) => {
                    Some((running.id.clone(), running.program, running.run_by))
                }
                Row::RunningHeading { .. }
                | Row::EarlierHeading { .. }
                | Row::Earlier(_)
                | Row::OlderToggle { .. } => None,
            })
            .collect();
        assert!(programs.contains(&(id(1), Program::Agy, RunBy::Elsewhere)));
        assert!(programs.contains(&(id(2), Program::ClaudeApiKey, RunBy::Edualc)));
        assert!(programs.contains(&(id(3), Program::Claude, RunBy::Elsewhere)));
    }

    #[test]
    fn hosted_state_and_backend_win_over_a_stale_live_record() {
        let live = [
            live(1, "tight-lemming-beep-1", "/code/beep", Idle),
            live(2, "bold-otter-beep-2", "/code/beep", Idle),
        ];
        let hosted = [
            Hosted {
                id: crate::ipc::HostedId::default(),
                session: id(1),
                cwd: PathBuf::from("/code/beep"),
                backend: Backend::Agy,
                sign_in: SignInWith::Account,
                attached: false,
                parent: None,
                doing: String::new(),
                steps: 0,
                state: crate::ipc::HostedState::Busy,
            },
            Hosted {
                id: crate::ipc::HostedId::default(),
                session: id(2),
                cwd: PathBuf::from("/code/beep"),
                backend: Backend::Opencode,
                sign_in: SignInWith::Account,
                attached: false,
                parent: None,
                doing: String::new(),
                steps: 0,
                state: crate::ipc::HostedState::Waiting {
                    question: "Allow opencode to run this command?".to_owned(),
                    since: SystemTime::UNIX_EPOCH,
                    approval: None,
                },
            },
        ];
        let rows = rows(&Listing {
            hosted: &hosted,
            ..listing(None, &live, &[], "")
        });
        let found: Vec<(SessionId, LiveStatus, Program)> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Running(running) => Some((running.id.clone(), running.state, running.program)),
                Row::RunningHeading { .. }
                | Row::EarlierHeading { .. }
                | Row::Earlier(_)
                | Row::OlderToggle { .. } => None,
            })
            .collect();
        assert_eq!(
            found,
            [
                (id(2), Waiting, Program::Opencode),
                (id(1), Busy, Program::Agy),
            ]
        );
    }

    #[test]
    fn a_name_shows_once() {
        let saved = [saved(1, "From the folder's list")];
        let live = [
            live(1, "beep-2a", "/code/beep", Idle),
            live(2, "beep-7d", "/code/beep", Idle),
        ];
        let beside: Vec<Option<String>> = rows(&listing(None, &live, &saved, ""))
            .iter()
            .filter_map(|row| match row {
                Row::Running(running) => Some(running.name_beside_title().map(str::to_owned)),
                Row::RunningHeading { .. }
                | Row::EarlierHeading { .. }
                | Row::Earlier(_)
                | Row::OlderToggle { .. } => None,
            })
            .collect();
        assert_eq!(beside, [None, Some("beep-2a".to_owned())]);
    }

    #[test]
    fn the_filter_narrows_both_parts_and_drops_empty_headings() {
        let saved = [saved(1, "Attach"), saved(2, "Threads"), saved(3, "Running")];
        let live = [
            titled(live(3, "beep-2a", "/code/beep", Idle), "Running"),
            titled(live(4, "proud-moth-beep-27", "/code/beep", Busy), "niri"),
        ];
        assert_eq!(
            titles(&rows(&listing(None, &live, &saved, "THREAD"))),
            ["# earlier in beep", "Threads"]
        );
        // A running session filtered out doesn't come back among the earlier ones.
        assert_eq!(
            titles(&rows(&listing(None, &live, &saved, "running"))),
            ["# running 1, 0 waiting", "> Running"]
        );
        // The name to message it by finds a session.
        assert_eq!(
            titles(&rows(&listing(None, &live, &saved, "moth"))),
            ["# running 1, 0 waiting", "> niri"]
        );
    }

    #[test]
    fn older_earlier_sessions_fold_until_expanded_or_filtered() {
        let saved: Vec<SessionInfo> = (1..=14)
            .map(|number| saved(number, &format!("Session {number:02}")))
            .collect();
        let collapsed = rows(&listing(None, &[], &saved, ""));
        assert_eq!(collapsed.len(), 1 + RECENT_EARLIER + 1);
        assert_eq!(
            collapsed.last(),
            Some(&Row::OlderToggle {
                hidden: 4,
                expanded: false,
            })
        );

        let expanded = rows(&Listing {
            show_older: true,
            ..listing(None, &[], &saved, "")
        });
        assert_eq!(expanded.len(), 1 + 14 + 1);
        assert_eq!(
            expanded.last(),
            Some(&Row::OlderToggle {
                hidden: 4,
                expanded: true,
            })
        );

        // Filtering searches older sessions without folding.
        assert_eq!(
            titles(&rows(&listing(None, &[], &saved, "Session 14"))),
            ["# earlier in beep", "Session 14"]
        );

        // One extra session beyond the cutoff is shown inline rather than behind a toggle.
        let eleven: Vec<SessionInfo> = (1..=11).map(saved_eleven).collect();
        let rows_eleven = rows(&listing(None, &[], &eleven, ""));
        assert_eq!(rows_eleven.len(), 1 + 11);
        assert!(
            !rows_eleven
                .iter()
                .any(|row| matches!(row, Row::OlderToggle { .. }))
        );
    }

    fn saved_eleven(number: u8) -> SessionInfo {
        saved(number, &format!("Session {number:02}"))
    }
}
