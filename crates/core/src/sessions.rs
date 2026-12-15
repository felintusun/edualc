//! The sessions on disk: Claude Code's in its folder, agy's in its brain folder, and what the
//! lists show of them.

mod agy;
mod claude;
mod names;
mod titles;

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use web_time::SystemTime;

pub use agy::{backend_of, is_agy_brain_session};
pub use claude::{
    ClaudeHome, GLOBAL_CONFIG_BYTES, Saved, find_transcript, find_transcript_reached, parse_lines,
    saved, transcript_of, transcript_path, written_transcript,
};
#[cfg(not(target_arch = "wasm32"))]
pub use claude::{list, live, one, projects, read_lines_from};
pub use names::{MessagingName, PetName};
pub use titles::{assistant_sentence, first_sentence, worktree_of};

use crate::external::wire;
use crate::ids::SessionId;

#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionInfo {
    pub backend: crate::provider::Backend,
    pub id: SessionId,
    pub title: String,
    /// When it last changed; `None` where the program doesn't say.
    #[cfg_attr(test, generator(crate::ipc::generate::optional_system_time()))]
    pub modified: Option<SystemTime>,
    /// The worktree it last worked in, if that still exists.
    pub worktree: Option<Worktree>,
    /// The first sentence of the last assistant reply, if one is in the tail.
    #[serde(default)]
    pub last_said: Option<String>,
}

/// A git worktree a session works in (`claude --worktree`, the EnterWorktree tool).
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Worktree {
    #[cfg_attr(test, generator(crate::ipc::generate::path()))]
    pub path: PathBuf,
    pub name: String,
    pub branch: String,
}

impl Worktree {
    fn existing(session: wire::WorktreeSession) -> Option<Self> {
        session.path.is_dir().then(|| Self {
            name: if session.name.is_empty() {
                folder_name(&session.path)
            } else {
                session.name
            },
            path: session.path,
            branch: session.branch,
        })
    }
}

/// Returns `path` as a worktree if it is a linked one, whose `.git` is a file naming the real
/// one.
pub fn linked_worktree(path: &Path) -> Option<Worktree> {
    let pointer = read_small(&path.join(".git"), GIT_POINTER_BYTES)?;
    let gitdir = PathBuf::from(pointer.strip_prefix("gitdir:")?.trim());
    let gitdir = if gitdir.is_absolute() {
        gitdir
    } else {
        path.join(gitdir)
    };
    let head = read_small(&gitdir.join("HEAD"), GIT_POINTER_BYTES).unwrap_or_default();
    let branch = head
        .trim()
        .strip_prefix("ref: refs/heads/")
        .unwrap_or("(detached)")
        .to_owned();
    Some(Worktree {
        path: path.to_owned(),
        name: folder_name(path),
        branch,
    })
}

/// Returns the last part of a path, for a title; the whole path for `/`.
pub fn folder_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectInfo {
    #[cfg_attr(test, generator(crate::ipc::generate::path()))]
    pub path: PathBuf,
    /// When a session in it last changed; `None` where no program says.
    #[cfg_attr(test, generator(crate::ipc::generate::optional_system_time()))]
    pub modified: Option<SystemTime>,
}

/// A session a Claude Code process runs now, in a terminal, an editor or the background, as
/// the process reports itself.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct LiveSession {
    pub pid: u32,
    /// When its process started, to tell it from a later one with the same pid.
    pub started: String,
    pub id: SessionId,
    #[cfg_attr(test, generator(crate::ipc::generate::path()))]
    pub cwd: PathBuf,
    /// The name other sessions message it by.
    pub name: String,
    /// The title its transcript gives, once it has one.
    pub title: Option<String>,
    pub kind: LiveKind,
    pub status: LiveStatus,
    pub worktree: Option<Worktree>,
    /// Its subagents running now, as their records beside its transcript tell.
    pub agents: usize,
    /// The program it runs, told by where its transcript is; Claude Code before it has one.
    pub backend: crate::provider::Backend,
}

#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveKind {
    Interactive,
    /// Started with `--bg`.
    Bg,
    #[default]
    #[serde(other)]
    Other,
}

#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStatus {
    Idle,
    Busy,
    /// Waiting for its user: a permission request or a question.
    Waiting,
    #[default]
    #[serde(other)]
    Other,
}

/// Returns whether `session_cwd` belongs to the project `project_cwd`: it is the project, one
/// of its `.claude/worktrees/`, or a linked git worktree whose gitdir is in its `.git` and
/// points back to `session_cwd`.
#[cfg(not(target_arch = "wasm32"))]
pub fn belongs_to_project(session_cwd: &Path, project_cwd: &Path) -> bool {
    if session_cwd == project_cwd
        || session_cwd.starts_with(project_cwd.join(".claude").join("worktrees"))
    {
        return true;
    }
    let Some(gitdir) = linked_gitdir(session_cwd) else {
        return false;
    };
    let Ok(project_git) = dunce::canonicalize(project_cwd.join(".git")) else {
        return false;
    };
    gitdir.starts_with(&project_git)
}

/// Returns whether `target` is inside `caller` or shares a git repository (such as a linked
/// worktree) with `caller`. Used to confine session spawning to the caller's own project. A path
/// that can't be resolved is in no repository.
#[cfg(not(target_arch = "wasm32"))]
pub fn same_repository(caller: &Path, target: &Path) -> bool {
    let (Ok(caller), Ok(target)) = (dunce::canonicalize(caller), dunce::canonicalize(target))
    else {
        return false;
    };
    if target == caller
        || target.starts_with(&caller)
        || belongs_to_project(&target, &caller)
        || belongs_to_project(&caller, &target)
    {
        return true;
    }
    match (git_common_dir(&caller), git_common_dir(&target)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

/// Returns the canonical gitdir of a linked worktree at `worktree` when its `.git` file points
/// to a gitdir whose own `gitdir` file points back to `worktree/.git`. A forged one-way `.git`
/// pointer in an unrelated folder returns `None`.
#[cfg(not(target_arch = "wasm32"))]
fn linked_gitdir(worktree: &Path) -> Option<PathBuf> {
    let dot_git = worktree.join(".git");
    let pointer = read_small(&dot_git, GIT_POINTER_BYTES)?;
    let raw_gitdir = pointer.strip_prefix("gitdir:").map(str::trim)?;
    let gitdir = if Path::new(raw_gitdir).is_absolute() {
        PathBuf::from(raw_gitdir)
    } else {
        worktree.join(raw_gitdir)
    };
    let gitdir = dunce::canonicalize(&gitdir).ok()?;
    let back = read_small(&gitdir.join("gitdir"), GIT_POINTER_BYTES)?;
    let back_raw = back.trim();
    let back_path = if Path::new(back_raw).is_absolute() {
        PathBuf::from(back_raw)
    } else {
        gitdir.join(back_raw)
    };
    let expected = dunce::canonicalize(&dot_git).ok()?;
    let resolved_back = dunce::canonicalize(&back_path).ok()?;
    (resolved_back == expected).then_some(gitdir)
}

/// Returns the canonical common `.git` directory containing `path`, following a linked
/// worktree's bidirectional `gitdir:` file and `commondir` pointer.
#[cfg(not(target_arch = "wasm32"))]
fn git_common_dir(path: &Path) -> Option<PathBuf> {
    for ancestor in path.ancestors() {
        let dot_git = ancestor.join(".git");
        let Ok(metadata) = std::fs::metadata(&dot_git) else {
            continue;
        };
        if metadata.is_dir() {
            return dunce::canonicalize(&dot_git).ok();
        }
        if !metadata.is_file() {
            continue;
        }
        let gitdir = linked_gitdir(ancestor)?;
        if let Some(common) = read_small(&gitdir.join("commondir"), GIT_POINTER_BYTES) {
            let trimmed = common.trim();
            let resolved = if Path::new(trimmed).is_absolute() {
                PathBuf::from(trimmed)
            } else {
                gitdir.join(trimmed)
            };
            return dunce::canonicalize(&resolved).ok();
        }
        return Some(gitdir);
    }
    None
}

/// A `.git` file or a `HEAD` names a path or a branch.
const GIT_POINTER_BYTES: u64 = 4096;

/// Whether opening a file follows a link that is the last part of its path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LastLink {
    Followed,
    Refused,
}

/// Opens `path` to read without waiting on what it is.
///
/// A FIFO opened to read waits for a writer; this opens one at once, so check that what opened
/// is a regular file before reading it.
#[cfg(unix)]
fn open_to_read(path: &Path, last_link: LastLink) -> std::io::Result<File> {
    use rustix::fs::{Mode, OFlags};

    // A regular file's reads don't heed NONBLOCK.
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let flags = match last_link {
        LastLink::Followed => flags,
        LastLink::Refused => flags | OFlags::NOFOLLOW,
    };
    Ok(File::from(rustix::fs::open(path, flags, Mode::empty())?))
}

#[cfg(windows)]
fn open_to_read(path: &Path, last_link: LastLink) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt as _;

    // `FILE_FLAG_OPEN_REPARSE_POINT`: open a link itself rather than its target, then refuse it.
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    if last_link == LastLink::Followed {
        return File::open(path);
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)?;
    if file.metadata()?.is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "a link, not a file",
        ));
    }
    Ok(file)
}

#[cfg(not(any(unix, windows)))]
fn open_to_read(path: &Path, _last_link: LastLink) -> std::io::Result<File> {
    File::open(path)
}
/// Reads a small regular file's text. A FIFO would block, and a device or a huge file could be
/// put where a record or `.git` is expected by anything running as you.
fn read_small(path: &Path, limit: u64) -> Option<String> {
    let file = open_to_read(path, LastLink::Followed).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > limit {
        return None;
    }
    let mut text = String::new();
    file.take(limit).read_to_string(&mut text).ok()?;
    Some(text)
}

/// Says how long ago, briefly: "now", "5m", "3h", "2d", "6w"; nothing for no time.
pub fn age(modified: Option<SystemTime>) -> String {
    let Some(modified) = modified else {
        return String::new();
    };
    let seconds = SystemTime::now()
        .duration_since(modified)
        .map_or(0, |elapsed| elapsed.as_secs());
    match seconds {
        0..60 => "now".into(),
        60..3600 => format!("{}m", seconds / 60),
        3600..86400 => format!("{}h", seconds / 3600),
        86400..604_800 => format!("{}d", seconds / 86400),
        _ => format!("{}w", seconds / 604_800),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_linked_worktree_names_its_branch() {
        let dir = std::env::temp_dir().join(format!("edualc-worktree-{}", std::process::id()));
        let gitdir = dir.join("repo-git-worktrees-w");
        let worktree = dir.join("w");
        std::fs::create_dir_all(&gitdir).expect("a scratch git dir");
        std::fs::create_dir_all(&worktree).expect("a scratch worktree");
        std::fs::write(gitdir.join("HEAD"), "ref: refs/heads/feature\n").expect("a HEAD");
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", gitdir.display()),
        )
        .expect("a .git file");
        let found = linked_worktree(&worktree).expect("a linked worktree");
        assert_eq!(
            (found.name.as_str(), found.branch.as_str()),
            ("w", "feature")
        );
        assert_eq!(linked_worktree(&dir), None);
        assert!(same_repository(&worktree, &worktree));
        let other = std::env::temp_dir().join(format!("edualc-other-{}", std::process::id()));
        std::fs::create_dir_all(&other).expect("an unrelated folder");
        assert!(!same_repository(&worktree, &other));
        std::fs::remove_dir_all(&other).expect("the unrelated folder goes");
        std::fs::remove_dir_all(&dir).expect("the scratch directory goes");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_fifo_where_a_file_belongs_is_passed_over_without_waiting_for_a_writer() {
        use rustix::fs::{CWD, FileType, Mode, mknodat};

        let dir = std::env::temp_dir().join(format!("edualc-fifo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        let fifo = dir.join(".git");
        mknodat(CWD, &fifo, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0).expect("a fifo");

        assert_eq!(read_small(&fifo, GIT_POINTER_BYTES), None);
        assert!(!belongs_to_project(&dir, Path::new("/elsewhere")));
        assert!(claude::read_lines_from(&fifo, 0).is_err());

        std::fs::remove_dir_all(&dir).expect("the scratch directory goes");
    }

    #[test]
    fn forged_one_way_git_pointer_does_not_pass_same_repository_or_belongs_to_project() {
        let dir = std::env::temp_dir().join(format!("edualc-git-forge-{}", std::process::id()));
        if dir.exists() {
            std::fs::remove_dir_all(&dir).expect("old scratch removed");
        }
        let repo = dir.join("repo");
        let worktree_meta = repo.join(".git").join("worktrees").join("real-wt");
        let real_wt = dir.join("real-wt");
        let forged = dir.join("forged");
        std::fs::create_dir_all(&worktree_meta).expect("worktree meta");
        std::fs::create_dir_all(&real_wt).expect("real worktree");
        std::fs::create_dir_all(&forged).expect("forged dir");
        std::fs::write(worktree_meta.join("commondir"), "../..\n").expect("commondir");
        std::fs::write(
            real_wt.join(".git"),
            format!("gitdir: {}\n", worktree_meta.display()),
        )
        .expect("real .git");
        std::fs::write(
            worktree_meta.join("gitdir"),
            format!("{}\n", real_wt.join(".git").display()),
        )
        .expect("reciprocal gitdir");
        // An unrelated directory points its .git into repo/.git, with no reciprocal link.
        std::fs::write(
            forged.join(".git"),
            format!("gitdir: {}\n", worktree_meta.display()),
        )
        .expect("forged .git");

        assert!(belongs_to_project(&real_wt, &repo));
        assert!(same_repository(&repo, &real_wt));
        assert!(same_repository(&real_wt, &repo));
        assert!(!belongs_to_project(&forged, &repo));
        assert!(!same_repository(&repo, &forged));
        assert!(!same_repository(&real_wt, &forged));

        std::fs::remove_dir_all(&dir).expect("cleaned");
    }

    #[test]
    fn external_ids_map_deterministically_and_agys_records_tell_its_sessions() {
        let uuid = "e4cd185b-4679-4fa9-8245-69f15bdbbbe1";
        assert_eq!(
            SessionId::for_external(crate::provider::Backend::Agy, uuid).as_str(),
            uuid
        );
        let ses_a = SessionId::for_external(crate::provider::Backend::Opencode, "ses_abc123");
        let ses_b = SessionId::for_external(crate::provider::Backend::Opencode, "ses_abc123");
        let ses_c = SessionId::for_external(crate::provider::Backend::Opencode, "ses_xyz789");
        assert_eq!(ses_a, ses_b);
        assert_ne!(ses_a, ses_c);
        // The UUIDv5 of "opencode:ses_abc123" in edualc's namespace, as Python's uuid5 makes it:
        // a session's id must not change between releases, or its Changes snapshots are lost.
        assert_eq!(ses_a.as_str(), "5752e0e1-4cd0-5d87-930c-4104ab8263aa");
        if let Some(brain) = crate::external::agy::brain() {
            assert_eq!(
                backend_of(
                    &brain
                        .join(uuid)
                        .join(".system_generated/logs/transcript.jsonl")
                ),
                crate::provider::Backend::Agy
            );
        }
    }
}
