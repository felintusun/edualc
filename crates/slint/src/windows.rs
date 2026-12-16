//! The windows of this process: the first, and those sessions pop out into. Each has a line to
//! the daemon and an app of its own; the process ends with the last of them.

use std::path::PathBuf;

use slint::ComponentHandle;

use crate::appearance::Fonts;
use crate::ids::SessionId;
use crate::ipc::DeviceName;
use crate::ipc::pairing::Server;
use crate::ipc::servers::Servers;
use crate::link::Link;
use crate::provider::Backend;
use crate::sessions::ClaudeHome;
use crate::start::servers_path;
use crate::{app, connect, generated, ui};

/// A window's name among this process's windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowKey(u32);

/// The finished background connection for a popped-out window.
struct PoppedOut {
    begin: Begin,
    windows: Windows,
    lines: Lines,
    connected: Result<connect::Connected, connect::Error>,
}

/// Which wartend an open window wants to switch to in-place.
#[derive(Debug, Clone)]
pub(crate) enum SwitchTarget {
    Local,
    Server(String),
}

/// The finished background connection for an in-place switch.
struct Switched {
    key: WindowKey,
    lines: Lines,
    connected: Result<connect::Connected, String>,
}

/// What a window asks of the keeper of the windows.
enum Ask {
    /// A window of its own for `session`, which works in `folder`.
    PopOut {
        from: WindowKey,
        folder: PathBuf,
        session: SessionId,
    },
    /// The background connection for a popped-out window finished.
    PoppedOut(async_channel::Receiver<PoppedOut>),
    /// Switches this window in-place to another wartend.
    Switch {
        key: WindowKey,
        target: SwitchTarget,
    },
    /// The background connection for an in-place switch finished.
    Switched(async_channel::Receiver<Switched>),
    Closed(WindowKey),
}

/// A window's way to the keeper of this process's windows.
#[derive(Debug, Clone)]
pub(crate) struct Windows {
    asks: async_channel::Sender<Ask>,
    key: WindowKey,
}

impl Windows {
    /// Asks for a window of its own for `session`, which works in `folder`.
    pub(crate) fn pop_out(&self, folder: PathBuf, session: SessionId) {
        self.ask(Ask::PopOut {
            from: self.key,
            folder,
            session,
        });
    }

    /// Switches this window in-place to `target` without closing the window.
    pub(crate) fn switch(&self, target: SwitchTarget) {
        self.ask(Ask::Switch {
            key: self.key,
            target,
        });
    }

    /// Says this window closed; the process ends with the last.
    pub(crate) fn closed(&self) {
        self.ask(Ask::Closed(self.key));
    }

    fn ask(&self, ask: Ask) {
        if self.asks.try_send(ask).is_err() {
            tracing::debug!("the windows' keeper is gone");
        }
    }
}

/// Where a further window's line to the daemon comes from.
#[derive(Debug, Clone)]
pub(crate) enum Lines {
    /// `wartend`, connected to as the first window was.
    Daemon,
    /// The daemon on a thread of this process.
    Within(tokio::sync::mpsc::Sender<warte_host::Line>),
    /// A remote `wartend`, over HTTPS or Bluetooth RFCOMM, paired with as `name`.
    Remote {
        name: app::MachineName,
        server: Server,
    },
}

impl Lines {
    fn connect(&self) -> Result<connect::Connected, connect::Error> {
        match self {
            Self::Daemon => connect::connect(),
            Self::Within(more) => connect::within_again(more),
            Self::Remote { server, .. } => connect::remote(server),
        }
    }

    /// Returns the machine reached, with Claude Code's folder `claude` where it is this one's.
    fn reached(&self, claude: Option<&ClaudeHome>) -> app::Reached {
        match self {
            Self::Daemon | Self::Within(_) => app::Reached::ThisMachine(claude.cloned()),
            Self::Remote { name, .. } => app::Reached::Paired(name.clone()),
        }
    }
}

/// What each window opens with besides its own line, found once, for the first.
#[derive(Debug)]
pub(crate) struct Opener {
    pub(crate) fonts: Fonts,
    /// In logical pixels.
    pub(crate) text_size: f32,
    pub(crate) claude: Option<ClaudeHome>,
    pub(crate) lines: Lines,
}

/// What a window starts on: a folder or the start page, a session to continue, a permission
/// mode, a first prompt.
#[derive(Debug)]
pub(crate) struct Begin {
    pub(crate) start: app::Start,
    pub(crate) resume: Option<SessionId>,
    pub(crate) mode: Option<app::PermissionMode>,
    pub(crate) prompt: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error(transparent)]
    Connect(#[from] connect::Error),
    #[error(transparent)]
    Platform(#[from] slint::PlatformError),
    #[error("the window's event loop is gone: {0}")]
    EventLoop(#[from] slint::EventLoopError),
}

/// A window open, and its line to the daemon.
struct Open {
    key: WindowKey,
    window: generated::AppWindow,
    link: Link,
    events: async_channel::Sender<app::Event>,
    lines: Lines,
    /// Ends the watch on this machine's `config.toml` as it is dropped.
    _watching: Option<tokio::sync::oneshot::Sender<()>>,
}

/// Opens the first window, on `connected`, and keeps the windows from then on: it opens those
/// sessions pop out into, switches wartends in-place, and ends the event loop as the last closes.
///
/// # Errors
///
/// Fails if the first window can't be made or shown.
pub(crate) fn start(
    opener: Opener,
    connected: connect::Connected,
    begin: Begin,
) -> Result<(), Error> {
    let (asks, asked) = async_channel::unbounded();
    let windows = Windows {
        asks,
        key: WindowKey(1),
    };
    let lines = opener.lines.clone();
    let first = open(&opener, lines, connected, begin, windows.clone())?;
    slint::spawn_local(keep(opener, windows, asked, first))?;
    Ok(())
}

async fn keep(opener: Opener, first: Windows, asked: async_channel::Receiver<Ask>, opened: Open) {
    let mut open_windows = vec![opened];
    let mut last_key = first.key;
    while let Ok(ask) = asked.recv().await {
        match ask {
            Ask::PopOut {
                from,
                folder,
                session,
            } => {
                last_key = WindowKey(last_key.0.wrapping_add(1));
                let windows = Windows {
                    asks: first.asks.clone(),
                    key: last_key,
                };
                let begin = Begin {
                    // The program of a new session started there; the session's own is read
                    // from what runs it.
                    start: app::Start {
                        cwd: Some(folder),
                        backend: Backend::default(),
                        model: None,
                    },
                    resume: Some(session),
                    mode: None,
                    prompt: None,
                };
                let lines = open_windows
                    .iter()
                    .find(|window| window.key == from)
                    .map_or_else(|| opener.lines.clone(), |window| window.lines.clone());
                let reply = first.asks.clone();
                // Connect off the Slint UI thread so daemon restarts or waits never freeze
                // existing windows.
                std::thread::spawn(move || {
                    let connected = lines.connect();
                    let (send, recv) = async_channel::bounded(1);
                    if send
                        .try_send(PoppedOut {
                            begin,
                            windows,
                            lines,
                            connected,
                        })
                        .is_err()
                        || reply.try_send(Ask::PoppedOut(recv)).is_err()
                    {
                        tracing::debug!("the windows' keeper is gone");
                    }
                });
            }
            Ask::PoppedOut(ready) => {
                if let Ok(PoppedOut {
                    begin,
                    windows,
                    lines,
                    connected,
                }) = ready.try_recv()
                {
                    match connected
                        .map_err(Error::from)
                        .and_then(|connected| open(&opener, lines, connected, begin, windows))
                    {
                        Ok(window) => open_windows.push(window),
                        // It runs on in the daemon, listed under Open on the start page.
                        Err(error) => tracing::warn!(%error, "the session didn't pop out"),
                    }
                }
            }
            Ask::Switch { key, target } => {
                let reply = first.asks.clone();
                std::thread::spawn(move || {
                    let (lines, connected) = connect_target(target);
                    let (send, recv) = async_channel::bounded(1);
                    if send
                        .try_send(Switched {
                            key,
                            lines,
                            connected,
                        })
                        .is_err()
                        || reply.try_send(Ask::Switched(recv)).is_err()
                    {
                        tracing::debug!("the windows' keeper is gone");
                    }
                });
            }
            Ask::Switched(ready) => {
                if let Ok(Switched {
                    key,
                    lines,
                    connected,
                }) = ready.try_recv()
                    && let Some(slot) = open_windows.iter_mut().find(|window| window.key == key)
                {
                    match connected {
                        Ok(connected) => {
                            let windows = Windows {
                                asks: first.asks.clone(),
                                key,
                            };
                            let begin = Begin {
                                start: app::Start {
                                    cwd: None,
                                    backend: Backend::default(),
                                    model: None,
                                },
                                resume: None,
                                mode: None,
                                prompt: None,
                            };
                            let window = slot.window.clone_strong();
                            // End the previous App's line before wiring the same window to the new one.
                            slot.link.close();
                            slot._watching = None;
                            window.global::<generated::Preferences>().set_open(false);
                            window.global::<generated::Nav>().set_needs_you_open(false);
                            match attach(&opener, lines, window, connected, begin, windows) {
                                Ok(replaced) => *slot = replaced,
                                Err(error) => {
                                    tracing::warn!(%error, "switching wartend in-place failed");
                                }
                            }
                        }
                        Err(error) => {
                            if slot
                                .events
                                .try_send(app::Event::SwitchFailed(error))
                                .is_err()
                            {
                                tracing::debug!("the window's events ended before switch failure");
                            }
                        }
                    }
                }
            }
            Ask::Closed(key) => {
                open_windows.retain(|window| {
                    let closed = window.key == key;
                    if closed {
                        // Closed for every end of it, the app's among them: the line hangs up.
                        window.link.close();
                    }
                    !closed
                });
                if open_windows.is_empty() {
                    break;
                }
            }
        }
    }
    // A daemon in this process ends once every line is closed, the way to open more among them.
    drop(opener);
    if let Err(error) = slint::quit_event_loop() {
        tracing::warn!(%error, "the last window didn't end the event loop");
    }
}

fn connect_target(target: SwitchTarget) -> (Lines, Result<connect::Connected, String>) {
    match target {
        SwitchTarget::Local => (
            Lines::Daemon,
            connect::connect().map_err(|error| error.to_string()),
        ),
        SwitchTarget::Server(name) => {
            let loaded = (|| -> Result<(Lines, connect::Connected), String> {
                let path = servers_path()?;
                let mut servers = Servers::load(&path).map_err(|error| error.to_string())?;
                let (chosen_name, server) = servers
                    .chosen(Some(&name))
                    .map_err(|error| error.to_string())?;
                let connected = connect::remote(&server).map_err(|error| error.to_string())?;
                servers.record_reached(&chosen_name);
                if let Err(error) = servers.save(&path) {
                    tracing::warn!(%error, "couldn't save last-reached time in pairings.json");
                }
                let lines = Lines::Remote {
                    name: app::MachineName::from(chosen_name),
                    server,
                };
                Ok((lines, connected))
            })();
            match loaded {
                Ok((lines, connected)) => (lines, Ok(connected)),
                Err(error) => (Lines::Daemon, Err(error)),
            }
        }
    }
}

/// Opens a new window on `connected`, with an app of its own that starts on `begin`.
fn open(
    opener: &Opener,
    lines: Lines,
    connected: connect::Connected,
    begin: Begin,
    windows: Windows,
) -> Result<Open, Error> {
    let window = generated::AppWindow::new()?;
    let opened = attach(opener, lines, window, connected, begin, windows)?;
    if let Err(error) = opened.window.show() {
        opened.link.close();
        return Err(error.into());
    }
    Ok(opened)
}

/// Attaches a freshly connected `App` onto `window` (used for both new windows and in-place
/// wartend switches).
fn attach(
    opener: &Opener,
    lines: Lines,
    window: generated::AppWindow,
    connected: connect::Connected,
    begin: Begin,
    windows: Windows,
) -> Result<Open, Error> {
    let connect::Connected { line, greeting } = connected;
    let reached = lines.reached(opener.claude.as_ref());
    let paired = matches!(reached, app::Reached::Paired(_));
    let can_switch = !matches!(lines, Lines::Within(_));
    let local_name =
        DeviceName::of_this_machine().map_or_else(String::new, |name| name.to_string());
    let desktop = app::Desktop::of(
        &greeting,
        opener.text_size,
        crate::seat::finds_windows(),
        reached,
        std::env::var_os("PATH")
            .map_or_else(Vec::new, |path| crate::editor::Editor::found_on(&path)),
        app::SpeechTools {
            tts: crate::tts::TtsEngine::found_on_path(),
            stt: crate::stt::SttEngine::found_on_path(),
            recorder: crate::stt::Recorder::first_on_path(),
        },
    )
    .with_switching(local_name, can_switch);
    let connect::Started {
        link,
        events,
        received,
    } = connect::run(line)?;
    ui::wire(&window, &events);
    // A window on another machine takes its own keys from this machine's `config.toml`, and
    // watches it. One on wartend's machine has them from wartend, which watches the same file.
    let watching = paired.then(|| watch_config(events.clone())).flatten();
    let here = paired.then(|| crate::settings::load().map_err(|error| error.to_string()));
    let settings = match (greeting.settings, here) {
        (Ok(mut settings), Some(Ok(here))) => {
            settings.take_window_keys(&here);
            Ok(settings)
        }
        // What one side couldn't read leaves the other as read, and is told once the app runs.
        (settings, Some(here)) => {
            if events
                .send_blocking(app::Event::WindowSettingsRead(here))
                .is_err()
            {
                tracing::debug!("the window's events ended before it opened");
            }
            settings
        }
        (settings, None) => settings,
    };
    let key = windows.key;
    let frontend = ui::SlintFrontend::new(
        window.clone_strong(),
        opener.fonts.clone(),
        events.clone(),
        windows,
    );
    let mut app = app::App::new(
        frontend,
        events.clone(),
        link.clone(),
        desktop,
        settings,
        begin.start,
    );
    app.begin(
        greeting.hosted,
        greeting.live,
        begin.resume,
        begin.mode,
        begin.prompt.as_deref(),
    );
    if let Err(error) = slint::spawn_local(app.run(received)) {
        link.close();
        return Err(error.into());
    }
    Ok(Open {
        key,
        window,
        link,
        events,
        lines,
        _watching: watching,
    })
}

/// Reads this machine's settings anew for the window each time its `config.toml` changes, on a
/// thread of its own, until the sender returned is dropped.
fn watch_config(
    events: async_channel::Sender<app::Event>,
) -> Option<tokio::sync::oneshot::Sender<()>> {
    let file = match crate::settings::config_file() {
        Ok(file) => file,
        Err(error) => {
            tracing::warn!(%error, "changes to config.toml go unnoticed");
            return None;
        }
    };
    let (watching, ended) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime.block_on(follow_config(file, &events, ended)),
            Err(error) => tracing::warn!(%error, "changes to config.toml go unnoticed"),
        }
    });
    Some(watching)
}

async fn follow_config(
    file: std::path::PathBuf,
    events: &async_channel::Sender<app::Event>,
    mut ended: tokio::sync::oneshot::Receiver<()>,
) {
    let (changed, mut told) = tokio::sync::mpsc::channel(1);
    let mut watch = std::pin::pin!(warte_host::watch_file(file, changed));
    loop {
        tokio::select! {
            () = &mut watch => return,
            _ = &mut ended => return,
            Some(()) = told.recv() => {
                let read = crate::settings::load().map_err(|error| error.to_string());
                if events.send(app::Event::WindowSettingsRead(read)).await.is_err() {
                    return;
                }
            }
        }
    }
}
