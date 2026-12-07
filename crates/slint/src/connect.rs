//! The window's line to its daemon (see `ipc`), the daemon started if none runs; or, with
//! `--standalone`, to a daemon on a thread of the window's own, over channels in memory.

#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use async_channel::Sender;

use crate::app::Event;
use crate::ipc::{self, Channel, Deframer, Folder, FromDaemon, PROTOCOL, ToDaemon};
use crate::link::Greeting;
use crate::link::{Inbox, Link, NotGreeted, QUEUE, greeted};

/// How long a daemon just started gets to listen.
const DAEMON_START: Duration = Duration::from_secs(3);
/// Windows' process creation flags (`CREATE_NO_WINDOW`, `CREATE_NEW_PROCESS_GROUP`).
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error(transparent)]
    Ipc(#[from] ipc::Error),
    #[error("couldn't start the edualc daemon: {0}")]
    Start(#[source] std::io::Error),
    #[error("the edualc daemon didn't come up")]
    NoDaemon,
    #[error(
        "the edualc daemon running is another version; it ends once its windows and sessions do"
    )]
    Version,
    #[error("the edualc daemon said something out of turn as the window connected")]
    OutOfTurn,
}

/// A line to the daemon, greeted, its threads not started yet.
#[derive(Debug)]
pub(crate) struct Connected {
    pub(crate) line: Line,
    /// What the daemon tells as the window connects.
    pub(crate) greeting: Greeting,
}

/// The line itself, greeted, its threads not started yet.
#[derive(Debug)]
pub(crate) enum Line {
    /// To `edualcd`, over its socket.
    Daemon {
        channel: Channel,
        deframer: Deframer<FromDaemon>,
    },
    /// To the daemon in this process, which ends as its line closes.
    Within {
        asks: tokio::sync::mpsc::Sender<ToDaemon>,
        says: tokio::sync::mpsc::Receiver<FromDaemon>,
        daemon: std::thread::JoinHandle<std::process::ExitCode>,
    },
}

/// The line, carried: what the window asks goes to `link`. A daemon in this process is ended
/// with [`Running::end`] as the window closes.
#[derive(Debug)]
pub(crate) struct Running {
    pub(crate) link: Link,
    within: Option<(Link, std::thread::JoinHandle<std::process::ExitCode>)>,
}

impl Running {
    /// Ends the daemon in this process, if there is one, and waits for it to end its sessions.
    /// `edualcd` goes on: it ends once its windows and sessions do.
    pub(crate) fn end(self) {
        let Some((link, daemon)) = self.within else {
            return;
        };
        // Closed for every end of it, the app's among them: the daemon's line closes.
        link.close();
        if daemon.join().is_err() {
            tracing::warn!("the daemon in this window failed as it ended");
        }
    }
}

/// Starts the daemon on a thread of this process, and greets it: no socket, nothing on the
/// network, no `edualcd`. Its sessions are this window's alone, and end as it closes.
pub(crate) fn within() -> Result<Connected, Error> {
    let (line, asks, mut says) = edualc_host::Line::pair();
    let daemon = std::thread::Builder::new()
        .name("daemon".to_owned())
        .spawn(move || edualc_host::run_within(line))
        .map_err(Error::Start)?;
    asks.blocking_send(ToDaemon::Hello { protocol: PROTOCOL })
        .map_err(|_ended| Error::NoDaemon)?;
    let hello = says.blocking_recv().ok_or(Error::NoDaemon)?;
    let hosted = says.blocking_recv().ok_or(Error::NoDaemon)?;
    Ok(Connected {
        line: Line::Within { asks, says, daemon },
        greeting: greeting(hello, hosted)?,
    })
}

/// Reads the daemon's greeting from its first two messages.
fn greeting(hello: FromDaemon, hosted: FromDaemon) -> Result<Greeting, Error> {
    greeted(hello, hosted).map_err(|failure| match failure {
        NotGreeted::Version => Error::Version,
        NotGreeted::OutOfTurn => Error::OutOfTurn,
    })
}

/// Connects to the daemon, starting it if none runs.
pub(crate) fn connect() -> Result<Connected, Error> {
    let folder = Folder::open()?;
    let mut channel = match Channel::connect(&folder) {
        Ok(channel) => channel,
        Err(error) => {
            tracing::info!(%error, "starting the edualc daemon");
            start_daemon(&folder)?;
            wait_for_daemon(&folder)?
        }
    };
    let mut deframer = Deframer::default();
    channel.send(&ToDaemon::Hello { protocol: PROTOCOL })?;
    let hello = match channel.recv(&mut deframer) {
        Ok(hello) => hello,
        // A daemon of another version may frame messages otherwise, and hang up on ours.
        Err(ipc::Error::Closed | ipc::Error::Oversized | ipc::Error::Unreadable(_)) => {
            return Err(Error::Version);
        }
        Err(error) => return Err(error.into()),
    };
    let hosted = channel.recv(&mut deframer)?;
    Ok(Connected {
        line: Line::Daemon { channel, deframer },
        greeting: greeting(hello, hosted)?,
    })
}

/// Starts the threads that carry the line; what the daemon says comes to the app as `events`.
pub(crate) fn run(line: Line, events: Sender<Event>) -> Result<Running, Error> {
    let (link, queue) = async_channel::bounded(QUEUE);
    match line {
        Line::Daemon {
            mut channel,
            deframer,
        } => {
            let reading = channel.try_clone()?;
            std::thread::spawn(move || {
                while let Ok(message) = queue.recv_blocking() {
                    if let Err(error) = channel.send(&message) {
                        tracing::warn!(%error, "lost the daemon");
                        break;
                    }
                }
            });
            std::thread::spawn(move || read(reading, deframer, &events));
            Ok(Running { link, within: None })
        }
        Line::Within {
            asks,
            mut says,
            daemon,
        } => {
            std::thread::spawn(move || {
                while let Ok(message) = queue.recv_blocking() {
                    if asks.blocking_send(message).is_err() {
                        tracing::warn!("the daemon in this window ended");
                        break;
                    }
                }
            });
            std::thread::spawn(move || {
                let mut inbox = Inbox::default();
                while let Some(message) = says.blocking_recv() {
                    if let Some(event) = inbox.take(message)
                        && events.send_blocking(event).is_err()
                    {
                        return;
                    }
                }
                if events.send_blocking(Event::DaemonLost).is_err() {
                    tracing::debug!("the window closed with its daemon");
                }
            });
            Ok(Running {
                link: link.clone(),
                within: Some((link, daemon)),
            })
        }
    }
}

/// Starts the daemon, `edualcd` beside this program, in a process group of its own (a
/// terminal's hangup doesn't reach it), its log in the private folder.
fn start_daemon(folder: &Folder) -> Result<(), Error> {
    let program = std::env::current_exe()
        .map_err(Error::Start)?
        .with_file_name(format!("edualcd{}", std::env::consts::EXE_SUFFIX));
    let log = folder.log_file()?;
    let mut command = Command::new(program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    #[cfg(unix)]
    command.process_group(0);
    // A console of its own that isn't shown, which the programs it runs share: a terminal's
    // Ctrl+C doesn't reach it, and none of them opens a window.
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    let mut daemon = command.spawn().map_err(Error::Start)?;
    // Reaped when it ends, which is after this window, as a rule.
    std::thread::spawn(move || {
        if let Err(error) = daemon.wait() {
            tracing::debug!(%error, "couldn't wait for the daemon");
        }
    });
    Ok(())
}

fn wait_for_daemon(folder: &Folder) -> Result<Channel, Error> {
    let deadline = Instant::now() + DAEMON_START;
    loop {
        match Channel::connect(folder) {
            Ok(channel) => return Ok(channel),
            Err(error) if Instant::now() > deadline => {
                tracing::warn!(%error, "the daemon didn't come up");
                return Err(Error::NoDaemon);
            }
            Err(_not_yet) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// Passes what the daemon says on as the app's events, until the line is lost.
fn read(mut channel: Channel, mut deframer: Deframer<FromDaemon>, events: &Sender<Event>) {
    let mut inbox = Inbox::default();
    loop {
        let message = match channel.recv(&mut deframer) {
            Ok(message) => message,
            Err(error) => {
                tracing::warn!(%error, "lost the daemon");
                // The sending thread's end would keep the line open, and the daemon would take
                // the window to be there still.
                if let Err(error) = channel.hang_up() {
                    tracing::debug!(%error, "the line was closed already");
                }
                if events.send_blocking(Event::DaemonLost).is_err() {
                    tracing::debug!("the window closed with the daemon");
                }
                return;
            }
        };
        if let Some(event) = inbox.take(message)
            && events.send_blocking(event).is_err()
        {
            return;
        }
    }
}
