//! What the daemon reads for a window: the sessions, the projects, a transcript.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use tokio::sync::mpsc;

use crate::acp::{ExternalSession, brain};
use crate::external::agy::{self, AgyTask};
use crate::external::wire::TranscriptLine;
use crate::folder::Folder;
use crate::ids::SessionId;
use crate::ipc::{self, ActId, Answer, Asked, FromDaemon, Place, ProjectOverview, Read, Refused};
use crate::provider::Backend;
use crate::sessions::{
    ClaudeHome, LiveKind, LiveSession, LiveStatus, MessagingName, ProjectInfo, SessionInfo,
};
use crate::settings::OpenSession;
use crate::{sessions, snapshots};

use super::Outbox;
use super::catalog::{Catalog, query_catalog};

/// The most sessions listed at once.
const MOST_SESSIONS: usize = 1000;

/// A transcript, by where it is and how it is written.
#[derive(Debug)]
pub enum Source {
    /// In Claude Code's format, which the ACP adapter writes too.
    Transcript(PathBuf),
    /// An agy conversation's steps, read as its transcript (see [`brain::step_line`]).
    AgySteps(PathBuf),
    /// An agy swarm's board, read as what its members said (see [`brain::post_line`]).
    AgyBoard(PathBuf),
}

impl Source {
    pub fn path(&self) -> &Path {
        match self {
            Self::Transcript(path) | Self::AgySteps(path) | Self::AgyBoard(path) => path,
        }
    }

    /// Reads the transcript's whole lines after byte `from`, in Claude Code's format, and
    /// returns them with where the next read starts.
    fn read_from(&self, from: u64) -> std::io::Result<(Vec<String>, u64)> {
        let (lines, offset) = sessions::read_lines_from(self.path(), from)?;
        let lines = match self {
            Self::Transcript(_) => lines,
            Self::AgySteps(_) => encode_lines(&brain::step_lines(&lines)),
            Self::AgyBoard(_) => encode_lines(
                &lines
                    .iter()
                    .filter_map(|written| brain::post_line(written))
                    .collect::<Vec<_>>(),
            ),
        };
        Ok((lines, offset))
    }
}

/// Serializes translated transcript lines; a line that can't be written is left out.
fn encode_lines(lines: &[TranscriptLine]) -> Vec<String> {
    lines
        .iter()
        .filter_map(|transcribed| {
            serde_json::to_string(transcribed)
                .inspect_err(|error| tracing::warn!(%error, "a transcript line not written"))
                .ok()
        })
        .collect()
}

/// Returns where a transcript is. An agy session's subagents and board are in agy's records,
/// by the conversation the task names; an agy session started elsewhere is read from its steps.
pub fn resolve(home: &ClaudeHome, place: &Place) -> Source {
    match place {
        Place::Path(path) => {
            if brain::is_steps_file(path) {
                Source::AgySteps(path.clone())
            } else if brain::is_board(path) {
                Source::AgyBoard(path.clone())
            } else {
                Source::Transcript(path.clone())
            }
        }
        Place::Session { cwd, id } => {
            if let Some(found) = sessions::find_transcript(home, cwd, id) {
                Source::Transcript(found)
            } else if let Some(brain_log) = brain::steps_file(id) {
                Source::AgySteps(brain_log)
            } else {
                Source::Transcript(sessions::transcript_path(home, cwd, id))
            }
        }
        Place::Subagent { cwd, id, task } => match (AgyTask::of(task), agy::brain()) {
            (Some(AgyTask::Conversation(conversation)), Some(brain)) => {
                Source::AgySteps(agy::steps(&brain, &conversation))
            }
            (Some(AgyTask::Board(conversation)), Some(brain)) => {
                Source::AgyBoard(agy::generated(&brain, &conversation).join("swarm/board.jsonl"))
            }
            (Some(_), None) | (None, _) => Source::Transcript(sessions::transcript_of(
                &sessions::written_transcript(home, cwd, id),
                task,
            )),
        },
    }
}

/// The projects a window reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reach {
    /// A window on wartend's machine reaches everything.
    Everything,
    /// A device reaches the folders this machine worked in.
    Projects(BTreeSet<PathBuf>),
}

impl Reach {
    /// Returns whether `folder` is a project reached.
    pub(crate) fn holds(&self, folder: &Path) -> bool {
        match self {
            Self::Everything => true,
            Self::Projects(worked_in) => worked_in.contains(folder),
        }
    }

    /// Returns whether `folder` is a project reached, or inside one.
    pub(crate) fn covers(&self, folder: &Path) -> bool {
        match self {
            Self::Everything => true,
            Self::Projects(worked_in) => folder
                .ancestors()
                .any(|project| worked_in.contains(project)),
        }
    }
}

/// Returns where a transcript is, as [`resolve`] finds it, or `None` if it isn't in a project
/// `reach` holds. A device's place is never a path. A Claude Code transcript under another
/// project is taken only if it says it worked in a project reached, an agy session's steps only
/// if `external` lists it in one, and an agy subagent's only if that session started it.
fn resolve_in(
    home: &ClaudeHome,
    place: &Place,
    reach: &Reach,
    external: &[ExternalSession],
) -> Option<Source> {
    if *reach == Reach::Everything {
        return Some(resolve(home, place));
    }
    let listed = |id: &SessionId| {
        external
            .iter()
            .any(|session| session.id == *id && reach.holds(&session.cwd))
    };
    let found = |cwd: &Path, id: &SessionId| {
        sessions::find_transcript_reached(home, cwd, id, |worked_in| reach.covers(worked_in))
    };
    match place {
        Place::Path(_) => None,
        Place::Session { cwd, id } => Some(
            found(cwd, id)
                .map(Source::Transcript)
                .or_else(|| {
                    brain::steps_file(id)
                        .filter(|_| listed(id))
                        .map(Source::AgySteps)
                })
                .unwrap_or_else(|| Source::Transcript(sessions::transcript_path(home, cwd, id))),
        ),
        Place::Subagent { cwd, id, task } => match (AgyTask::of(task), agy::brain()) {
            (Some(AgyTask::Conversation(conversation)), Some(brain)) => (listed(id)
                && brain::started(&brain, id, &conversation))
            .then(|| Source::AgySteps(agy::steps(&brain, &conversation))),
            (Some(AgyTask::Board(conversation)), Some(brain)) => (conversation == *id
                && listed(id))
            .then(|| {
                Source::AgyBoard(agy::generated(&brain, &conversation).join("swarm/board.jsonl"))
            }),
            (Some(_), None) | (None, _) => Some(Source::Transcript(sessions::transcript_of(
                &found(cwd, id).unwrap_or_else(|| sessions::transcript_path(home, cwd, id)),
                task,
            ))),
        },
    }
}

/// Returns the transcript `place` names to watch, by its path, as [`resolve_in`] finds it; the
/// place itself for a window that reaches everything.
///
/// # Errors
///
/// Fails if the thread finding it panicked.
pub(crate) async fn reached_place(
    home: ClaudeHome,
    place: Place,
    reach: Reach,
    catalog: &Catalog,
) -> Result<Option<Place>, tokio::task::JoinError> {
    if reach == Reach::Everything {
        return Ok(Some(place));
    }
    let external = query_catalog(catalog, false).await;
    tokio::task::spawn_blocking(move || {
        resolve_in(&home, &place, &reach, &external)
            .map(|source| Place::Path(source.path().to_owned()))
    })
    .await
}

/// Returns the folders the programs worked in, as `Read::Projects` lists them.
///
/// # Errors
///
/// Fails if the thread listing them panicked.
pub(crate) async fn worked_in(
    home: ClaudeHome,
    catalog: &Catalog,
) -> Result<BTreeSet<PathBuf>, tokio::task::JoinError> {
    let external = query_catalog(catalog, false).await;
    tokio::task::spawn_blocking(move || {
        merge_projects(sessions::projects(&home), &external)
            .into_iter()
            .map(|project| project.path)
            .collect()
    })
    .await
}

/// Returns the folder a typed path names, resolved, with a leading `~` as the home folder.
pub(crate) fn typed_folder(typed: &str) -> Answer {
    Answer::Folder(
        Folder::typed(typed, dirs::home_dir().as_deref())
            .map(Folder::into_path)
            .map_err(|problem| problem.to_string()),
    )
}

/// Reads what a window asked for, off the runtime's thread, and tells it, or tells it what it
/// asked for isn't in its reach.
pub async fn answer(
    home: ClaudeHome,
    request: ActId,
    read: Read,
    outbox: Outbox,
    catalog: Catalog,
    reach: Reach,
) {
    if let Read::ProviderUsage { backend, cwd } = read {
        let usage = crate::usage::query(backend, cwd).await;
        if outbox
            .send(FromDaemon::Answer {
                request,
                answer: Answer::ProviderUsage(usage),
            })
            .await
            .is_err()
        {
            tracing::debug!("a window gone before its provider usage answer");
        }
        return;
    }
    if let Read::ProgramDefaults { backend } = read {
        let defaults = super::read_program_defaults(home, backend).await;
        if outbox
            .send(FromDaemon::Answer {
                request,
                answer: Answer::ProgramDefaults(defaults),
            })
            .await
            .is_err()
        {
            tracing::debug!("a window gone before its program defaults answer");
        }
        return;
    }
    let external = match &read {
        Read::Live => query_catalog(&catalog, true).await,
        Read::Projects | Read::Overview { .. } | Read::Sessions { .. } | Read::Saved(_) => {
            query_catalog(&catalog, false).await
        }
        // An agy session's steps are read for a device only where the catalog places them.
        Read::Transcript { .. } if reach != Reach::Everything => {
            query_catalog(&catalog, false).await
        }
        Read::Transcript { .. }
        | Read::WorktreeOf { .. }
        | Read::LinkedWorktree { .. }
        | Read::Folder(_)
        | Read::Changes { .. }
        | Read::Diff { .. }
        | Read::ProviderUsage { .. }
        | Read::ProgramDefaults { .. }
        | Read::Doctor
        | Read::MarkdownFile { .. }
        | Read::Serving => Vec::new(),
    };
    let pieces = outbox.clone();
    let answered = tokio::task::spawn_blocking(move || {
        read_for(&home, request, read, &pieces, &external, &reach)
    })
    .await;
    let told = match answered {
        Ok(Ok(answer)) => FromDaemon::Answer { request, answer },
        Ok(Err(why)) => FromDaemon::Refused {
            asked: Asked::Request(request),
            why,
        },
        Err(error) => {
            tracing::error!(%error, "reading for a window failed");
            return;
        }
    };
    if outbox.send(told).await.is_err() {
        tracing::debug!("a window gone before its answer");
    }
}

/// The most sessions read per project for the start page.
const OVERVIEW_SESSIONS: usize = 5;

/// Returns what `read` comes to. A transcript's lines go to `pieces` first, as they are read.
///
/// # Errors
///
/// Refuses a session, a transcript or changes outside the projects `reach` holds.
fn read_for(
    home: &ClaudeHome,
    request: ActId,
    read: Read,
    pieces: &Outbox,
    external: &[ExternalSession],
    reach: &Reach,
) -> Result<Answer, Refused> {
    Ok(match read {
        Read::Live => Answer::Live(
            merge_live(sessions::live(home), external)
                .into_iter()
                .filter(|live| reach.holds(&live.cwd))
                .collect(),
        ),
        Read::Projects => Answer::Projects(merge_projects(sessions::projects(home), external)),
        Read::Overview { open } => {
            let mut overviews: Vec<ProjectOverview> =
                merge_projects(sessions::projects(home), external)
                    .into_iter()
                    .map(|project| {
                        let local =
                            sessions::list(home, &project.path, OVERVIEW_SESSIONS, Vec::new());
                        let sessions =
                            merge_sessions(local, external, &project.path, OVERVIEW_SESSIONS);
                        ProjectOverview {
                            path: project.path,
                            modified: project.modified,
                            sessions,
                        }
                    })
                    .collect();
            add_open(home, &mut overviews, &open, external);
            Answer::Overview(chunk_overview(request, overviews, pieces))
        }
        Read::Sessions { cwd, limit, known } => {
            let limit = limit.min(MOST_SESSIONS);
            let local = sessions::list(home, &cwd, limit, known);
            Answer::Sessions(merge_sessions(local, external, &cwd, limit))
        }
        Read::Transcript { place, from } => {
            let source =
                resolve_in(home, &place, reach, external).ok_or(Refused::FolderNotOffered)?;
            // Only a transcript is read, by no link (`sessions::open_transcript`): a place a
            // window names could otherwise lead the daemon to any file of the user's.
            let read = match source.read_from(from) {
                Ok((lines, offset)) => {
                    send_lines(request, &lines, pieces);
                    Ok(offset)
                }
                Err(error) => {
                    // A window shows nothing for a session whose transcript isn't there: where
                    // it was looked for says why.
                    tracing::info!(%error, path = %source.path().display(), "a transcript a window asked for wasn't read");
                    Err(ipc::Unread::from(error))
                }
            };
            Answer::Transcript {
                path: source.path().to_owned(),
                read,
            }
        }
        Read::WorktreeOf { cwd, id } => Answer::Worktree(
            sessions::find_transcript_reached(home, &cwd, &id, |worked_in| reach.covers(worked_in))
                .and_then(|transcript| sessions::worktree_of(&transcript)),
        ),
        Read::LinkedWorktree { cwd } => Answer::Worktree(sessions::linked_worktree(&cwd)),
        Read::Folder(path) => Answer::Folder(
            Folder::at(path)
                .map(Folder::into_path)
                .map_err(|problem| problem.to_string()),
        ),
        Read::Changes { session, scope } => Answer::Changes(
            reached_changes(&session, reach)?
                .and_then(|store| store.changes(scope).map_err(|error| unkept(&error))),
        ),
        Read::Diff {
            session,
            scope,
            root,
            path,
        } => Answer::Diff(reached_changes(&session, reach)?.and_then(|store| {
            store
                .hunks(scope, &root, &path)
                .map(crate::changes::Diff::fitted)
                .map_err(|error| unkept(&error))
        })),
        Read::ProviderUsage { .. } | Read::ProgramDefaults { .. } => {
            unreachable!(
                "ProviderUsage and ProgramDefaults are handled asynchronously in files::answer"
            )
        }
        Read::Serving => unreachable!("a window's connection answers what wartend serves"),
        Read::Saved(id) => {
            let saved = sessions::saved(home, &id);
            let saved = if saved == sessions::Saved::Nowhere {
                external
                    .iter()
                    .find(|session| session.id == id && session.cwd.is_dir())
                    .map_or(saved, |session| {
                        sessions::Saved::StartedIn(session.cwd.clone())
                    })
            } else {
                saved
            };
            let reached = match (&saved, reach) {
                (sessions::Saved::StartedIn(folder), _) => reach.holds(folder),
                (sessions::Saved::Unplaced, Reach::Projects(_)) => false,
                (sessions::Saved::Unplaced, Reach::Everything) | (sessions::Saved::Nowhere, _) => {
                    true
                }
            };
            if !reached {
                return Err(Refused::FolderNotOffered);
            }
            Answer::Saved(saved)
        }
        Read::Doctor => Answer::Doctor(doctor(reach)),
        Read::MarkdownFile { root, path } => {
            Answer::MarkdownFile(read_markdown_file(home, &root, &path))
        }
    })
}

/// Returns what wartend finds: for a device, only which programs are installed.
fn doctor(reach: &Reach) -> ipc::Doctor {
    let programs = Backend::ALL
        .into_iter()
        .map(|backend| (backend, crate::usage::program_path(backend)));
    let found = |found: Option<PathBuf>, told: fn(PathBuf) -> ipc::ProgramFound| {
        found.map_or(ipc::ProgramFound::NotOnPath, told)
    };
    match reach {
        Reach::Everything => ipc::Doctor {
            programs: programs
                .map(|(backend, path)| ipc::FoundProgram {
                    backend,
                    found: found(path, ipc::ProgramFound::At),
                })
                .collect(),
            files: Some(ipc::DaemonFiles {
                daemon: std::env::current_exe().map_err(|error| error.to_string()),
                config: crate::settings::config_file().map_err(|error| error.to_string()),
                state: crate::settings::state_file().map_err(|error| error.to_string()),
            }),
        },
        Reach::Projects(_) => ipc::Doctor {
            programs: programs
                .map(|(backend, path)| ipc::FoundProgram {
                    backend,
                    found: found(path, |_| ipc::ProgramFound::Installed),
                })
                .collect(),
            files: None,
        },
    }
}

const MAX_MARKDOWN_BYTES: u64 = 512 * 1024;

/// Reads a Markdown file in the session's folder `root`, or in Claude Code's own folder for
/// that project, where a session keeps its memory.
fn read_markdown_file(
    home: &ClaudeHome,
    root: &Path,
    path: &Path,
) -> Result<String, ipc::MarkdownUnread> {
    use super::confined::{ConfineError, ConfinedFile};

    let read = |root: &Path| {
        ConfinedFile::open_markdown(root, path).and_then(|file| file.read_utf8(MAX_MARKDOWN_BYTES))
    };
    match read(root) {
        Err(ConfineError::Escapes { .. }) if path.is_absolute() => {
            match read(&home.project_folder(root)) {
                Ok(text) => Ok(text),
                Err(ConfineError::Escapes { named, .. }) => {
                    Err(ipc::MarkdownUnread::Outside(named))
                }
                // A project Claude Code never ran in has no folder of its own.
                Err(ConfineError::Io { source, .. })
                    if source.kind() == std::io::ErrorKind::NotFound =>
                {
                    Err(ipc::MarkdownUnread::Outside(path.to_path_buf()))
                }
                Err(error) => Err(ipc::MarkdownUnread::Failed(error.to_string())),
            }
        }
        Err(ConfineError::Escapes { named, .. }) => Err(ipc::MarkdownUnread::Outside(named)),
        Err(error) => Err(ipc::MarkdownUnread::Failed(error.to_string())),
        Ok(text) => Ok(text),
    }
}

fn merge_live(mut live: Vec<LiveSession>, external: &[ExternalSession]) -> Vec<LiveSession> {
    let now = SystemTime::now();
    for ext in external {
        if !keeps_brain(ext.backend)
            || !ext.cwd.is_dir()
            || live.iter().any(|session| session.id == ext.id)
        {
            continue;
        }
        if brain::is_running(&ext.id, now) {
            live.push(LiveSession {
                pid: 0,
                started: String::new(),
                id: ext.id.clone(),
                cwd: ext.cwd.clone(),
                name: MessagingName::of(&ext.id, &ext.cwd).to_string(),
                title: Some(ext.title.clone()),
                kind: LiveKind::Interactive,
                status: LiveStatus::Busy,
                worktree: sessions::linked_worktree(&ext.cwd),
                agents: 0,
                backend: Backend::Agy,
            });
        }
    }
    live.sort_by_key(|session| {
        let urgency = match session.status {
            LiveStatus::Waiting => 0,
            LiveStatus::Busy => 1,
            LiveStatus::Idle => 2,
            LiveStatus::Other => 3,
        };
        (urgency, session.name.clone())
    });
    live
}

fn merge_projects(local: Vec<ProjectInfo>, external: &[ExternalSession]) -> Vec<ProjectInfo> {
    // A time is newer than none, so `max` keeps the newest time there is.
    let mut by_path: HashMap<PathBuf, Option<SystemTime>> = local
        .into_iter()
        .map(|project| (project.path, project.modified))
        .collect();
    for ext in external {
        if !ext.cwd.is_dir() {
            continue;
        }
        let modified = if keeps_brain(ext.backend) {
            brain::steps_file(&ext.id)
                .and_then(|path| path.metadata().ok()?.modified().ok())
                .max(ext.modified)
        } else {
            ext.modified
        };
        by_path
            .entry(ext.cwd.clone())
            .and_modify(|existing| *existing = (*existing).max(modified))
            .or_insert(modified);
    }
    let mut projects: Vec<ProjectInfo> = by_path
        .into_iter()
        .map(|(path, modified)| ProjectInfo { path, modified })
        .collect();
    projects.sort_by_key(|project| std::cmp::Reverse(project.modified));
    projects
}

fn merge_sessions(
    local: Vec<SessionInfo>,
    external: &[ExternalSession],
    cwd: &Path,
    limit: usize,
) -> Vec<SessionInfo> {
    let mut seen_ids: HashSet<SessionId> = local.iter().map(|session| session.id.clone()).collect();
    let mut merged = local;
    for ext in external {
        if !sessions::belongs_to_project(&ext.cwd, cwd) || seen_ids.contains(&ext.id) {
            continue;
        }
        seen_ids.insert(ext.id.clone());
        merged.push(external_info(ext));
    }
    merged.sort_by_key(|session| std::cmp::Reverse(session.modified));
    merged.truncate(limit);
    merged
}

/// Returns whether `backend` keeps a brain of its sessions (agy's), which tells whether one
/// runs, when it last did something and what it last said.
fn keeps_brain(backend: Backend) -> bool {
    match backend {
        Backend::Agy => true,
        Backend::Claude | Backend::Opencode | Backend::Cursor => false,
    }
}

fn external_info(ext: &ExternalSession) -> SessionInfo {
    let (brain_mod, last_said) = if keeps_brain(ext.backend) {
        match brain::last_said(&ext.id) {
            Some((brain_mod, said)) => (Some(brain_mod), Some(said)),
            None => (
                brain::steps_file(&ext.id).and_then(|path| path.metadata().ok()?.modified().ok()),
                None,
            ),
        }
    } else {
        (None, None)
    };
    SessionInfo {
        backend: ext.backend,
        id: ext.id.clone(),
        title: ext.title.clone(),
        modified: brain_mod.max(ext.modified),
        worktree: sessions::linked_worktree(&ext.cwd),
        last_said,
    }
}

/// Puts each open session that no project lists yet under the project it was opened in, so
/// the start page can name it however old it is. One with no transcript left isn't added.
fn add_open(
    home: &ClaudeHome,
    overviews: &mut Vec<ProjectOverview>,
    open: &[OpenSession],
    external: &[ExternalSession],
) {
    for kept in open {
        let listed = overviews.iter().any(|project| {
            project
                .sessions
                .iter()
                .any(|session| session.id == kept.session)
        });
        if listed {
            continue;
        }
        let found = match kept.backend {
            Backend::Claude => sessions::one(home, &kept.folder, &kept.session),
            Backend::Agy | Backend::Opencode | Backend::Cursor => external
                .iter()
                .find(|ext| ext.id == kept.session)
                .map(external_info),
        };
        let Some(found) = found else {
            continue;
        };
        match overviews
            .iter_mut()
            .find(|project| project.path == kept.folder)
        {
            Some(project) => project.sessions.push(found),
            None => overviews.push(ProjectOverview {
                path: kept.folder.clone(),
                modified: found.modified,
                sessions: vec![found],
            }),
        }
    }
}

/// Opens a session's changes as the keeper wrote them.
fn kept_changes(session: &crate::ids::SessionId) -> Result<snapshots::Store, ipc::Unkept> {
    let home =
        snapshots::home().ok_or_else(|| ipc::Unkept("there is no state folder".to_owned()))?;
    snapshots::Store::open(&home, session).map_err(|error| unkept(&error))
}

/// Opens a session's changes as [`kept_changes`] does.
///
/// # Errors
///
/// Refuses changes kept in a folder outside the projects `reach` holds.
pub(crate) fn reached_changes(
    session: &crate::ids::SessionId,
    reach: &Reach,
) -> Result<Result<snapshots::Store, ipc::Unkept>, Refused> {
    changes_in(kept_changes(session), reach)
}

/// Returns `kept`, or refuses it if it was kept in a folder outside the projects `reach` holds.
fn changes_in(
    kept: Result<snapshots::Store, ipc::Unkept>,
    reach: &Reach,
) -> Result<Result<snapshots::Store, ipc::Unkept>, Refused> {
    if let Ok(store) = &kept
        && !store.roots().all(|root| reach.covers(root))
    {
        return Err(Refused::FolderNotOffered);
    }
    Ok(kept)
}

/// Returns a store's error in words, with what caused it, for the window.
fn unkept(error: &snapshots::Error) -> ipc::Unkept {
    let mut words = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        words.push_str(": ");
        words.push_str(&cause.to_string());
        source = cause.source();
    }
    ipc::Unkept(words)
}

/// Sends a transcript's lines to the window in pieces that fit messages, stopping if the
/// window is gone.
fn send_lines(request: ActId, lines: &[String], pieces: &mpsc::Sender<FromDaemon>) {
    let mut text = String::with_capacity(lines.iter().map(|line| line.len() + 1).sum());
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    for piece in ipc::chunks(&text).filter(|piece| !piece.is_empty()) {
        let lines = FromDaemon::Lines {
            request,
            text: piece.to_owned(),
        };
        if pieces.blocking_send(lines).is_err() {
            tracing::debug!("a window gone as its transcript was read");
            return;
        }
    }
}

/// Sends a large overview as `FromDaemon::OverviewChunk`s that each fit `ipc::MAX_MESSAGE`,
/// and returns the last projects, for `Answer::Overview`.
fn chunk_overview(
    request: ActId,
    overviews: Vec<ProjectOverview>,
    pieces: &Outbox,
) -> Vec<ProjectOverview> {
    let mut batch: Vec<ProjectOverview> = Vec::new();
    for project in overviews {
        batch.push(project);
        let fits = ipc::frame(&FromDaemon::OverviewChunk {
            request,
            projects: batch.clone(),
        })
        .is_ok();
        if !fits && batch.len() > 1 {
            let overflowed = batch.pop();
            let chunk = FromDaemon::OverviewChunk {
                request,
                projects: std::mem::take(&mut batch),
            };
            if pieces.blocking_send(chunk).is_err() {
                tracing::debug!("a window gone as its overview was read");
                return Vec::new();
            }
            if let Some(overflowed) = overflowed {
                batch.push(overflowed);
            }
        }
    }
    batch
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_markdown_file_is_read_only_inside_its_project_links_resolved() {
        let dir = std::env::temp_dir().join(format!("warte-md-links-{}", std::process::id()));
        let project = dir.join("project");
        std::fs::create_dir_all(project.join("docs")).expect("a scratch project");
        std::fs::write(project.join("docs/notes.md"), "# Notes\n").expect("written");
        std::fs::write(dir.join("secret"), "key\n").expect("written");
        std::os::unix::fs::symlink(dir.join("secret"), project.join("leak.md")).expect("linked");
        std::os::unix::fs::symlink(&dir, project.join("up")).expect("linked");
        std::os::unix::fs::symlink(project.join("docs/notes.md"), project.join("here.md"))
            .expect("linked");

        let read = |path: &str| read_markdown_file(&project, Path::new(path));
        assert_eq!(read("docs/notes.md").as_deref(), Ok("# Notes\n"));
        assert_eq!(read("./here.md").as_deref(), Ok("# Notes\n"));
        assert!(read("leak.md").is_err_and(|why| why.contains("leads out")));
        assert!(read("up/project/docs/notes.md").is_ok());
        std::fs::write(dir.join("outside.md"), "# Out\n").expect("written");
        assert!(read("up/outside.md").is_err_and(|why| why.contains("leads out")));
        std::fs::remove_dir_all(&dir).expect("cleaned up");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_fifo_named_like_markdown_is_refused_without_waiting_for_a_writer() {
        use rustix::fs::{CWD, FileType, Mode, mknodat};

        let project = std::env::temp_dir().join(format!("warte-md-fifo-{}", std::process::id()));
        std::fs::create_dir_all(&project).expect("a scratch project");
        let fifo = project.join("notes.md");
        mknodat(CWD, &fifo, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0).expect("a fifo");

        assert!(
            read_markdown_file(&project, Path::new("notes.md"))
                .is_err_and(|why| why.contains("not a regular file"))
        );
        std::fs::remove_dir_all(&project).expect("cleaned up");
    }

    #[test]
    fn external_sessions_merge_dedup_and_sort_by_modified() {
        let dir = std::env::temp_dir().join(format!("warte-merge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch dir");
        let now = SystemTime::now();
        let (now, earlier) = (Some(now), Some(now - Duration::from_secs(60)));
        let local_id = SessionId::new_random();
        let new_ext_id = SessionId::for_external(Backend::Opencode, "ses_new1");
        let other_dir = dir.join("other");
        std::fs::create_dir_all(&other_dir).expect("other dir");

        let local = vec![SessionInfo {
            backend: Backend::Agy,
            id: local_id.clone(),
            title: "Local agy".to_owned(),
            modified: earlier,
            worktree: None,
            last_said: None,
        }];
        let external = vec![
            // The same session as the local one, listed by agy too: listed once.
            ExternalSession {
                backend: Backend::Agy,
                raw_id: local_id.as_str().to_owned(),
                id: local_id.clone(),
                cwd: dir.clone(),
                title: "Duplicate".to_owned(),
                modified: now,
            },
            ExternalSession {
                backend: Backend::Opencode,
                raw_id: "ses_new1".to_owned(),
                id: new_ext_id.clone(),
                cwd: dir.clone(),
                title: "External opencode".to_owned(),
                modified: now,
            },
            ExternalSession {
                backend: Backend::Opencode,
                raw_id: "ses_other".to_owned(),
                id: SessionId::for_external(Backend::Opencode, "ses_other"),
                cwd: other_dir,
                title: "Other project".to_owned(),
                modified: now,
            },
        ];
        let merged = merge_sessions(local, &external, &dir, 10);
        let ids: Vec<(SessionId, Backend)> = merged
            .iter()
            .map(|session| (session.id.clone(), session.backend))
            .collect();
        assert_eq!(
            ids,
            [(new_ext_id, Backend::Opencode), (local_id, Backend::Agy),]
        );
        std::fs::remove_dir_all(&dir).expect("scratch cleaned");
    }

    #[test]
    fn a_sessions_memory_opens_and_a_file_elsewhere_is_outside() {
        let dir = std::env::temp_dir().join(format!("warte-memory-{}", std::process::id()));
        let home = ClaudeHome::moved_to(dir.join("claude"));
        let project = dir.join("project");
        let memory = home.project_folder(&project).join("memory");
        let elsewhere = dir.join("elsewhere");
        for folder in [&project, &memory, &elsewhere] {
            std::fs::create_dir_all(folder).expect("scratch folders");
        }
        std::fs::write(project.join("notes.md"), "# Notes").expect("a note");
        std::fs::write(memory.join("decision.md"), "# Kept").expect("a memory");
        std::fs::write(elsewhere.join("other.md"), "# Other").expect("another file");

        assert_eq!(
            read_markdown_file(&home, &project, Path::new("notes.md")),
            Ok("# Notes".to_owned())
        );
        assert_eq!(
            read_markdown_file(&home, &project, &memory.join("decision.md")),
            Ok("# Kept".to_owned()),
            "Claude Code's memory for the project is the session's own"
        );
        assert_eq!(
            read_markdown_file(&home, &project, &elsewhere.join("other.md")),
            Err(ipc::MarkdownUnread::Outside(elsewhere.join("other.md")))
        );
        let other_project = dir.join("other-project");
        std::fs::create_dir_all(&other_project).expect("another project");
        assert_eq!(
            read_markdown_file(&home, &other_project, &memory.join("decision.md")),
            Err(ipc::MarkdownUnread::Outside(memory.join("decision.md"))),
            "another project's memory isn't this session's"
        );
        std::fs::remove_dir_all(&dir).expect("scratch cleaned");
    }

    #[test]
    fn open_sessions_are_named_however_old_they_are() {
        let dir = std::env::temp_dir().join(format!("warte-open-{}", std::process::id()));
        let home = ClaudeHome::moved_to(dir.clone());
        let cwd = dir.join("app");
        let write = |id: &SessionId, title: &str| {
            let transcript = sessions::transcript_path(&home, &cwd, id);
            std::fs::create_dir_all(transcript.parent().expect("a folder")).expect("a project");
            let line = serde_json::json!({ "type": "summary", "summary": title });
            std::fs::write(&transcript, format!("{line}\n")).expect("a transcript");
            transcript
        };
        let old = SessionId::new_random();
        std::fs::File::options()
            .write(true)
            .open(write(&old, "Old work"))
            .and_then(|file| file.set_modified(SystemTime::now() - Duration::from_secs(3600)))
            .expect("written an hour ago");
        for newer in 0..OVERVIEW_SESSIONS {
            write(&SessionId::new_random(), &format!("Newer {newer}"));
        }
        let mut overviews = vec![ProjectOverview {
            path: cwd.clone(),
            modified: None,
            sessions: sessions::list(&home, &cwd, OVERVIEW_SESSIONS, Vec::new()),
        }];
        let listed = |overviews: &[ProjectOverview], id: &SessionId| -> Vec<(PathBuf, String)> {
            overviews
                .iter()
                .flat_map(|project| {
                    project
                        .sessions
                        .iter()
                        .filter(|session| &session.id == id)
                        .map(|session| (project.path.clone(), session.title.clone()))
                })
                .collect()
        };
        assert_eq!(listed(&overviews, &old), [], "older than the newest five");

        let elsewhere = dir.join("elsewhere");
        let opencode = SessionId::for_external(Backend::Opencode, "ses_open");
        let gone = SessionId::new_random();
        let open = [
            OpenSession {
                session: old.clone(),
                folder: cwd.clone(),
                backend: Backend::Claude,
            },
            OpenSession {
                session: opencode.clone(),
                folder: elsewhere.clone(),
                backend: Backend::Opencode,
            },
            OpenSession {
                session: gone.clone(),
                folder: cwd.clone(),
                backend: Backend::Claude,
            },
        ];
        let external = [ExternalSession {
            backend: Backend::Opencode,
            raw_id: "ses_open".to_owned(),
            id: opencode.clone(),
            cwd: elsewhere.clone(),
            title: "Opencode work".to_owned(),
            modified: Some(SystemTime::now()),
        }];
        add_open(&home, &mut overviews, &open, &external);

        assert_eq!(
            listed(&overviews, &old),
            [(cwd.clone(), "Old work".to_owned())]
        );
        assert_eq!(
            listed(&overviews, &opencode),
            [(elsewhere, "Opencode work".to_owned())]
        );
        assert_eq!(listed(&overviews, &gone), [], "no transcript left");
        std::fs::remove_dir_all(&dir).expect("scratch cleaned");
    }

    #[test]
    fn a_session_listed_without_a_time_comes_last_and_undated() {
        let dir = std::env::temp_dir();
        let dated = SessionInfo {
            backend: Backend::Claude,
            id: SessionId::new_random(),
            title: "Dated".to_owned(),
            modified: Some(SystemTime::UNIX_EPOCH),
            worktree: None,
            last_said: None,
        };
        let undated = ExternalSession {
            backend: Backend::Opencode,
            raw_id: "ses_undated".to_owned(),
            id: SessionId::for_external(Backend::Opencode, "ses_undated"),
            cwd: dir.clone(),
            title: "Undated".to_owned(),
            modified: None,
        };
        let merged = merge_sessions(
            vec![dated.clone()],
            std::slice::from_ref(&undated),
            &dir,
            10,
        );
        let listed: Vec<_> = merged
            .iter()
            .map(|session| (&session.id, session.modified))
            .collect();
        assert_eq!(listed, [(&dated.id, dated.modified), (&undated.id, None)]);
        let projects = merge_projects(Vec::new(), &[undated]);
        assert_eq!(
            projects
                .iter()
                .map(|project| project.modified)
                .collect::<Vec<_>>(),
            [None]
        );
    }

    #[test]
    fn a_device_reads_a_session_kept_under_another_project_only_if_it_reaches_it() {
        let dir = std::env::temp_dir().join(format!("warte-reach-{}", std::process::id()));
        let home = ClaudeHome::moved_to(dir.join("claude"));
        let (offered, elsewhere) = (PathBuf::from("/work/app"), PathBuf::from("/private/notes"));
        let id = SessionId::new_random();
        let moved = sessions::transcript_path(&home, &elsewhere, &id);
        std::fs::create_dir_all(moved.parent().expect("a project")).expect("a scratch project");
        let line = format!(
            "{{\"type\":\"user\",\"cwd\":\"{}\"}}\n",
            elsewhere.display()
        );
        std::fs::write(&moved, line).expect("written");
        let (pieces, _said) = mpsc::channel(16);
        let read = |reach: &Reach, read: Read| {
            read_for(&home, ActId::default(), read, &pieces, &[], reach)
        };
        let transcript = |place| Read::Transcript { place, from: 0 };
        let device = Reach::Projects(BTreeSet::from([offered.clone()]));
        let both = Reach::Projects(BTreeSet::from([offered.clone(), elsewhere.clone()]));
        let session = Place::Session {
            cwd: offered.clone(),
            id: id.clone(),
        };

        let own = sessions::transcript_path(&home, &offered, &id);
        assert!(matches!(
            read(&device, transcript(session.clone())),
            Ok(Answer::Transcript { path, read: Err(ipc::Unread::NotWritten) }) if path == own
        ));
        assert!(matches!(
            read(&both, transcript(session.clone())),
            Ok(Answer::Transcript { path, read: Ok(_) }) if path == moved
        ));
        assert!(matches!(
            read(&Reach::Everything, transcript(session)),
            Ok(Answer::Transcript { path, read: Ok(_) }) if path == moved
        ));
        let task = crate::external::wire::SubagentTask::try_from("a1b2c3".to_owned())
            .expect("subagent task");
        assert!(matches!(
            read(&device, transcript(Place::Subagent { cwd: offered, id: id.clone(), task: task.clone() })),
            Ok(Answer::Transcript { path, .. }) if path == sessions::transcript_of(&own, &task)
        ));
        assert!(matches!(
            read(&both, transcript(Place::Path(moved))),
            Err(Refused::FolderNotOffered)
        ));

        assert!(matches!(
            read(&device, Read::Saved(id.clone())),
            Err(Refused::FolderNotOffered)
        ));
        assert!(matches!(
            read(&both, Read::Saved(id)),
            Ok(Answer::Saved(sessions::Saved::StartedIn(folder))) if folder == elsewhere
        ));
        std::fs::remove_dir_all(&dir).expect("cleaned up");
    }

    #[test]
    fn a_device_reads_only_changes_kept_in_a_project_it_reaches() {
        let dir = std::env::temp_dir().join(format!("warte-reach-changes-{}", std::process::id()));
        let (state, project) = (dir.join("state"), dir.join("work/app"));
        std::fs::create_dir_all(&project).expect("a scratch project");
        let session = SessionId::new_random();
        snapshots::Store::open(&state, &session)
            .and_then(|mut store| store.turn_started(&project))
            .expect("a turn kept");
        let reached = |folder: &Path| {
            let kept = snapshots::Store::open(&state, &session).map_err(|error| unkept(&error));
            changes_in(kept, &Reach::Projects(BTreeSet::from([folder.to_owned()])))
                .is_ok_and(|kept| kept.is_ok())
        };
        assert!(reached(&project));
        assert!(reached(&dir.join("work")), "kept inside a project reached");
        assert!(!reached(&dir.join("work/other")));
        std::fs::remove_dir_all(&dir).expect("cleaned up");
    }

    #[test]
    fn a_device_is_told_which_programs_are_installed_and_nothing_of_where() {
        let device = doctor(&Reach::Projects(BTreeSet::new()));
        assert_eq!(device.files, None);
        assert!(
            device
                .programs
                .iter()
                .all(|program| !matches!(program.found, ipc::ProgramFound::At(_)))
        );
        let here = doctor(&Reach::Everything);
        assert!(here.files.is_some());
        assert_eq!(
            here.programs
                .iter()
                .map(|program| program.found != ipc::ProgramFound::NotOnPath)
                .collect::<Vec<_>>(),
            device
                .programs
                .iter()
                .map(|program| program.found == ipc::ProgramFound::Installed)
                .collect::<Vec<_>>(),
            "the same programs found"
        );
    }

    #[test]
    fn resolve_maps_agy_brain_logs_to_agy_steps() {
        if let Some(brain) = agy::brain() {
            let log = brain
                .join("8287c7b4-6f01-4d71-95bf-8379dbf2fefa")
                .join(".system_generated/logs/transcript.jsonl");
            assert!(matches!(
                resolve(&ClaudeHome::moved_to(PathBuf::from("/nowhere")), &Place::Path(log.clone())),
                Source::AgySteps(path) if path == log
            ));
        }
    }

    #[test]
    fn a_transcripts_lines_come_in_pieces_that_fit_messages() {
        let lines = vec![
            "short".to_owned(),
            "é".repeat(3 * ipc::MAX_CHUNK),
            "also short".to_owned(),
        ];
        let (pieces, mut received) = mpsc::channel(64);
        send_lines(ActId::default(), &lines, &pieces);
        drop(pieces);
        let mut text = String::new();
        while let Ok(FromDaemon::Lines { text: piece, .. }) = received.try_recv() {
            let sent = crate::ipc::frame(&FromDaemon::Lines {
                request: ActId::default(),
                text: piece.clone(),
            });
            assert!(sent.is_ok(), "a piece of {} bytes didn't fit", piece.len());
            text.push_str(&piece);
        }
        let mut splitter = ipc::LineSplitter::default();
        assert_eq!(splitter.push(text.as_bytes()), lines);
    }

    #[test]
    fn a_thousand_sessions_fit_a_message() {
        let session = |at: usize| sessions::SessionInfo {
            backend: crate::provider::Backend::Claude,
            id: crate::ids::SessionId::from(uuid::Uuid::from_u128(at as u128)),
            title: "x".repeat(300),
            modified: Some(std::time::SystemTime::now()),
            worktree: None,
            last_said: None,
        };
        let answer = FromDaemon::Answer {
            request: ActId::default(),
            answer: Answer::Sessions((0..MOST_SESSIONS).map(session).collect()),
        };
        assert!(crate::ipc::frame(&answer).is_ok());
    }

    #[test]
    fn large_overviews_are_chunked_so_each_message_fits() {
        let now = Some(std::time::SystemTime::now());
        let make_project = |idx: usize| ProjectOverview {
            path: PathBuf::from(format!("/code/project-{idx}-{}", "x".repeat(400))),
            modified: now,
            sessions: (0..OVERVIEW_SESSIONS)
                .map(|sub| sessions::SessionInfo {
                    backend: crate::provider::Backend::Claude,
                    id: crate::ids::SessionId::from(uuid::Uuid::from_u128(
                        u128::try_from(idx * 10 + sub).unwrap_or(0),
                    )),
                    title: "title ".repeat(200),
                    modified: now,
                    worktree: None,
                    last_said: Some("sentence ".repeat(200)),
                })
                .collect(),
        };
        let total = 150;
        let all: Vec<ProjectOverview> = (0..total).map(make_project).collect();
        let (pieces, mut received) = mpsc::channel(64);
        let tail = chunk_overview(ActId::default(), all, &pieces);
        drop(pieces);
        let mut collected = Vec::new();
        while let Ok(FromDaemon::OverviewChunk { projects, .. }) = received.try_recv() {
            let framed = FromDaemon::OverviewChunk {
                request: ActId::default(),
                projects: projects.clone(),
            };
            assert!(ipc::frame(&framed).is_ok());
            collected.extend(projects);
        }
        assert!(!collected.is_empty(), "expected chunking across messages");
        let answer = FromDaemon::Answer {
            request: ActId::default(),
            answer: Answer::Overview(tail.clone()),
        };
        assert!(ipc::frame(&answer).is_ok());
        collected.extend(tail);
        assert_eq!(collected.len(), total);
    }
}
