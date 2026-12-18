//! Single-open confined file reads: resolves symlinks against a project root, opens once
//! without following links on the resolved path, checks the open descriptor is a regular file,
//! and reads bounded bytes so there is no metadata-to-read TOCTOU.

use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};

/// A regular Markdown file verified to live inside its project root and already opened for
/// reading.
pub(super) struct ConfinedFile {
    file: File,
    path: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum ConfineError {
    #[error("Couldn't read {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{} leads out of {}.", named.display(), root.display())]
    Escapes { named: PathBuf, root: PathBuf },
    #[error("Only Markdown (.md / .markdown) files can be opened here.")]
    NotMarkdown,
    #[error("{} is not a regular file.", .0.display())]
    NotRegularFile(PathBuf),
    #[error("{} is larger than {} KiB.", path.display(), limit_kib)]
    TooLarge { path: PathBuf, limit_kib: u64 },
    #[error("Couldn't read {}: {source}", path.display())]
    NotUtf8 {
        path: PathBuf,
        #[source]
        source: std::string::FromUtf8Error,
    },
}

impl ConfinedFile {
    /// Opens `path` (relative to `root` or absolute) as a regular Markdown file strictly inside
    /// `root`, resolving links against `root` and opening the resolved path once with no links.
    pub(super) fn open_markdown(root: &Path, path: &Path) -> Result<Self, ConfineError> {
        let named = if path.is_absolute() {
            path.to_path_buf()
        } else {
            root.join(path)
        };
        let io_named = |source| ConfineError::Io {
            path: named.clone(),
            source,
        };
        let canon_root = std::fs::canonicalize(root).map_err(io_named)?;
        let full = std::fs::canonicalize(&named).map_err(io_named)?;
        let Ok(relative) = full.strip_prefix(&canon_root) else {
            // The root as it was given: Windows writes a canonical path as `\\?\C:\…`, which
            // reads as a different place beside the path named.
            return Err(ConfineError::Escapes {
                named,
                root: root.to_path_buf(),
            });
        };
        let is_md = full
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
            });
        if !is_md {
            return Err(ConfineError::NotMarkdown);
        }
        let file =
            open_beneath(&canon_root, relative, &full).map_err(|source| ConfineError::Io {
                path: full.clone(),
                source,
            })?;
        let meta = file.metadata().map_err(|source| ConfineError::Io {
            path: full.clone(),
            source,
        })?;
        if !meta.is_file() {
            return Err(ConfineError::NotRegularFile(full));
        }
        Ok(Self { file, path: full })
    }

    /// Reads the already-opened file as UTF-8, refusing anything larger than `max_bytes`.
    pub(super) fn read_utf8(self, max_bytes: u64) -> Result<String, ConfineError> {
        let Self { file, path } = self;
        let mut bytes = Vec::new();
        file.take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|source| ConfineError::Io {
                path: path.clone(),
                source,
            })?;
        if bytes.len() as u64 > max_bytes {
            return Err(ConfineError::TooLarge {
                path,
                limit_kib: max_bytes / 1024,
            });
        }
        String::from_utf8(bytes).map_err(|source| ConfineError::NotUtf8 { path, source })
    }
}

/// Opens `relative` inside `canon_root` without following links on any component, using Linux
/// `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)` when the kernel supports it.
#[cfg(target_os = "linux")]
fn open_beneath(canon_root: &Path, relative: &Path, full: &Path) -> std::io::Result<File> {
    use rustix::fs::{Mode, OFlags, ResolveFlags};

    let dir_flags = OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::RDONLY;
    let root_fd = rustix::fs::open(canon_root, dir_flags, Mode::empty())?;
    // NONBLOCK: a FIFO opens at once instead of waiting for a writer, and is then refused as not
    // a regular file. A regular file's reads don't heed it.
    let file_flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS;
    match rustix::fs::openat2(&root_fd, relative, file_flags, Mode::empty(), resolve) {
        Ok(fd) => Ok(File::from(fd)),
        Err(rustix::io::Errno::NOSYS) => open_nofollow(full),
        Err(error) => Err(std::io::Error::from(error)),
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn open_beneath(_canon_root: &Path, _relative: &Path, full: &Path) -> std::io::Result<File> {
    open_nofollow(full)
}

#[cfg(unix)]
fn open_nofollow(full: &Path) -> std::io::Result<File> {
    use rustix::fs::{Mode, OFlags};

    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let fd = rustix::fs::open(full, flags, Mode::empty())?;
    Ok(File::from(fd))
}

#[cfg(windows)]
fn open_beneath(_canon_root: &Path, _relative: &Path, full: &Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt as _;

    // `FILE_FLAG_OPEN_REPARSE_POINT`: open a link itself rather than its target, then refuse it.
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(full)?;
    if file.metadata()?.is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "refusing symlink",
        ));
    }
    Ok(file)
}
