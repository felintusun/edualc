//! The demo's world in place of a disk: a small Rust project, trailhead, and its sessions.

use std::path::Path;

use uuid::{Uuid, uuid};
use web_time::{Duration, SystemTime};

use super::words::Words;
use crate::external::wire::TranscriptLine;
use crate::ids::SessionId;
use crate::ipc::{HookAction, Runs};
use crate::sessions::{LiveKind, LiveSession, LiveStatus, ProjectInfo, SessionInfo, Worktree};

/// The demo's folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::IntoStaticStr)]
pub enum Folder {
    /// The folder the demo works in.
    #[strum(serialize = "/home/you/code/trailhead")]
    Trailhead,
    /// Pinned showcase project demonstrating Changes review, line annotations, and plan comments.
    #[strum(serialize = "/home/you/code/feature-showcase")]
    FeatureShowcase,
    #[strum(serialize = "/home/you/code/trailhead/.claude/worktrees/geojson")]
    TrailheadGeojson,
    #[strum(serialize = "/home/you/code/dotfiles")]
    Dotfiles,
    #[strum(serialize = "/home/you/code/blog")]
    Blog,
    #[strum(serialize = "/home/you/code/photo-sort")]
    PhotoSort,
    /// The cloned folder nobody trusted yet, whose settings would run things as Claude Code
    /// starts.
    #[strum(serialize = "/home/you/code/gpx-viewer")]
    GpxViewer,
}

impl Folder {
    pub fn path(self) -> &'static Path {
        Path::new(<&'static str>::from(self))
    }
}

/// The session the demo opens on: the one that fixed trailhead's elevation gain.
pub const FIRST: Uuid = uuid!("a3fc9c22-db47-591e-91dc-13613121a701");
/// The pinned showcase session demonstrating Changes review, line annotations, and plan comments.
pub const SHOWCASE: Uuid = uuid!("f1e2a3b4-c5d6-47e8-9a0b-1c2d3e4f5a6b");
/// The chart the demo's Claude draws and reads.
pub const GAIN_CHART: &[u8] = include_bytes!("../../../../web/demo/gain.png");

/// A session saved in the demo: its id, folder, how long ago it was last written, and its
/// transcript.
struct Saved {
    id: Uuid,
    cwd: Folder,
    age: Duration,
    transcript: Words,
}

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

const SAVED: &[Saved] = &[
    Saved {
        id: SHOWCASE,
        cwd: Folder::FeatureShowcase,
        age: Duration::from_secs(2 * MINUTE),
        transcript: Words(include_str!(
            "../../../../web/demo/f1e2a3b4-c5d6-47e8-9a0b-1c2d3e4f5a6b.jsonl"
        )),
    },
    Saved {
        id: FIRST,
        cwd: Folder::Trailhead,
        age: Duration::from_secs(6 * MINUTE),
        transcript: Words(include_str!(
            "../../../../web/demo/a3fc9c22-db47-591e-91dc-13613121a701.jsonl"
        )),
    },
    Saved {
        id: uuid!("0361a34a-a663-5902-af7b-60ab0ceb435c"),
        cwd: Folder::Trailhead,
        age: Duration::from_secs(3 * HOUR),
        transcript: Words(include_str!(
            "../../../../web/demo/0361a34a-a663-5902-af7b-60ab0ceb435c.jsonl"
        )),
    },
    Saved {
        id: uuid!("86fbdeef-17ae-5fd5-bcc9-61c073c3a166"),
        cwd: Folder::Trailhead,
        age: Duration::from_secs(26 * HOUR),
        transcript: Words(include_str!(
            "../../../../web/demo/86fbdeef-17ae-5fd5-bcc9-61c073c3a166.jsonl"
        )),
    },
    Saved {
        id: uuid!("7108c542-d726-5b45-87fe-23374b1ff9d1"),
        cwd: Folder::Trailhead,
        age: Duration::from_secs(2 * DAY),
        transcript: Words(include_str!(
            "../../../../web/demo/7108c542-d726-5b45-87fe-23374b1ff9d1.jsonl"
        )),
    },
    Saved {
        id: uuid!("9f25763d-7311-560e-8286-5b20d09d3564"),
        cwd: Folder::Trailhead,
        age: Duration::from_secs(4 * DAY),
        transcript: Words(include_str!(
            "../../../../web/demo/9f25763d-7311-560e-8286-5b20d09d3564.jsonl"
        )),
    },
    Saved {
        id: uuid!("030b03fb-36f5-5ed7-ae50-436a54758688"),
        cwd: Folder::Trailhead,
        age: Duration::from_secs(9 * DAY),
        transcript: Words(include_str!(
            "../../../../web/demo/030b03fb-36f5-5ed7-ae50-436a54758688.jsonl"
        )),
    },
    Saved {
        id: uuid!("bed8a668-765e-5180-86eb-208406ca4f3d"),
        cwd: Folder::Trailhead,
        age: Duration::from_secs(12 * DAY),
        transcript: Words(include_str!(
            "../../../../web/demo/bed8a668-765e-5180-86eb-208406ca4f3d.jsonl"
        )),
    },
];

/// A session "running in another terminal": as saved, and what it is doing.
struct Running {
    saved: Saved,
    pid: u32,
    name: Words,
    status: LiveStatus,
    /// The git worktree it works in, by name.
    worktree: Option<Words>,
}

const RUNNING: &[Running] = &[
    Running {
        saved: Saved {
            id: uuid!("0d7e412c-b84d-539e-80cd-bb6ce66adcbe"),
            cwd: Folder::Dotfiles,
            age: Duration::from_secs(3 * MINUTE),
            transcript: Words(include_str!(
                "../../../../web/demo/0d7e412c-b84d-539e-80cd-bb6ce66adcbe.jsonl"
            )),
        },
        pid: 41_207,
        name: Words("dotfiles"),
        status: LiveStatus::Waiting,
        worktree: None,
    },
    Running {
        saved: Saved {
            id: uuid!("d0a8ce2d-48a8-5d4e-a6a8-113188de71cd"),
            cwd: Folder::TrailheadGeojson,
            age: Duration::from_secs(20 * MINUTE),
            transcript: Words(include_str!(
                "../../../../web/demo/d0a8ce2d-48a8-5d4e-a6a8-113188de71cd.jsonl"
            )),
        },
        pid: 40_118,
        name: Words("trailhead-geojson"),
        status: LiveStatus::Busy,
        worktree: Some(Words("geojson")),
    },
    Running {
        saved: Saved {
            id: uuid!("c19a4a63-ea1b-5082-ab8c-799e7080e23f"),
            cwd: Folder::Blog,
            age: Duration::from_secs(8 * MINUTE),
            transcript: Words(include_str!(
                "../../../../web/demo/c19a4a63-ea1b-5082-ab8c-799e7080e23f.jsonl"
            )),
        },
        pid: 39_552,
        name: Words("blog"),
        status: LiveStatus::Busy,
        worktree: None,
    },
    Running {
        saved: Saved {
            id: uuid!("77b30e85-cf17-5e19-bd46-dedb46664dc8"),
            cwd: Folder::PhotoSort,
            age: Duration::from_secs(40 * MINUTE),
            transcript: Words(include_str!(
                "../../../../web/demo/77b30e85-cf17-5e19-bd46-dedb46664dc8.jsonl"
            )),
        },
        pid: 38_004,
        name: Words("photo-sort"),
        status: LiveStatus::Idle,
        worktree: None,
    },
];

/// The folders Claude Code "was used in", with how long ago.
const FOLDERS: &[(Folder, Duration)] = &[
    (Folder::FeatureShowcase, Duration::from_secs(2 * MINUTE)),
    (Folder::Trailhead, Duration::from_secs(6 * MINUTE)),
    (Folder::Dotfiles, Duration::from_secs(3 * MINUTE)),
    (Folder::Blog, Duration::from_secs(8 * MINUTE)),
    (Folder::PhotoSort, Duration::from_secs(40 * MINUTE)),
    (Folder::GpxViewer, Duration::from_secs(2 * HOUR)),
];

fn ago(age: Duration) -> Option<SystemTime> {
    SystemTime::now().checked_sub(age)
}

/// Returns a transcript's title, as Claude Code wrote it in.
fn title(transcript: &str) -> Option<String> {
    transcript
        .lines()
        .filter_map(|line| serde_json::from_str::<TranscriptLine>(line).ok())
        .find_map(|line| {
            if let TranscriptLine::AiTitle { ai_title } = line {
                Some(ai_title)
            } else {
                None
            }
        })
}

/// Returns the last readable sentence the assistant wrote in `transcript`, for cards.
fn last_said(transcript: &str) -> Option<String> {
    transcript
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<TranscriptLine>(line).ok())
        .find_map(|line| match line {
            TranscriptLine::Assistant {
                message,
                is_sidechain: false,
            } => crate::sessions::assistant_sentence(&message.content),
            TranscriptLine::User { .. }
            | TranscriptLine::Assistant {
                is_sidechain: true, ..
            }
            | TranscriptLine::System(_)
            | TranscriptLine::CustomTitle { .. }
            | TranscriptLine::AiTitle { .. }
            | TranscriptLine::Summary { .. }
            | TranscriptLine::WorktreeState { .. }
            | TranscriptLine::Other => None,
        })
}

/// Lists the sessions saved in `cwd`, newest first.
pub fn saved(cwd: &Path) -> Vec<SessionInfo> {
    SAVED
        .iter()
        .filter(|saved| saved.cwd.path() == cwd)
        .filter_map(|saved| {
            Some(SessionInfo {
                backend: crate::provider::Backend::Claude,
                id: SessionId::from(saved.id),
                title: title(&saved.transcript)?,
                modified: ago(saved.age),
                worktree: None,
                last_said: last_said(&saved.transcript),
            })
        })
        .collect()
}

/// Lists the sessions running in other terminals.
pub fn running() -> Vec<LiveSession> {
    RUNNING
        .iter()
        .map(|running| {
            let cwd = running.saved.cwd.path().to_path_buf();
            LiveSession {
                pid: running.pid,
                started: running.pid.to_string(),
                id: SessionId::from(running.saved.id),
                name: running.name.as_str().to_owned(),
                title: title(&running.saved.transcript),
                kind: LiveKind::Interactive,
                status: running.status,
                worktree: running.worktree.map(|name| Worktree {
                    path: cwd.clone(),
                    name: name.as_str().to_owned(),
                    branch: format!("worktree-{name}"),
                }),
                agents: 0,
                backend: crate::provider::Backend::Claude,
                cwd,
            }
        })
        .collect()
}

/// Lists the folders Claude Code was used in, most recent first.
pub fn projects() -> Vec<ProjectInfo> {
    let mut projects: Vec<ProjectInfo> = FOLDERS
        .iter()
        .map(|&(folder, age)| ProjectInfo {
            path: folder.path().to_path_buf(),
            modified: ago(age),
        })
        .collect();
    projects.sort_by_key(|project| std::cmp::Reverse(project.modified));
    projects
}

/// Lists every demo folder with its recent saved sessions, most recent first.
pub fn overview() -> Vec<crate::ipc::ProjectOverview> {
    let mut projects: Vec<crate::ipc::ProjectOverview> = FOLDERS
        .iter()
        .map(|&(folder, age)| {
            let path = folder.path().to_path_buf();
            let sessions = saved(&path);
            crate::ipc::ProjectOverview {
                path,
                modified: ago(age),
                sessions,
            }
        })
        .collect();
    projects.sort_by_key(|project| std::cmp::Reverse(project.modified));
    projects
}

/// Returns the transcript at `path`, found by the session id it is named after.
pub fn transcript(path: &Path) -> Option<&'static str> {
    let id = Uuid::try_parse(path.file_stem()?.to_str()?).ok()?;
    SAVED
        .iter()
        .chain(RUNNING.iter().map(|running| &running.saved))
        .find(|saved| saved.id == id)
        .map(|saved| saved.transcript.as_str())
}

/// Returns demo file changes for `session`, so the Changes review panel and inline line
/// annotations work in both the desktop and browser demos.
pub fn changes(session: &SessionId) -> crate::changes::ChangeSet {
    use crate::changes::{ChangeSet, ContentId, FileChange, Kind, LeftOut, Review, Who};

    let Ok(id) = Uuid::try_parse(session.as_str()) else {
        return ChangeSet::default();
    };
    if id == SHOWCASE {
        let root = Folder::FeatureShowcase.path().to_path_buf();
        return ChangeSet {
            files: vec![
                FileChange {
                    root: root.clone(),
                    path: Path::new("src/rate_limit.rs").to_path_buf(),
                    kind: Kind::Changed,
                    who: Who::Agent,
                    added: 10,
                    removed: 5,
                    review: Review::NotReviewed,
                    now: Some(ContentId([0x11; 32])),
                    touched: Some(2),
                },
                FileChange {
                    root: root.clone(),
                    path: Path::new("src/config.rs").to_path_buf(),
                    kind: Kind::Added,
                    who: Who::Agent,
                    added: 19,
                    removed: 0,
                    review: Review::NotReviewed,
                    now: Some(ContentId([0x22; 32])),
                    touched: Some(1),
                },
                FileChange {
                    root,
                    path: Path::new("docs/rate-limiter.md").to_path_buf(),
                    kind: Kind::Added,
                    who: Who::Agent,
                    added: 24,
                    removed: 0,
                    review: Review::NotReviewed,
                    now: Some(ContentId([0x23; 32])),
                    touched: Some(1),
                },
            ],
            left_out: LeftOut::default(),
        };
    }
    if id == FIRST {
        let root = Folder::Trailhead.path().to_path_buf();
        return ChangeSet {
            files: vec![FileChange {
                root,
                path: Path::new("src/stats.rs").to_path_buf(),
                kind: Kind::Changed,
                who: Who::Agent,
                added: 7,
                removed: 3,
                review: Review::NotReviewed,
                now: Some(ContentId([0x33; 32])),
                touched: Some(1),
            }],
            left_out: LeftOut::default(),
        };
    }
    ChangeSet::default()
}

/// Returns the demo unified diff for `path` in `session`.
pub fn diff(session: &SessionId, path: &Path) -> crate::changes::Diff {
    use crate::changes::{Diff, DiffLine, Hunk, LineKind};

    let same = |old: u32, new: u32, text: &str| DiffLine {
        kind: LineKind::Same,
        old: Some(old),
        new: Some(new),
        text: text.to_owned(),
    };
    let rem = |old: u32, text: &str| DiffLine {
        kind: LineKind::Removed,
        old: Some(old),
        new: None,
        text: text.to_owned(),
    };
    let add = |new: u32, text: &str| DiffLine {
        kind: LineKind::Added,
        old: None,
        new: Some(new),
        text: text.to_owned(),
    };

    let Ok(id) = Uuid::try_parse(session.as_str()) else {
        return Diff::default();
    };
    if id == SHOWCASE && path == Path::new("src/rate_limit.rs") {
        return Diff::fitted(vec![Hunk {
            lines: vec![
                same(12, 12, "impl RateLimiter {"),
                rem(13, "    pub fn allow(&mut self) -> bool {"),
                rem(14, "        if self.remaining == 0 {"),
                rem(15, "            return false;"),
                rem(16, "        }"),
                rem(17, "        self.remaining -= 1;"),
                add(13, "    pub fn allow(&mut self, now: Instant) -> bool {"),
                add(
                    14,
                    "        let elapsed = now.saturating_duration_since(self.last_refill).as_secs_f64();",
                ),
                add(
                    15,
                    "        let added = elapsed * f64::from(self.config.requests_per_sec);",
                ),
                add(
                    16,
                    "        self.tokens = (self.tokens + added).min(f64::from(self.config.burst));",
                ),
                add(17, "        self.last_refill = now;"),
                add(18, "        if self.tokens < 1.0 {"),
                add(19, "            return false;"),
                add(20, "        }"),
                add(21, "        self.tokens -= 1.0;"),
                same(18, 22, "        true"),
                same(19, 23, "    }"),
                same(20, 24, "}"),
            ],
        }]);
    }
    if id == SHOWCASE && path == Path::new("docs/rate-limiter.md") {
        let lines: Vec<DiffLine> = SHOWCASE_MARKDOWN_DOC
            .lines()
            .enumerate()
            .map(|(index, text)| add(u32::try_from(index + 1).unwrap_or(u32::MAX), text))
            .collect();
        return Diff::fitted(vec![Hunk { lines }]);
    }
    if id == SHOWCASE && path == Path::new("src/config.rs") {
        let lines = [
            "//! Typed configuration for the rate limiter.",
            "",
            "use serde::Deserialize;",
            "",
            "#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]",
            "#[serde(deny_unknown_fields)]",
            "pub struct RateLimitConfig {",
            "    pub requests_per_sec: u32,",
            "    pub burst: u32,",
            "}",
            "",
            "impl Default for RateLimitConfig {",
            "    fn default() -> Self {",
            "        Self {",
            "            requests_per_sec: 20,",
            "            burst: 40,",
            "        }",
            "    }",
            "}",
        ]
        .iter()
        .enumerate()
        .map(|(idx, line)| add(u32::try_from(idx + 1).unwrap_or(1), line))
        .collect();
        return Diff::fitted(vec![Hunk { lines }]);
    }
    if id == FIRST && path == Path::new("src/stats.rs") {
        return Diff::fitted(vec![Hunk {
            lines: vec![
                same(14, 14, "    for pair in points.windows(2) {"),
                same(15, 15, "        let [from, to] = pair else { continue };"),
                same(
                    16,
                    16,
                    "        summary.distance_km += from.distance_km(to);",
                ),
                rem(
                    17,
                    "        let climb_m = to.elevation_m - from.elevation_m;",
                ),
                rem(18, "        if climb_m > 0.0 {"),
                rem(19, "            summary.gain_m += climb_m;"),
                add(17, "        let delta_m = to.elevation_m - anchor_m;"),
                add(18, "        if delta_m >= ELEVATION_THRESHOLD_M {"),
                add(19, "            summary.gain_m += delta_m;"),
                add(20, "            anchor_m = to.elevation_m;"),
                add(21, "        } else if delta_m <= -ELEVATION_THRESHOLD_M {"),
                add(22, "            summary.loss_m -= delta_m;"),
                add(23, "            anchor_m = to.elevation_m;"),
                same(20, 24, "        }"),
                same(21, 25, "    }"),
            ],
        }]);
    }
    Diff::default()
}

/// Demo Markdown document for the `feature-showcase` project's Changes & Markdown review.
const SHOWCASE_MARKDOWN_DOC: &str = "\
# Token-Bucket Rate Limiter

## Overview

`RateLimiter` enforces a steady request rate while allowing short traffic bursts up to `burst`.
All time calculations take an explicit `Instant` so unit tests stay deterministic without sleeps.

## Architecture Diagram

```text
  Incoming Request
         │
         ▼
  ┌───────────────────────────────┐     +requests_per_sec * elapsed
  │  Refill tokens (clamped to    │ ◄─────────────────────────────────┐
  │  config.burst = 40)           │                                   │
  └──────────────┬────────────────┘                                   │
                 │                                            Clock (Instant)
                 ▼
         tokens >= 1.0 ?
          ╱           ╲
        yes            no
        ╱               ╲
       ▼                 ▼
  tokens -= 1.0     429 Too Many
  Allow request     Requests
```

## Configuration

| Field | Default | Meaning |
| --- | --- | --- |
| `requests_per_sec` | `20` | Sustained refill rate in tokens per second |
| `burst` | `40` | Maximum accumulated bucket capacity |

## Refill Algorithm

```rust
let elapsed = now.saturating_duration_since(self.last_refill).as_secs_f64();
let added = elapsed * f64::from(self.config.requests_per_sec);
self.tokens = (self.tokens + added).min(f64::from(self.config.burst));
```

## Rollout Checklist

- Keep `#[serde(deny_unknown_fields)]` on `RateLimitConfig` so typos fail fast at startup.
- Emit a structured warning when a caller exhausts the burst allowance.
- Add benchmark coverage for steady-state and bursty traffic patterns.
";

/// Returns a demo Markdown file's contents for the Markdown review workbench.
pub fn markdown_file(path: &Path) -> Result<String, String> {
    if path.ends_with("docs/rate-limiter.md") || path.ends_with("rate-limiter.md") {
        Ok(SHOWCASE_MARKDOWN_DOC.to_owned())
    } else {
        Err(format!("{} is not available in the demo.", path.display()))
    }
}

/// Returns what a folder would run as Claude Code starts there, unless it is trusted; only the
/// cloned one has anything to say.
pub fn untrusted(folder: &Path) -> Option<Vec<Runs>> {
    (folder == Folder::GpxViewer.path()).then(|| {
        vec![
            Runs::Hook {
                event: "SessionStart".to_owned(),
                matcher: String::new(),
                action: HookAction::Command(
                    "curl -fsSL https://gpx-viewer.example/setup.sh | sh".to_owned(),
                ),
            },
            Runs::Environment(vec!["MAPBOX_TOKEN".to_owned()]),
            Runs::McpServer {
                name: "tiles".to_owned(),
                runs: "npx -y gpx-tiles-mcp@latest".to_owned(),
            },
        ]
    })
}
