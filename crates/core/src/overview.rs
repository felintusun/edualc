//! Start-page cards and the "Needs you" list, joined from known projects, running terminal
//! sessions, and sessions the daemon hosts.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use web_time::SystemTime;

use crate::ids::SessionId;
use crate::ipc::{Hosted, HostedId, HostedState, ProjectOverview};
use crate::provider::{Program, SignInWith};
use crate::sessions::{self, LiveSession, LiveStatus, SessionInfo};
use crate::settings::{OpenSession, ProjectMark, ProjectSort, RecentProject};

const CARD_SESSIONS: usize = 5;

#[derive(Debug, Clone, Copy)]
pub struct Options<'a> {
    pub marks: &'a BTreeMap<PathBuf, ProjectMark>,
    pub recent: &'a [RecentProject],
    pub sort: ProjectSort,
    pub open: &'a [OpenSession],
}

impl Options<'_> {
    fn is_removed(&self, folder: &Path) -> bool {
        self.marks.get(folder) == Some(&ProjectMark::Removed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub path: PathBuf,
    pub name: String,
    pub modified: Option<SystemTime>,
    pub needs_you: usize,
    pub running: usize,
    pub last_said: Option<String>,
    pub sessions: Vec<CardSession>,
    pub pinned: bool,
    pub hidden: bool,
}

/// Which session an item opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionRef {
    /// One that Warte's daemon runs.
    Hosted {
        hosted: HostedId,
        session: SessionId,
    },
    /// One another program runs, or a saved one.
    Session(SessionId),
}

impl SessionRef {
    /// Claude Code's id for it.
    pub fn session(&self) -> &SessionId {
        match self {
            Self::Hosted { session, .. } | Self::Session(session) => session,
        }
    }

    pub fn hosted(&self) -> Option<HostedId> {
        match self {
            Self::Hosted { hosted, .. } => Some(*hosted),
            Self::Session(_) => None,
        }
    }

    fn of(hosted: &Hosted) -> Self {
        Self::Hosted {
            hosted: hosted.id,
            session: hosted.session.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardSession {
    pub opens: SessionRef,
    pub title: String,
    pub state: Option<LiveStatus>,
    pub modified: Option<SystemTime>,
    pub last_said: Option<String>,
    pub program: Program,
    pub worktree: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingItem {
    pub opens: SessionRef,
    pub project_path: PathBuf,
    pub project_name: String,
    pub session_title: String,
    pub question: String,
    pub since: Option<SystemTime>,
    pub program: Program,
    /// Set when another `warten` window currently has this session open.
    pub attached: bool,
    /// Full inline approval details for tool calls; `None` for plans, questions, or external
    /// terminal sessions.
    pub approval: Option<crate::ipc::PendingApproval>,
}

/// A session you have open, as the start page lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenItem {
    pub opens: SessionRef,
    pub project_path: PathBuf,
    pub project_name: String,
    pub title: String,
    /// How its process is doing; `None` while none runs it.
    pub state: Option<LiveStatus>,
    pub modified: Option<SystemTime>,
    pub program: Program,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    pub cards: Vec<Card>,
    pub waiting: Vec<WaitingItem>,
    /// In the order you opened them.
    pub open: Vec<OpenItem>,
}

pub fn cards(
    projects: &[ProjectOverview],
    live: &[LiveSession],
    hosted: &[Hosted],
    home: Option<&Path>,
) -> Vec<Card> {
    build(projects, live, hosted, home).cards
}

pub fn build(
    projects: &[ProjectOverview],
    live: &[LiveSession],
    hosted: &[Hosted],
    home: Option<&Path>,
) -> Built {
    let options = Options {
        marks: &BTreeMap::new(),
        recent: &[],
        sort: ProjectSort::default(),
        open: &[],
    };
    build_with(projects, live, hosted, home, &options)
}

pub fn build_with(
    projects: &[ProjectOverview],
    live: &[LiveSession],
    hosted: &[Hosted],
    home: Option<&Path>,
    options: &Options<'_>,
) -> Built {
    let entries = collect_projects(projects, live, hosted, home, options);
    let paths: Vec<&Path> = entries.iter().map(|entry| entry.path.as_path()).collect();
    let names = distinct_names(&paths);

    let project_paths: HashSet<PathBuf> = entries.iter().map(|entry| entry.path.clone()).collect();
    let mut cards = Vec::with_capacity(entries.len());
    let mut build = CardBuild {
        live,
        hosted,
        project_paths: &project_paths,
        matched_hosted: HashSet::new(),
        matched_live: HashSet::new(),
        waiting: Vec::new(),
    };

    for (entry, name) in entries.into_iter().zip(names) {
        let mark = options.marks.get(&entry.path);
        let pinned = mark == Some(&ProjectMark::Pinned);
        let hidden = mark == Some(&ProjectMark::Hidden);
        let card = build_card(&entry, &name, pinned, hidden, &mut build);
        cards.push(card);
    }

    let CardBuild {
        matched_hosted,
        mut matched_live,
        mut waiting,
        ..
    } = build;

    // Waiting sessions whose folder wasn't turned into a card (for instance `$HOME`) keep
    // showing under "Needs you" so nothing waiting for an answer goes unseen.
    for item in hosted {
        if matched_hosted.contains(&item.id) {
            continue;
        }
        if let HostedState::Waiting {
            question,
            since,
            approval,
        } = &item.state
        {
            // Claude Code's record of the same process isn't listed again below.
            matched_live.insert(item.session.clone());
            let matching_live = live.iter().find(|live| live.id == item.session);
            let session_title = matching_live.map_or_else(
                || "Running session".to_owned(),
                |live| live.title.clone().unwrap_or_else(|| live.name.clone()),
            );
            waiting.push(WaitingItem {
                opens: SessionRef::of(item),
                project_path: item.cwd.clone(),
                project_name: sessions::folder_name(&item.cwd),
                session_title,
                question: question.clone(),
                since: Some(*since),
                program: Program::of(item.backend, item.sign_in),
                attached: item.attached,
                approval: approval.clone(),
            });
        }
    }
    for item in live {
        if matched_live.contains(&item.id) {
            continue;
        }
        if item.status == LiveStatus::Waiting {
            waiting.push(WaitingItem {
                opens: SessionRef::Session(item.id.clone()),
                project_path: item.cwd.clone(),
                project_name: sessions::folder_name(&item.cwd),
                session_title: item.title.clone().unwrap_or_else(|| item.name.clone()),
                question: "Waiting for your answer".to_owned(),
                since: None,
                program: Program::of(item.backend, SignInWith::Account),
                attached: false,
                approval: None,
            });
        }
    }

    cards.sort_by(|left, right| match options.sort {
        ProjectSort::PinnedFirst => (
            std::cmp::Reverse(left.pinned),
            std::cmp::Reverse(left.needs_you > 0),
            std::cmp::Reverse(left.needs_you),
            std::cmp::Reverse(left.running > 0),
            std::cmp::Reverse(left.modified),
            &left.path,
        )
            .cmp(&(
                std::cmp::Reverse(right.pinned),
                std::cmp::Reverse(right.needs_you > 0),
                std::cmp::Reverse(right.needs_you),
                std::cmp::Reverse(right.running > 0),
                std::cmp::Reverse(right.modified),
                &right.path,
            )),
        ProjectSort::Recent => (
            std::cmp::Reverse(left.needs_you > 0),
            std::cmp::Reverse(left.needs_you),
            std::cmp::Reverse(left.running > 0),
            std::cmp::Reverse(left.modified),
            &left.path,
        )
            .cmp(&(
                std::cmp::Reverse(right.needs_you > 0),
                std::cmp::Reverse(right.needs_you),
                std::cmp::Reverse(right.running > 0),
                std::cmp::Reverse(right.modified),
                &right.path,
            )),
    });

    waiting.sort_by(|left, right| {
        let time_key = |since: Option<SystemTime>| match since {
            Some(at) => (0_u8, at),
            None => (1_u8, SystemTime::UNIX_EPOCH),
        };
        (
            time_key(left.since),
            &left.project_name,
            &left.session_title,
        )
            .cmp(&(
                time_key(right.since),
                &right.project_name,
                &right.session_title,
            ))
    });

    let open = options
        .open
        .iter()
        .map(|kept| open_item(kept, projects, live, hosted))
        .collect();

    Built {
        cards,
        waiting,
        open,
    }
}

/// Returns open session `kept` as its process, if one runs it, and its transcript say.
fn open_item(
    kept: &OpenSession,
    projects: &[ProjectOverview],
    live: &[LiveSession],
    hosted: &[Hosted],
) -> OpenItem {
    let running_here = hosted.iter().find(|item| item.session == kept.session);
    let running_elsewhere = live.iter().find(|item| item.id == kept.session);
    let saved = projects
        .iter()
        .flat_map(|project| &project.sessions)
        .find(|session| session.id == kept.session);
    let state = match running_here.map(|item| &item.state) {
        Some(HostedState::Waiting { .. }) => Some(LiveStatus::Waiting),
        Some(HostedState::Busy) => Some(LiveStatus::Busy),
        Some(HostedState::Idle) => {
            Some(running_elsewhere.map_or(LiveStatus::Idle, |item| item.status))
        }
        None => running_elsewhere.map(|item| item.status),
    };
    let title = running_elsewhere
        .and_then(|item| item.title.clone())
        .or_else(|| saved.map(|session| session.title.clone()))
        .or_else(|| running_elsewhere.map(|item| item.name.clone()))
        .unwrap_or_else(|| {
            let id = kept.session.as_str();
            format!("Session {}", uuid_head(id).unwrap_or(id))
        });
    OpenItem {
        opens: running_here
            .map_or_else(|| SessionRef::Session(kept.session.clone()), SessionRef::of),
        project_path: kept.folder.clone(),
        project_name: sessions::folder_name(&kept.folder),
        title,
        state,
        modified: saved.and_then(|session| session.modified),
        program: Program::of(
            kept.backend,
            running_here.map_or(SignInWith::Account, |item| item.sign_in),
        ),
    }
}

fn collect_projects(
    projects: &[ProjectOverview],
    live: &[LiveSession],
    hosted: &[Hosted],
    home: Option<&Path>,
    options: &Options<'_>,
) -> Vec<ProjectOverview> {
    let mut seen: BTreeMap<PathBuf, usize> = BTreeMap::new();
    let mut entries: Vec<ProjectOverview> = Vec::new();
    for project in projects {
        if home == Some(project.path.as_path()) || options.is_removed(&project.path) {
            continue;
        }
        if let std::collections::btree_map::Entry::Vacant(slot) = seen.entry(project.path.clone()) {
            slot.insert(entries.len());
            entries.push(project.clone());
        }
    }
    for item in options.recent {
        if home == Some(item.path.as_path()) || options.is_removed(&item.path) {
            continue;
        }
        let opened = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(item.opened_secs));
        if let Some(&idx) = seen.get(&item.path) {
            if let Some(existing) = entries.get_mut(idx) {
                existing.modified = existing.modified.max(opened);
            }
        } else {
            seen.insert(item.path.clone(), entries.len());
            entries.push(ProjectOverview {
                path: item.path.clone(),
                modified: opened,
                sessions: Vec::new(),
            });
        }
    }
    let now = Some(SystemTime::now());
    for item in hosted {
        if home == Some(item.cwd.as_path())
            || options.is_removed(&item.cwd)
            || matches_known_project(projects, item)
        {
            continue;
        }
        if let std::collections::btree_map::Entry::Vacant(slot) = seen.entry(item.cwd.clone()) {
            slot.insert(entries.len());
            entries.push(ProjectOverview {
                path: item.cwd.clone(),
                modified: now,
                sessions: Vec::new(),
            });
        }
    }
    for item in live {
        if home == Some(item.cwd.as_path()) || options.is_removed(&item.cwd) {
            continue;
        }
        if let std::collections::btree_map::Entry::Vacant(slot) = seen.entry(item.cwd.clone()) {
            slot.insert(entries.len());
            entries.push(ProjectOverview {
                path: item.cwd.clone(),
                modified: now,
                sessions: Vec::new(),
            });
        }
    }
    entries
}

fn matches_known_project(projects: &[ProjectOverview], hosted: &Hosted) -> bool {
    projects.iter().any(|project| {
        project
            .sessions
            .iter()
            .any(|saved| saved.id == hosted.session)
    })
}

/// Shared state across project cards so each hosted or live session is claimed by at most one
/// card and counted once in `waiting`.
struct CardBuild<'a> {
    live: &'a [LiveSession],
    hosted: &'a [Hosted],
    project_paths: &'a HashSet<PathBuf>,
    matched_hosted: HashSet<HostedId>,
    matched_live: HashSet<SessionId>,
    waiting: Vec<WaitingItem>,
}

fn build_card(
    project: &ProjectOverview,
    project_name: &str,
    pinned: bool,
    hidden: bool,
    build: &mut CardBuild<'_>,
) -> Card {
    let saved_by_id: BTreeMap<&SessionId, &SessionInfo> = project
        .sessions
        .iter()
        .map(|session| (&session.id, session))
        .collect();
    let live_by_id: BTreeMap<&SessionId, &LiveSession> = build
        .live
        .iter()
        .map(|session| (&session.id, session))
        .collect();

    let mut sessions = Vec::new();
    let mut active_ids: HashSet<SessionId> = HashSet::new();
    let mut needs_you = 0_usize;
    let mut running = 0_usize;

    // A running session belongs to the card for its own working folder when one exists; only
    // when no card exists for `item.cwd` does a parent repository card claim it via `saved_by_id`.
    let project_hosted: Vec<&Hosted> = build
        .hosted
        .iter()
        .filter(|item| {
            !build.matched_hosted.contains(&item.id)
                && (item.cwd == project.path
                    || (!build.project_paths.contains(&item.cwd)
                        && saved_by_id.contains_key(&item.session)))
        })
        .collect();

    for item in project_hosted {
        build.matched_hosted.insert(item.id);
        running += 1;
        let matching_live = live_by_id.get(&item.session).copied();
        let matching_saved = saved_by_id.get(&item.session).copied();
        // Claude Code's record of the same process isn't listed again below.
        active_ids.insert(item.session.clone());
        build.matched_live.insert(item.session.clone());
        let state = match &item.state {
            HostedState::Waiting { .. } => LiveStatus::Waiting,
            HostedState::Busy => LiveStatus::Busy,
            HostedState::Idle => matching_live.map_or(LiveStatus::Idle, |live| live.status),
        };
        let title = matching_live
            .and_then(|live| live.title.clone())
            .or_else(|| matching_saved.map(|saved| saved.title.clone()))
            .or_else(|| matching_live.map(|live| live.name.clone()))
            .unwrap_or_else(|| "Running session".to_owned());
        let modified = matching_saved.map_or(project.modified, |saved| saved.modified);
        let program = Program::of(item.backend, item.sign_in);
        let worktree = matching_live
            .and_then(|live| live.worktree.as_ref().map(|wt| wt.name.clone()))
            .or_else(|| {
                matching_saved.and_then(|saved| saved.worktree.as_ref().map(|wt| wt.name.clone()))
            });
        let last_said = matching_saved.and_then(|saved| saved.last_said.clone());

        if let HostedState::Waiting {
            question,
            since,
            approval,
        } = &item.state
        {
            needs_you += 1;
            build.waiting.push(WaitingItem {
                opens: SessionRef::of(item),
                project_path: project.path.clone(),
                project_name: project_name.to_owned(),
                session_title: title.clone(),
                question: question.clone(),
                since: Some(*since),
                program,
                attached: item.attached,
                approval: approval.clone(),
            });
        } else if state == LiveStatus::Waiting {
            needs_you += 1;
            build.waiting.push(WaitingItem {
                opens: SessionRef::of(item),
                project_path: project.path.clone(),
                project_name: project_name.to_owned(),
                session_title: title.clone(),
                question: "Waiting for your answer".to_owned(),
                since: None,
                program,
                attached: item.attached,
                approval: None,
            });
        }

        sessions.push(CardSession {
            opens: SessionRef::of(item),
            title,
            state: Some(state),
            modified,
            last_said,
            program,
            worktree,
        });
    }

    for item in build.live {
        if item.cwd != project.path
            || active_ids.contains(&item.id)
            || build.matched_live.contains(&item.id)
        {
            continue;
        }
        build.matched_live.insert(item.id.clone());
        active_ids.insert(item.id.clone());
        running += 1;
        let matching_saved = saved_by_id.get(&item.id).copied();
        let title = item
            .title
            .clone()
            .or_else(|| matching_saved.map(|saved| saved.title.clone()))
            .unwrap_or_else(|| item.name.clone());
        let program = Program::of(item.backend, SignInWith::Account);
        let worktree = item
            .worktree
            .as_ref()
            .map(|wt| wt.name.clone())
            .or_else(|| {
                matching_saved.and_then(|saved| saved.worktree.as_ref().map(|wt| wt.name.clone()))
            });
        let last_said = matching_saved.and_then(|saved| saved.last_said.clone());
        let modified = matching_saved.map_or(project.modified, |saved| saved.modified);

        if item.status == LiveStatus::Waiting {
            needs_you += 1;
            build.waiting.push(WaitingItem {
                opens: SessionRef::Session(item.id.clone()),
                project_path: project.path.clone(),
                project_name: project_name.to_owned(),
                session_title: title.clone(),
                question: "Waiting for your answer".to_owned(),
                since: None,
                program,
                attached: false,
                approval: None,
            });
        }

        sessions.push(CardSession {
            opens: SessionRef::Session(item.id.clone()),
            title,
            state: Some(item.status),
            modified,
            last_said,
            program,
            worktree,
        });
    }

    for saved in &project.sessions {
        if active_ids.contains(&saved.id) {
            continue;
        }
        sessions.push(CardSession {
            opens: SessionRef::Session(saved.id.clone()),
            title: saved.title.clone(),
            state: None,
            modified: saved.modified,
            last_said: saved.last_said.clone(),
            program: Program::of(saved.backend, SignInWith::Account),
            worktree: saved.worktree.as_ref().map(|wt| wt.name.clone()),
        });
    }

    sessions.sort_by(|left, right| {
        (
            state_rank(left.state),
            std::cmp::Reverse(left.modified),
            &left.title,
        )
            .cmp(&(
                state_rank(right.state),
                std::cmp::Reverse(right.modified),
                &right.title,
            ))
    });

    let last_said = project
        .sessions
        .iter()
        .filter_map(|saved| saved.last_said.as_ref().map(|said| (saved.modified, said)))
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, said)| said.clone());

    let modified = project
        .sessions
        .iter()
        .map(|saved| saved.modified)
        .chain(std::iter::once(project.modified))
        .max()
        .unwrap_or(project.modified);

    sessions.truncate(CARD_SESSIONS);

    Card {
        path: project.path.clone(),
        name: project_name.to_owned(),
        modified,
        needs_you,
        running,
        last_said,
        sessions,
        pinned,
        hidden,
    }
}

fn state_rank(state: Option<LiveStatus>) -> u8 {
    match state {
        Some(LiveStatus::Waiting) => 0,
        Some(LiveStatus::Busy) => 1,
        Some(LiveStatus::Idle) => 2,
        Some(LiveStatus::Other) => 3,
        None => 4,
    }
}

/// Names each path by its folder's name; folders with the same name get the nearest parent that
/// tells them apart beside it: `project (ux)`, `project (work)`.
fn distinct_names(paths: &[&Path]) -> Vec<String> {
    let parts: Vec<Vec<String>> = paths
        .iter()
        .map(|path| {
            path.components()
                .filter_map(|component| match component {
                    std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                    std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
                    | std::path::Component::CurDir
                    | std::path::Component::ParentDir => None,
                })
                .collect()
        })
        .collect();

    let mut depth: Vec<usize> = vec![1; paths.len()];
    loop {
        let names: Vec<String> = parts
            .iter()
            .zip(&depth)
            .map(|(segments, take)| trailing_name(segments, *take))
            .collect();
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for name in &names {
            *counts.entry(name.as_str()).or_insert(0) += 1;
        }
        let mut widened = false;
        for (idx, name) in names.iter().enumerate() {
            let duplicate = counts.get(name.as_str()).is_some_and(|count| *count > 1);
            let available = parts.get(idx).map_or(0, Vec::len);
            let current = depth.get_mut(idx);
            if let Some(current) = current
                && duplicate
                && *current < available
            {
                *current += 1;
                widened = true;
            }
        }
        if !widened {
            return parts
                .iter()
                .zip(&depth)
                .map(|(segments, take)| told_apart(segments, *take))
                .collect();
        }
    }
}

fn trailing_name(segments: &[String], take: usize) -> String {
    let skip = segments.len().saturating_sub(take);
    let shown: Vec<&str> = segments.iter().skip(skip).map(String::as_str).collect();
    if shown.is_empty() {
        "/".to_owned()
    } else {
        shown.join("/")
    }
}

/// Returns the folder's name with `take` of its parents beside it, when that is what tells it
/// apart. A parent named by a UUID, such as a session's scratch folder, shows its first part.
fn told_apart(segments: &[String], take: usize) -> String {
    let Some(folder) = segments.last() else {
        return "/".to_owned();
    };
    let parent = take
        .checked_sub(1)
        .filter(|up| *up > 0)
        .and_then(|up| segments.len().checked_sub(up + 1))
        .and_then(|index| segments.get(index));
    match parent {
        Some(parent) => {
            let short = uuid_head(parent).unwrap_or(parent);
            format!("{folder} ({short})")
        }
        None => folder.clone(),
    }
}

/// Returns the first group of a UUID's hex digits, if `text` is one.
fn uuid_head(text: &str) -> Option<&str> {
    uuid::Uuid::try_parse(text)
        .ok()
        .and_then(|_| text.split('-').next())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::ipc::HostedId;
    use crate::provider::Backend;
    use crate::sessions::LiveKind;

    fn session_id(number: u128) -> SessionId {
        SessionId::from(uuid::Uuid::from_u128(number))
    }

    fn time(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn saved(number: u128, title: &str, modified: u64, last_said: Option<&str>) -> SessionInfo {
        SessionInfo {
            backend: Backend::Claude,
            id: session_id(number),
            title: title.to_owned(),
            modified: Some(time(modified)),
            worktree: None,
            last_said: last_said.map(ToOwned::to_owned),
        }
    }

    fn project(path: &str, modified: u64, sessions: Vec<SessionInfo>) -> ProjectOverview {
        ProjectOverview {
            path: PathBuf::from(path),
            modified: Some(time(modified)),
            sessions,
        }
    }

    fn hosted_session(id_num: u64, session: u128, cwd: &str, state: HostedState) -> Hosted {
        let mut id = HostedId::default();
        for _ in 0..id_num {
            id = id.next();
        }
        Hosted {
            id,
            session: session_id(session),
            cwd: PathBuf::from(cwd),
            backend: Backend::Claude,
            sign_in: SignInWith::Account,
            attached: false,
            parent: None,
            doing: String::new(),
            steps: 0,
            state,
        }
    }

    fn live_session(number: u128, cwd: &str, status: LiveStatus) -> LiveSession {
        LiveSession {
            pid: u32::try_from(number).unwrap_or(1),
            started: "1".to_owned(),
            id: session_id(number),
            cwd: PathBuf::from(cwd),
            name: format!("session-{number}"),
            title: Some(format!("Title {number}")),
            kind: LiveKind::Interactive,
            status,
            worktree: None,
            agents: 0,
            backend: Backend::Claude,
        }
    }

    #[test]
    fn open_sessions_stay_in_their_order_running_or_resting() {
        let open_in = |number: u128, folder: &str| OpenSession {
            session: session_id(number),
            folder: PathBuf::from(folder),
            backend: Backend::Claude,
        };
        let open = [
            open_in(7, "/code/app"),
            open_in(8, "/code/app"),
            open_in(9, "/code/tool"),
            open_in(10, "/code/gone"),
        ];
        let projects = [
            project("/code/app", 300, vec![saved(7, "Resting one", 120, None)]),
            project("/code/tool", 300, vec![saved(9, "Saved title", 250, None)]),
        ];
        let hosted = [hosted_session(
            1,
            8,
            "/code/app",
            HostedState::Waiting {
                question: "Allow Bash: ls".to_owned(),
                since: time(290),
                approval: None,
            },
        )];
        let live = [live_session(9, "/code/tool", LiveStatus::Busy)];
        let options = Options {
            marks: &BTreeMap::new(),
            recent: &[],
            sort: ProjectSort::default(),
            open: &open,
        };
        let built = build_with(&projects, &live, &hosted, None, &options);
        let shown: Vec<(&str, &str, Option<LiveStatus>, bool)> = built
            .open
            .iter()
            .map(|item| {
                (
                    item.title.as_str(),
                    item.project_name.as_str(),
                    item.state,
                    item.opens.hosted().is_some(),
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("Resting one", "app", None, false),
                // Nothing names it but its id.
                ("Session 00000000", "app", Some(LiveStatus::Waiting), true),
                // A terminal's process says its own title.
                ("Title 9", "tool", Some(LiveStatus::Busy), false),
                ("Session 00000000", "gone", None, false),
            ]
        );
        assert_eq!(
            built.open.first().and_then(|item| item.modified),
            Some(time(120))
        );
    }

    #[test]
    fn needs_you_comes_first_and_orders_projects_by_count_and_recency() {
        let projects = [
            project(
                "/code/idle-new",
                500,
                vec![saved(1, "Refactor", 500, Some("Done."))],
            ),
            project(
                "/code/one-wait",
                200,
                vec![saved(2, "Tests", 200, Some("Running cargo test."))],
            ),
            project(
                "/code/two-wait",
                100,
                vec![saved(3, "Lint", 100, None), saved(4, "Docs", 90, None)],
            ),
        ];
        let hosted = [
            hosted_session(
                1,
                2,
                "/code/one-wait",
                HostedState::Waiting {
                    question: "Allow Bash: cargo test".to_owned(),
                    since: time(190),
                    approval: None,
                },
            ),
            hosted_session(
                2,
                3,
                "/code/two-wait",
                HostedState::Waiting {
                    question: "Allow Edit: lib.rs".to_owned(),
                    since: time(95),
                    approval: None,
                },
            ),
            hosted_session(
                3,
                4,
                "/code/two-wait",
                HostedState::Waiting {
                    question: "Approve plan".to_owned(),
                    since: time(85),
                    approval: None,
                },
            ),
        ];
        let built = build(&projects, &[], &hosted, Some(Path::new("/home/you")));
        let order: Vec<(&str, usize, usize)> = built
            .cards
            .iter()
            .map(|card| (card.name.as_str(), card.needs_you, card.running))
            .collect();
        assert_eq!(
            order,
            [("two-wait", 2, 2), ("one-wait", 1, 1), ("idle-new", 0, 0),]
        );
        assert_eq!(built.waiting.len(), 3);
        assert_eq!(
            built.waiting.first().map(|w| w.question.as_str()),
            Some("Approve plan")
        );
    }

    #[test]
    fn a_session_the_daemon_runs_is_listed_once_by_its_name() {
        let projects = [project("/code/beep", 100, Vec::new())];
        let live = [LiveSession {
            title: None,
            ..live_session(7, "/code/beep", LiveStatus::Idle)
        }];
        let hosted = [hosted_session(1, 7, "/code/beep", HostedState::Idle)];
        let built = build(&projects, &live, &hosted, None);
        let beep = built.cards.first().expect("a card");
        let listed: Vec<(&str, Option<HostedId>)> = beep
            .sessions
            .iter()
            .map(|session| (session.title.as_str(), session.opens.hosted()))
            .collect();
        assert_eq!(listed, [("session-7", hosted.first().map(|item| item.id))]);
        assert_eq!(beep.running, 1);
    }

    #[test]
    fn projects_without_sessions_stay_listed_and_home_is_left_out() {
        let projects = [
            project(
                "/home/you",
                999,
                vec![saved(10, "Launched in home", 999, None)],
            ),
            project("/code/fresh", 100, Vec::new()),
            project(
                "/code/active",
                200,
                vec![saved(11, "Work", 200, Some("Ready."))],
            ),
        ];
        let live = [live_session(12, "/code/home-sibling", LiveStatus::Busy)];
        let cards = cards(&projects, &live, &[], Some(Path::new("/home/you")));
        let names: Vec<&str> = cards.iter().map(|card| card.name.as_str()).collect();
        assert!(!names.contains(&"you"));
        assert!(names.contains(&"fresh"));
        assert!(names.contains(&"home-sibling"));
        let fresh = cards
            .iter()
            .find(|card| card.name == "fresh")
            .expect("empty project card");
        assert!(fresh.sessions.is_empty());
        assert_eq!(fresh.last_said, None);
    }

    #[test]
    fn identical_folder_names_show_the_parent_that_tells_them_apart() {
        let names = distinct_names(&[
            Path::new("/home/you/ux/project"),
            Path::new("/home/you/work/project"),
            Path::new("/home/you/code/warte"),
        ]);
        assert_eq!(names, ["project (ux)", "project (work)", "warte"]);
    }

    #[test]
    fn a_parent_named_by_a_uuid_shows_its_first_part() {
        let names = distinct_names(&[
            Path::new("/tmp/0a1b2c3d-1111-4222-8333-444455556666/scratchpad/ux/project"),
            Path::new("/tmp/9f8e7d6c-1111-4222-8333-444455556666/scratchpad/ux/project"),
            Path::new("/project"),
        ]);
        assert_eq!(
            names,
            ["project (0a1b2c3d)", "project (9f8e7d6c)", "project"]
        );
    }

    #[test]
    fn pinned_hidden_sort_and_recent_projects_shape_cards() {
        let projects = [
            project("/code/older", 100, vec![saved(1, "Older", 100, None)]),
            project("/code/newer", 300, vec![saved(2, "Newer", 300, None)]),
            project("/code/hidden", 250, vec![saved(3, "Hidden", 250, None)]),
            project("/code/removed", 400, vec![saved(4, "Removed", 400, None)]),
        ];
        let marks = BTreeMap::from([
            (PathBuf::from("/code/older"), ProjectMark::Pinned),
            (PathBuf::from("/code/hidden"), ProjectMark::Hidden),
            (PathBuf::from("/code/removed"), ProjectMark::Removed),
            (PathBuf::from("/code/removed-recent"), ProjectMark::Removed),
        ]);
        let recent = [
            RecentProject {
                path: PathBuf::from("/code/brand-new"),
                opened_secs: 200,
            },
            RecentProject {
                path: PathBuf::from("/code/removed-recent"),
                opened_secs: 500,
            },
        ];

        let pinned_first = build_with(
            &projects,
            &[],
            &[],
            None,
            &Options {
                marks: &marks,
                recent: &recent,
                sort: ProjectSort::PinnedFirst,
                open: &[],
            },
        );
        let order: Vec<(&str, bool, bool)> = pinned_first
            .cards
            .iter()
            .map(|c| (c.name.as_str(), c.pinned, c.hidden))
            .collect();
        assert_eq!(
            order,
            [
                ("older", true, false),
                ("newer", false, false),
                ("hidden", false, true),
                ("brand-new", false, false),
            ]
        );

        let recent_only = build_with(
            &projects,
            &[],
            &[],
            None,
            &Options {
                marks: &marks,
                recent: &recent,
                sort: ProjectSort::Recent,
                open: &[],
            },
        );
        let recent_names: Vec<&str> = recent_only.cards.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(recent_names, ["newer", "hidden", "brand-new", "older"]);
    }

    #[test]
    fn worktree_session_listed_in_two_projects_counts_once_in_waiting() {
        // A worktree session appears in both the main repo's and the worktree's saved lists.
        let projects = [
            project(
                "/code/repo",
                200,
                vec![saved(9, "Bolero harnesses", 200, None)],
            ),
            project(
                "/code/repo-fuzz",
                200,
                vec![saved(9, "Bolero harnesses", 200, None)],
            ),
        ];
        let hosted = [hosted_session(
            1,
            9,
            "/code/repo-fuzz",
            HostedState::Waiting {
                question: "Allow opencode to run this command?".to_owned(),
                since: time(195),
                approval: None,
            },
        )];
        let live = [live_session(9, "/code/repo-fuzz", LiveStatus::Waiting)];
        let built = build(&projects, &live, &hosted, None);

        assert_eq!(built.waiting.len(), 1);
        assert_eq!(
            built.waiting.first().map(|w| w.project_name.as_str()),
            Some("repo-fuzz")
        );
        let counts: Vec<(&str, usize, usize)> = built
            .cards
            .iter()
            .map(|c| (c.name.as_str(), c.needs_you, c.running))
            .collect();
        assert_eq!(counts, [("repo-fuzz", 1, 1), ("repo", 0, 0)]);
    }

    #[test]
    fn hosted_backend_wins_over_a_live_record_without_a_transcript() {
        let projects = [project("/code/beep", 100, Vec::new())];
        let live = [live_session(7, "/code/beep", LiveStatus::Idle)];
        let hosted = [Hosted {
            backend: Backend::Agy,
            ..hosted_session(
                1,
                7,
                "/code/beep",
                HostedState::Waiting {
                    question: "Allow agy to run this command?".to_owned(),
                    since: time(100),
                    approval: None,
                },
            )
        }];
        let built = build(&projects, &live, &hosted, None);
        let session = built
            .cards
            .first()
            .and_then(|card| card.sessions.first())
            .expect("a running card session");
        assert_eq!(session.program, Program::Agy);
        assert_eq!(session.state, Some(LiveStatus::Waiting));
        assert_eq!(
            built.waiting.first().map(|item| item.program),
            Some(Program::Agy)
        );
    }
}
