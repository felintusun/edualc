//! The window's line to its daemon (see `ipc`), the daemon started if none runs; or, with
//! `--standalone`, to a daemon on a thread of the window's own, over channels in memory.

#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};

use crate::app::Event;
use crate::ipc::pairing::Server;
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
    #[error(transparent)]
    Remote(#[from] edualc_core::line::Error),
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
    /// To the daemon in this process.
    Within {
        asks: tokio::sync::mpsc::Sender<ToDaemon>,
        says: tokio::sync::mpsc::Receiver<FromDaemon>,
    },
    /// To a remote `edualcd`, over HTTPS or Bluetooth RFCOMM. Its thread runs from the start:
    /// the line it would carry until then is large.
    Remote(Started),
}

/// A line whose threads carry it: where the window asks, and where what the daemon says comes
/// to the app.
#[derive(Debug)]
pub(crate) struct Started {
    pub(crate) link: Link,
    pub(crate) events: Sender<Event>,
    pub(crate) received: Receiver<Event>,
}

/// Connects to a remote `edualcd` (over HTTPS or Bluetooth RFCOMM).
pub(crate) fn remote(server: &Server) -> Result<Connected, Error> {
    let (ready, greeting) = edualc_core::line::connect(server)?.into_ready();
    let (events, received) = async_channel::unbounded();
    let link = ready.run(events.clone());
    Ok(Connected {
        line: Line::Remote(Started {
            link,
            events,
            received,
        }),
        greeting,
    })
}

/// The daemon on a thread of this process, which serves this process's windows alone.
#[derive(Debug)]
pub(crate) struct Within {
    /// Ends once every window's line is closed, and `more` with them, having ended its
    /// sessions.
    pub(crate) daemon: std::thread::JoinHandle<std::process::ExitCode>,
    /// Takes the line of each further window ([`within_again`]).
    pub(crate) more: tokio::sync::mpsc::Sender<edualc_host::Line>,
}

/// Starts the daemon on a thread of this process, and greets it: no socket, nothing on the
/// network, no `edualcd`. Its sessions are this process's windows' alone, and end as they close.
pub(crate) fn within() -> Result<(Connected, Within), Error> {
    let (line, asks, says) = edualc_host::Line::pair();
    let (more, lines) = tokio::sync::mpsc::channel(1);
    let daemon = std::thread::Builder::new()
        .name("daemon".to_owned())
        .spawn(move || edualc_host::run_within(line, lines))
        .map_err(Error::Start)?;
    Ok((greet_within(asks, says)?, Within { daemon, more }))
}

/// Starts the scripted demo daemon on a thread of this process: sample conversations, no real
/// agent processes and nothing written to disk.
pub(crate) fn demo() -> Result<(Connected, Within), Error> {
    let (line, asks, says) = edualc_host::Line::pair();
    let (more, mut lines) = tokio::sync::mpsc::channel(4);
    let daemon = std::thread::Builder::new()
        .name("demo-daemon".to_owned())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return std::process::ExitCode::FAILURE;
            };
            runtime.block_on(async move {
                tokio::spawn(edualc_host::demo::run(line));
                while let Some(next) = lines.recv().await {
                    tokio::spawn(edualc_host::demo::run(next));
                }
            });
            std::process::ExitCode::SUCCESS
        })
        .map_err(Error::Start)?;
    Ok((greet_within(asks, says)?, Within { daemon, more }))
}

/// Connects another window of this process to the daemon on its thread.
pub(crate) fn within_again(
    more: &tokio::sync::mpsc::Sender<edualc_host::Line>,
) -> Result<Connected, Error> {
    let (line, asks, says) = edualc_host::Line::pair();
    more.blocking_send(line).map_err(|_ended| Error::NoDaemon)?;
    greet_within(asks, says)
}

fn greet_within(
    asks: tokio::sync::mpsc::Sender<ToDaemon>,
    mut says: tokio::sync::mpsc::Receiver<FromDaemon>,
) -> Result<Connected, Error> {
    asks.blocking_send(ToDaemon::Hello { protocol: PROTOCOL })
        .map_err(|_ended| Error::NoDaemon)?;
    let hello = says.blocking_recv().ok_or(Error::NoDaemon)?;
    let hosted = says.blocking_recv().ok_or(Error::NoDaemon)?;
    Ok(Connected {
        line: Line::Within { asks, says },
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

/// Starts the threads that carry the line, unless they run already. Closing the link hangs up.
pub(crate) fn run(line: Line) -> Result<Started, Error> {
    let (events, received) = async_channel::unbounded();
    let (link, queue) = async_channel::bounded(QUEUE);
    let link = match line {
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
                // The window closed its link: the line hangs up now, though the reading end is
                // open still, as the process may go on with other windows.
                if let Err(error) = channel.hang_up() {
                    tracing::debug!(%error, "the line was closed already");
                }
            });
            let sending = events.clone();
            std::thread::spawn(move || read(reading, deframer, &sending));
            link
        }
        Line::Within { asks, mut says } => {
            std::thread::spawn(move || {
                while let Ok(message) = queue.recv_blocking() {
                    if asks.blocking_send(message).is_err() {
                        tracing::warn!("the daemon in this window ended");
                        break;
                    }
                }
            });
            let sending = events.clone();
            std::thread::spawn(move || {
                let mut inbox = Inbox::default();
                while let Some(message) = says.blocking_recv() {
                    if let Some(event) = inbox.take(message)
                        && sending.send_blocking(event).is_err()
                    {
                        return;
                    }
                }
                if sending.send_blocking(Event::DaemonLost).is_err() {
                    tracing::debug!("the window closed with its daemon");
                }
            });
            link
        }
        Line::Remote(started) => return Ok(started),
    };
    Ok(Started {
        link,
        events,
        received,
    })
}

/// Starts this program as the local daemon (`edualc --daemon`), in a process group of its own
/// (a terminal's hangup doesn't reach it), its log in the private folder.
fn start_daemon(folder: &Folder) -> Result<(), Error> {
    let program = std::env::current_exe().map_err(Error::Start)?;
    let log = folder.log_file()?;
    let mut command = Command::new(program);
    command
        .arg("--daemon")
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
            // The window closed, and its line hung up.
            Err(error) if events.is_closed() => {
                tracing::debug!(%error, "the window's line hung up");
                return;
            }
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
