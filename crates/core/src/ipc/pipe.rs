//! The line between the windows and the daemon on Windows: a named pipe that only this user may
//! open, each peer checked as it connects, as the Unix socket's are.

#![expect(
    unsafe_code,
    reason = "a pipe's security descriptor, and which process is at its other end, are Windows' \
              API alone"
)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::SyncSender;
use std::time::Duration;

use serde::{Serialize, de::DeserializeOwned};
use sysinfo::Uid;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, ReadHalf, WriteHalf};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::SECURITY_ANONYMOUS;
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};

use super::{Deframer, Error, PROTOCOL, frame};
use crate::process::owner;

const FOLDER: &str = "edualc";
const LOCK: &str = "edualcd.lock";

/// What is read from a connection at once.
const READ: usize = 16 * 1024;
/// Frames a window's line hasn't written yet, and reads it hasn't handed on.
const QUEUE: usize = 64;
/// Windows the daemon's pipe took and the daemon hasn't accepted yet.
const ACCEPTED: usize = 8;
/// How long a window waits for the pipe while each of its instances is taken. That lasts only
/// from a window's connecting until the daemon has made the next instance.
const BUSY: Duration = Duration::from_secs(2);
/// How long a window waits before it tries a busy pipe again.
const BUSY_POLL: Duration = Duration::from_millis(5);
/// How long the daemon waits before it tries again to make an instance of its pipe.
const AGAIN: Duration = Duration::from_secs(1);
/// The programs that are windows, by their names, beside the daemon they talk to.
const WINDOWS: &[&str] = &["edualc"];
/// The daemon program, by its name, beside a window that talks to it.
const DAEMONS: &[&str] = &["edualcd"];

/// The private folder, `%LOCALAPPDATA%\edualc\protocol-<PROTOCOL>`, which Windows closes to
/// other users as it does all of `%LOCALAPPDATA%`, and the pipe's name.
#[derive(Debug)]
pub struct Folder {
    path: PathBuf,
    /// `\\.\pipe\edualc-<the user's SID>-protocol-<PROTOCOL>`.
    pipe: String,
    /// The user this process runs as, whom alone the pipe lets in.
    user: Uid,
}

impl Folder {
    /// Opens the folder, made if it isn't there. Each protocol has a folder and a pipe of its
    /// own, so a daemon of an earlier build runs on beside this build's until its sessions end.
    pub fn open() -> Result<Self, Error> {
        let local = dirs::data_local_dir().ok_or(Error::NoRuntimeDir)?;
        let path = local.join(FOLDER).join(format!("protocol-{PROTOCOL}"));
        std::fs::create_dir_all(&path).map_err(|source| Error::Open {
            path: path.clone(),
            source,
        })?;
        let user = owner(std::process::id()).ok_or(Error::NoUser)?.user;
        let pipe = format!(r"\\.\pipe\{FOLDER}-{}-protocol-{PROTOCOL}", *user);
        Ok(Self { path, pipe, user })
    }

    /// Opens the daemon's log anew.
    pub fn log_file(&self) -> Result<std::fs::File, Error> {
        let path = self.path.join("edualcd.log");
        std::fs::File::create(&path).map_err(|source| Error::Open { path, source })
    }
}

/// The daemon's end: the lock it holds, and the pipe it will make.
#[derive(Debug)]
pub struct Listener {
    pipe: String,
    user: Uid,
    /// Held as long as the daemon runs; Windows lets go of it when the process ends.
    lock: std::fs::File,
}

/// The windows the daemon's pipe takes, to be checked as they are accepted.
#[derive(Debug)]
pub struct Listening {
    taken: async_channel::Receiver<std::io::Result<NamedPipeServer>>,
    /// Dropped with `Listening` to stop the background `take` task.
    _stop: tokio::sync::oneshot::Sender<()>,
    user: Uid,
}

impl Listener {
    /// Makes this process the daemon; `None` if another one is.
    pub fn bind(folder: &Folder) -> Result<Option<Self>, Error> {
        let lock_path = folder.path.join(LOCK);
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|source| Error::Open {
                path: lock_path.clone(),
                source,
            })?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
            Err(std::fs::TryLockError::Error(source)) => {
                return Err(Error::Open {
                    path: lock_path,
                    source,
                });
            }
        }
        Ok(Some(Self {
            pipe: folder.pipe.clone(),
            user: folder.user.clone(),
            lock,
        }))
    }

    /// Makes the pipe and starts taking windows on it, and returns them for tokio with the lock
    /// to hold as long as they are accepted.
    ///
    /// # Errors
    ///
    /// [`Error::PipeTaken`] where another process made the pipe first: with the lock held, it
    /// isn't a daemon of this user's.
    ///
    /// # Panics
    ///
    /// Outside a tokio runtime.
    pub fn into_tokio(self) -> Result<(Listening, std::fs::File), Error> {
        let first = instance(&self.pipe, &self.user, Instance::First).map_err(|error| {
            if is(&error, ERROR_ACCESS_DENIED) {
                Error::PipeTaken(error)
            } else {
                Error::Socket(error)
            }
        })?;
        let (taking, taken) = async_channel::bounded(ACCEPTED);
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let user = self.user.clone();
        tokio::spawn(take(self.pipe, self.user, first, taking, stopped));
        Ok((
            Listening {
                taken,
                _stop: stop,
                user,
            },
            self.lock,
        ))
    }
}

/// Whether an instance is the pipe's first, which only the pipe's maker may make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Instance {
    First,
    Next,
}

/// Makes an instance of a pipe named `pipe` (`\\.\pipe\…`) that only this user may open, and
/// that refuses other machines.
///
/// # Errors
///
/// [`Error::Socket`] where another process made the pipe's first instance already.
pub fn private_pipe(pipe: &str, which: Instance) -> Result<NamedPipeServer, Error> {
    let user = owner(std::process::id()).ok_or(Error::NoUser)?.user;
    instance(pipe, &user, which).map_err(Error::Socket)
}

/// Returns the process that connected to `server`, if it runs as this user.
///
/// # Errors
///
/// [`Error::Stranger`] for another user's process, or one Windows doesn't say the user of.
pub fn users_client(server: &NamedPipeServer) -> Result<u32, Error> {
    let pid = peer(server.as_raw_handle(), GetNamedPipeClientProcessId)?;
    let ours = owner(std::process::id()).ok_or(Error::NoUser)?.user;
    if owner(pid).is_some_and(|theirs| theirs.user == ours) {
        Ok(pid)
    } else {
        Err(Error::Stranger { pid })
    }
}

/// Returns the process that made the pipe `client` is connected to.
pub fn server_of(client: &impl std::os::windows::io::AsRawHandle) -> Result<u32, Error> {
    peer(client.as_raw_handle(), GetNamedPipeServerProcessId)
}

/// Makes an instance of the pipe that only `user` may open, and that refuses other machines.
fn instance(pipe: &str, user: &Uid, which: Instance) -> std::io::Result<NamedPipeServer> {
    // Protected (`P`), so that nothing is inherited: the user alone, with all access.
    let descriptor = Descriptor::from_sddl(&format!("D:P(A;;GA;;;{})", **user))?;
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).map_err(std::io::Error::other)?,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    let mut options = ServerOptions::new();
    options
        .first_pipe_instance(which == Instance::First)
        .reject_remote_clients(true);
    // SAFETY: `attributes` is a whole SECURITY_ATTRIBUTES, and the descriptor it points to is
    // `descriptor`'s, which lives past the call.
    unsafe { options.create_with_security_attributes_raw(pipe, (&raw mut attributes).cast()) }
}

/// Waits for a window on each instance in turn, and hands it on with the next instance made,
/// until nobody takes windows any more.
async fn take(
    pipe: String,
    user: Uid,
    mut waiting: NamedPipeServer,
    taking: async_channel::Sender<std::io::Result<NamedPipeServer>>,
    mut stopped: tokio::sync::oneshot::Receiver<()>,
) {
    loop {
        let connected = tokio::select! {
            _ = &mut stopped => return,
            connected = waiting.connect() => connected,
        };
        // The next instance comes before this one is handed on: a window that comes meanwhile
        // finds the pipe busy for a moment, never gone, and doesn't start a daemon of its own.
        let next = loop {
            if taking.is_closed() {
                return;
            }
            match instance(&pipe, &user, Instance::Next) {
                Ok(next) => break next,
                Err(error) => {
                    tracing::warn!(%error, "couldn't make another instance of the daemon's pipe");
                    tokio::select! {
                        _ = &mut stopped => return,
                        () = tokio::time::sleep(AGAIN) => {}
                    }
                }
            }
        };
        let window = std::mem::replace(&mut waiting, next);
        if taking.send(connected.map(|()| window)).await.is_err() {
            return;
        }
    }
}

/// A security descriptor Windows made from SDDL, freed as it goes.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn from_sddl(sddl: &str) -> std::io::Result<Self> {
        let wide: Vec<u16> = OsStr::new(sddl).encode_wide().chain([0]).collect();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated and outlives the call. Windows writes a descriptor of
        // its own allocation to `descriptor`, which `Drop` frees; no size is asked for.
        let made = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &raw mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if made == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(descriptor))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: the descriptor is LocalAlloc's, as ConvertStringSecurityDescriptorToSecurity-
        // DescriptorW made it, and nothing else frees it. What LocalFree returns is null, or the
        // descriptor where it couldn't free it, which nothing could be done about.
        let not_freed = unsafe { LocalFree(self.0) };
        if !not_freed.is_null() {
            tracing::debug!("couldn't free a pipe's security descriptor");
        }
    }
}

/// Returns whether `error` is Windows' error `code`.
fn is(error: &std::io::Error, code: u32) -> bool {
    error
        .raw_os_error()
        .is_some_and(|raw| u32::try_from(raw) == Ok(code))
}

/// Returns the process at the other end of a pipe, as `ask` tells it for the pipe's handle.
fn peer(
    handle: std::os::windows::io::RawHandle,
    ask: unsafe extern "system" fn(windows_sys::Win32::Foundation::HANDLE, *mut u32) -> i32,
) -> Result<u32, Error> {
    let mut pid = 0;
    // SAFETY: `handle` is a pipe's, open across the call, and `ask` writes one u32 to `pid`.
    let answered = unsafe { ask(handle, &raw mut pid) };
    if answered == 0 {
        return Err(Error::Io(std::io::Error::last_os_error()));
    }
    Ok(pid)
}

/// Checks that `pid` is this user's edualc: one of the programs installed beside the daemon,
/// or the daemon's own, run by the user the pipe is for.
fn check_window_pid(pid: u32, user: &Uid) -> Result<(), Error> {
    let ours = std::env::current_exe().map_err(Error::Io)?;
    let admitted = owner(pid).is_some_and(|theirs| {
        theirs.user == *user
            && theirs
                .program
                .is_some_and(|program| is_peer_of(&program, &ours, WINDOWS))
    });
    if admitted {
        Ok(())
    } else {
        Err(Error::Stranger { pid })
    }
}

/// Checks that the daemon a window reached runs as this user and is `edualcd` beside it (or the
/// process itself, in tests).
fn check_daemon(daemon: &NamedPipeClient, user: &Uid) -> Result<(), Error> {
    let pid = peer(daemon.as_raw_handle(), GetNamedPipeServerProcessId)?;
    let ours = std::env::current_exe().map_err(Error::Io)?;
    let admitted = owner(pid).is_some_and(|theirs| {
        theirs.user == *user
            && theirs
                .program
                .is_some_and(|program| is_peer_of(&program, &ours, DAEMONS))
    });
    if admitted {
        Ok(())
    } else {
        Err(Error::Stranger { pid })
    }
}

/// Returns whether `theirs` is one of `siblings` installed beside `ours`, or `ours` itself.
/// Windows names one file by paths that differ in case or use short names (`C:\workspace`,
/// `FSEETH~1`), as a program was started by: they are compared as the file system resolves them,
/// and a program not there any more is none.
fn is_peer_of(theirs: &Path, ours: &Path, siblings: &[&str]) -> bool {
    let Ok(theirs) = std::fs::canonicalize(theirs) else {
        return false;
    };
    std::iter::once(ours.to_path_buf())
        .chain(
            siblings
                .iter()
                .map(|name| ours.with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX))),
        )
        .filter_map(|program| std::fs::canonicalize(program).ok())
        .any(|program| program == theirs)
}

/// The window's end of a connection, which sends and blocks to take whole messages. A thread
/// of the line's own reads and writes the pipe, so that a read waiting for the daemon doesn't
/// hold up a write.
#[derive(Debug)]
pub struct Channel {
    /// Frames for the line's thread to write.
    frames: async_channel::Sender<Vec<u8>>,
    /// What the line's thread read: bytes, nothing where the daemon hung up, or the error.
    reads: async_channel::Receiver<std::io::Result<Vec<u8>>>,
}

impl Channel {
    /// Connects to the daemon, if one is listening and runs as this user.
    pub fn connect(folder: &Folder) -> Result<Self, Error> {
        let (frames, to_write) = async_channel::bounded(QUEUE);
        let (read, reads) = async_channel::bounded(QUEUE);
        let (opened, opening) = std::sync::mpsc::sync_channel(1);
        let pipe = folder.pipe.clone();
        let user = folder.user.clone();
        std::thread::Builder::new()
            .name("daemon line".to_owned())
            .spawn(move || carry(&pipe, &user, &opened, &to_write, &read))
            .map_err(Error::Io)?;
        opening.recv().map_err(|_thread_gone| Error::Closed)??;
        Ok(Self { frames, reads })
    }

    /// Returns a second end of the same connection, so that one thread sends while another
    /// takes.
    pub fn try_clone(&self) -> Result<Self, Error> {
        Ok(Self {
            frames: self.frames.clone(),
            reads: self.reads.clone(),
        })
    }

    pub fn send(&mut self, message: &impl Serialize) -> Result<(), Error> {
        let frame = frame(message)?;
        self.frames
            .send_blocking(frame)
            .map_err(|_line_gone| Error::Closed)
    }

    /// Closes the connection both ways, for every end of it: the line's thread lets go of the
    /// pipe.
    ///
    /// # Errors
    ///
    /// None on Windows; the Unix socket's may fail.
    pub fn hang_up(&self) -> Result<(), Error> {
        let closed_now = self.frames.close();
        let reads_closed_now = self.reads.close();
        if !closed_now && !reads_closed_now {
            tracing::debug!("the line was closed already");
        }
        Ok(())
    }

    /// Waits for the next message.
    pub fn recv<T: DeserializeOwned>(&mut self, deframer: &mut Deframer<T>) -> Result<T, Error> {
        loop {
            if let Some(message) = deframer.take() {
                return Ok(message);
            }
            let bytes = self
                .reads
                .recv_blocking()
                .map_err(|_line_gone| Error::Closed)?
                .map_err(closed_or)?;
            deframer.push(&bytes)?;
        }
    }
}

/// Opens the pipe and checks the daemon, says how that went on `opened`, then carries frames
/// both ways until either side ends.
fn carry(
    pipe: &str,
    user: &Uid,
    opened: &SyncSender<Result<(), Error>>,
    to_write: &async_channel::Receiver<Vec<u8>>,
    read: &async_channel::Sender<std::io::Result<Vec<u8>>>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tell(opened, Err(Error::Io(error)));
            return;
        }
    };
    runtime.block_on(async {
        let daemon = match open(pipe, user).await {
            Ok(daemon) => daemon,
            Err(error) => {
                tell(opened, Err(error));
                return;
            }
        };
        if !tell(opened, Ok(())) {
            return;
        }
        let (mut reading, mut writing) = tokio::io::split(daemon);
        let writes = async {
            while let Ok(frame) = to_write.recv().await {
                if let Err(error) = writing.write_all(&frame).await {
                    tracing::debug!(%error, "couldn't write to the daemon");
                    return;
                }
            }
        };
        let reads = async {
            let mut bytes = vec![0u8; READ];
            loop {
                let got = reading
                    .read(&mut bytes)
                    .await
                    .map(|count| bytes.get(..count).unwrap_or_default().to_vec());
                let ended = !matches!(&got, Ok(got) if !got.is_empty());
                if read.send(got).await.is_err() || ended {
                    return;
                }
            }
        };
        tokio::select! {
            () = writes => {}
            () = reads => {}
        }
    });
}

/// Tells the connecting window how opening went; `false` where it stopped waiting.
fn tell(opened: &SyncSender<Result<(), Error>>, outcome: Result<(), Error>) -> bool {
    opened.send(outcome).is_ok()
}

/// Opens the daemon's pipe, waiting out a moment where each of its instances is taken, and
/// checks that the daemon is this user's.
async fn open(pipe: &str, user: &Uid) -> Result<NamedPipeClient, Error> {
    let deadline = tokio::time::Instant::now() + BUSY;
    let daemon = loop {
        // Anonymous: the daemon can learn which process this is, but not act as its user.
        match ClientOptions::new()
            .security_qos_flags(SECURITY_ANONYMOUS)
            .open(pipe)
        {
            Ok(daemon) => break daemon,
            Err(error) if is(&error, ERROR_PIPE_BUSY) && tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(BUSY_POLL).await;
            }
            Err(error) => return Err(Error::Socket(error)),
        }
    };
    check_daemon(&daemon, user)?;
    Ok(daemon)
}

/// A connection's end in the daemon, waited on with tokio.
#[derive(Debug)]
pub struct AsyncChannel {
    stream: NamedPipeServer,
}

/// The halves of a connection in the daemon: one reads requests, another writes answers.
pub type Reading = ReadHalf<NamedPipeServer>;
pub type Writing = WriteHalf<NamedPipeServer>;

impl AsyncChannel {
    /// Accepts the next window the pipe took and checks that it is your edualc.
    pub async fn accept(listening: &Listening) -> Result<Self, Error> {
        let stream = listening
            .taken
            .recv()
            .await
            .map_err(|_pipe_gone| Error::Closed)?
            .map_err(Error::Io)?;
        let pid = peer(stream.as_raw_handle(), GetNamedPipeClientProcessId)?;
        let user = listening.user.clone();
        tokio::task::spawn_blocking(move || check_window_pid(pid, &user))
            .await
            .map_err(|_join| Error::Closed)??;
        Ok(Self { stream })
    }

    pub fn split(self) -> (Reading, Writing) {
        tokio::io::split(self.stream)
    }
}

pub async fn send(writing: &mut Writing, message: &impl Serialize) -> Result<(), Error> {
    let frame = frame(message)?;
    writing.write_all(&frame).await.map_err(closed_or)
}

pub async fn recv<T: DeserializeOwned>(
    reading: &mut Reading,
    deframer: &mut Deframer<T>,
) -> Result<T, Error> {
    let mut bytes = [0u8; READ];
    loop {
        if let Some(message) = deframer.take() {
            return Ok(message);
        }
        let read = reading.read(&mut bytes).await.map_err(closed_or)?;
        deframer.push(bytes.get(..read).ok_or(Error::Closed)?)?;
    }
}

fn closed_or(error: std::io::Error) -> Error {
    let hung_up = matches!(
        error.kind(),
        std::io::ErrorKind::UnexpectedEof
            | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::NotConnected
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
    );
    if hung_up {
        Error::Closed
    } else {
        Error::Io(error)
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncBufReadExt as _;

    use super::*;

    /// A private folder and pipe of the test's own, standing in for `%LOCALAPPDATA%\edualc` and
    /// the daemon's pipe.
    fn scratch(name: &str) -> Folder {
        let path = std::env::temp_dir().join(format!("edualc-ipc-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).expect("a scratch folder");
        Folder {
            path,
            pipe: format!(r"\\.\pipe\edualc-test-{name}-{}", std::process::id()),
            user: owner(std::process::id()).expect("our owner").user,
        }
    }

    #[test]
    fn one_daemon_binds_and_a_second_stands_back() {
        let folder = scratch("lock");
        let first = Listener::bind(&folder)
            .expect("binds")
            .expect("is the daemon");
        assert!(
            Listener::bind(&folder).expect("asks").is_none(),
            "the lock is held"
        );
        drop(first);
        assert!(
            Listener::bind(&folder).expect("asks").is_some(),
            "the lock is let go of with the daemon"
        );
        std::fs::remove_dir_all(&folder.path).expect("the scratch folder goes");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_pipe_made_already_is_not_taken_over() {
        let ours = scratch("taken-ours");
        let theirs = Folder {
            pipe: ours.pipe.clone(),
            ..scratch("taken-theirs")
        };
        let (_listening, _lock) = Listener::bind(&theirs)
            .expect("binds")
            .expect("is the daemon")
            .into_tokio()
            .expect("makes the pipe");
        assert!(matches!(
            Listener::bind(&ours)
                .expect("binds")
                .expect("holds its own lock")
                .into_tokio(),
            Err(Error::PipeTaken(_))
        ));
        std::fs::remove_dir_all(&ours.path).expect("the scratch folder goes");
        std::fs::remove_dir_all(&theirs.path).expect("the scratch folder goes");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn whole_messages_go_both_ways_until_the_window_hangs_up() {
        let folder = scratch("talk");
        let (listening, _lock) = Listener::bind(&folder)
            .expect("binds")
            .expect("is the daemon")
            .into_tokio()
            .expect("for tokio");
        let connecting = std::thread::spawn({
            let folder = scratch("talk");
            move || Channel::connect(&folder)
        });
        let (mut reading, mut writing) = AsyncChannel::accept(&listening)
            .await
            .expect("a window of ours")
            .split();
        let mut window = connecting
            .join()
            .expect("the thread ran")
            .expect("connects");
        window.send(&("hello", 1u32)).expect("sent");
        let mut deframer = Deframer::default();
        let got: (String, u32) = recv(&mut reading, &mut deframer).await.expect("taken");
        assert_eq!(got, ("hello".to_owned(), 1));
        send(&mut writing, &("back", 2u32)).await.expect("sent");
        let taking = std::thread::spawn(move || {
            let got: (String, u32) = window.recv(&mut Deframer::default()).expect("taken");
            window.hang_up().expect("hung up");
            got
        });
        assert!(matches!(
            recv::<String>(&mut reading, &mut Deframer::default()).await,
            Err(Error::Closed)
        ));
        assert_eq!(
            taking.join().expect("the thread ran"),
            ("back".to_owned(), 2)
        );
        std::fs::remove_dir_all(&folder.path).expect("the scratch folder goes");
    }

    #[test]
    fn no_pipe_is_no_daemon() {
        let folder = scratch("none");
        assert!(matches!(
            Channel::connect(&folder),
            Err(Error::Socket(error)) if error.kind() == std::io::ErrorKind::NotFound
        ));
        std::fs::remove_dir_all(&folder.path).expect("the scratch folder goes");
    }

    /// .NET's view of the pipe, from Windows PowerShell: whether its rules are protected from
    /// inheritance, and each rule's account and kind. It stays connected until the daemon hangs
    /// up.
    const LOOK_AT_THE_PIPE: &str = r"
$pipe = New-Object System.IO.Pipes.NamedPipeClientStream('.', $args[0], [System.IO.Pipes.PipeDirection]::InOut)
$pipe.Connect(5000)
$security = $pipe.GetAccessControl()
$rules = $security.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier])
$each = $rules | ForEach-Object { $_.IdentityReference.Value + ' ' + $_.AccessControlType }
[Console]::Out.WriteLine([string]$security.AreAccessRulesProtected + ' ' + ($each -join ';'))
[Console]::Out.Flush()
$null = $pipe.ReadByte()
";

    #[tokio::test(flavor = "current_thread")]
    async fn the_pipe_is_the_users_alone_and_another_program_is_refused() {
        let folder = scratch("stranger");
        let (listening, _lock) = Listener::bind(&folder)
            .expect("binds")
            .expect("is the daemon")
            .into_tokio()
            .expect("for tokio");
        let script = folder.path.join("look.ps1");
        std::fs::write(&script, LOOK_AT_THE_PIPE).expect("a script");
        let name = folder
            .pipe
            .strip_prefix(r"\\.\pipe\")
            .expect("a local pipe");
        let mut looking = tokio::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&script)
            .arg(name)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("PowerShell starts");
        let stdout = looking.stdout.take().expect("its output");
        let mut lines = tokio::io::BufReader::new(stdout).lines();
        let seen = lines
            .next_line()
            .await
            .expect("read")
            .expect("a line about the pipe");
        assert_eq!(seen, format!("True {} Allow", *folder.user));
        let pid = looking.id().expect("running");
        assert!(matches!(
            AsyncChannel::accept(&listening).await,
            Err(Error::Stranger { pid: refused }) if refused == pid
        ));
        let ended = looking.wait().await.expect("PowerShell ends");
        assert!(ended.success(), "PowerShell ended as the daemon hung up");
        std::fs::remove_dir_all(&folder.path).expect("the scratch folder goes");
    }

    #[test]
    fn a_window_is_a_program_beside_the_daemon_however_its_path_is_spelled() {
        let folder = std::env::temp_dir().join(format!("edualc-programs-{}", std::process::id()));
        let other = folder.join("other");
        std::fs::create_dir_all(&other).expect("scratch folders");
        for program in ["edualc.exe", "edualcd.exe", "powershell.exe"] {
            std::fs::write(folder.join(program), b"").expect("a program");
        }
        std::fs::write(other.join("edualc.exe"), b"").expect("a program");
        let window = folder.join("edualc.exe");
        let daemon = folder.join("edualcd.exe");

        assert!(is_peer_of(&window, &daemon, WINDOWS));
        assert!(is_peer_of(&daemon, &daemon, WINDOWS));
        // Another spelling of the same file, as a PATH may give it; the temporary folder holds
        // a short name where the user's is long.
        let shouted = PathBuf::from(folder.to_string_lossy().to_uppercase()).join("EDUALC.EXE");
        assert!(
            is_peer_of(&shouted, &daemon, WINDOWS),
            "{}",
            shouted.display()
        );
        assert!(!is_peer_of(&other.join("edualc.exe"), &daemon, WINDOWS));
        assert!(!is_peer_of(
            &folder.join("powershell.exe"),
            &daemon,
            WINDOWS
        ));
        assert!(!is_peer_of(&folder.join("gone.exe"), &daemon, WINDOWS));
        assert!(is_peer_of(&daemon, &window, DAEMONS));
        assert!(!is_peer_of(
            &folder.join("powershell.exe"),
            &window,
            DAEMONS
        ));
        std::fs::remove_dir_all(&folder).expect("scratch cleaned");
    }
}
