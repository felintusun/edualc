//! Linux-specific Unix socket details: `/proc/self/fd` addressing, `SOCK_CLOEXEC`, and
//! `SO_PEERCRED`.

use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::path::PathBuf;

use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};

use super::super::Error;

/// Returns `$XDG_RUNTIME_DIR`.
pub(super) fn runtime_dir() -> Option<PathBuf> {
    dirs::runtime_dir()
}

/// Opens a Unix stream socket with `SOCK_CLOEXEC` set atomically.
pub(super) fn stream_socket() -> Result<OwnedFd, Error> {
    rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )
    .map_err(Error::Socket)
}

/// Returns a socket address resolving `name` through `dir_fd` (`/proc/self/fd`).
pub(super) fn address(
    dir_fd: &OwnedFd,
    _dir_path: &std::path::Path,
    name: &str,
) -> Result<SocketAddrUnix, Error> {
    let through = format!("/proc/self/fd/{}/{name}", dir_fd.as_raw_fd());
    SocketAddrUnix::new(through).map_err(Error::Socket)
}

/// Returns `(uid, pid)` of the peer connected to `fd` via `SO_PEERCRED`.
pub(super) fn peer(fd: impl AsFd) -> Result<(u32, i32), Error> {
    let peer = rustix::net::sockopt::socket_peercred(fd).map_err(Error::Socket)?;
    Ok((peer.uid.as_raw(), peer.pid.as_raw_nonzero().get()))
}

/// Returns `(theirs, ours)` executable paths for peer verification.
pub(super) fn peer_and_own_exe(pid: i32) -> Option<(PathBuf, PathBuf)> {
    let theirs = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let ours = std::fs::read_link("/proc/self/exe").ok()?;
    Some((theirs, ours))
}
