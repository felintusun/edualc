//! macOS-specific Unix socket details: `$TMPDIR` fallback, path addressing, `FD_CLOEXEC`,
//! `getpeereid`, and `LOCAL_PEERPID`.

#![expect(
    unsafe_code,
    reason = "getpeereid and LOCAL_PEERPID are macOS C socket APIs"
)]

use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};

use rustix::net::{AddressFamily, SocketAddrUnix, SocketType};

use super::super::Error;

/// Returns `$XDG_RUNTIME_DIR`, or `$TMPDIR` (the user's private temporary folder on macOS).
pub(super) fn runtime_dir() -> Option<PathBuf> {
    dirs::runtime_dir().or_else(|| {
        let temp = std::env::temp_dir();
        temp.is_dir().then_some(temp)
    })
}

/// Opens a Unix stream socket and sets `FD_CLOEXEC` (macOS has no `SOCK_CLOEXEC`).
pub(super) fn stream_socket() -> Result<OwnedFd, Error> {
    let fd = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None)
        .map_err(Error::Socket)?;
    rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC).map_err(Error::Socket)?;
    Ok(fd)
}

/// Returns a socket address by path (macOS has no `/proc/self/fd` path resolution).
pub(super) fn address(
    _dir_fd: &OwnedFd,
    dir_path: &Path,
    name: &str,
) -> Result<SocketAddrUnix, Error> {
    SocketAddrUnix::new(dir_path.join(name)).map_err(Error::Socket)
}

/// Returns `(uid, pid)` of the peer connected to `fd` via `getpeereid` and `LOCAL_PEERPID`.
pub(super) fn peer(fd: impl AsFd) -> Result<(u32, i32), Error> {
    let raw = fd.as_fd().as_raw_fd();
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    // SAFETY: `raw` is a valid open socket fd; `uid` and `gid` are writable out-params.
    let rc = unsafe { libc::getpeereid(raw, &raw mut uid, &raw mut gid) };
    if rc != 0 {
        return Err(Error::Socket(rustix::io::Errno::from_raw_os_error(
            std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO),
        )));
    }
    let mut pid: libc::pid_t = 0;
    let mut len = u32::try_from(size_of::<libc::pid_t>()).unwrap_or(4);
    // SAFETY: `raw` is an open Unix socket fd; `pid` and `len` match `LOCAL_PEERPID`.
    let rc = unsafe {
        libc::getsockopt(
            raw,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&raw mut pid).cast(),
            &raw mut len,
        )
    };
    if rc != 0 {
        return Err(Error::Socket(rustix::io::Errno::from_raw_os_error(
            std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO),
        )));
    }
    Ok((uid, pid))
}

/// Returns `(theirs, ours)` executable paths for peer verification.
pub(super) fn peer_and_own_exe(pid: i32) -> Option<(PathBuf, PathBuf)> {
    let pid = u32::try_from(pid).ok()?;
    let theirs = crate::process::program(pid)?;
    let ours = std::env::current_exe().ok()?;
    Some((theirs, ours))
}
