//! The daemon (`wartend`): runs the sessions for the windows, which outlive the window that
//! started them, and does what windows ask of the desktop.

mod acts;
mod admission;
mod connection;
mod hub;
mod pending;
mod pipes;
mod session;

use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::ipc::{self, FromDaemon, ToDaemon};
use crate::sessions::ClaudeHome;
use crate::{files, settings, snapshots};

use connection::{Shared, WindowId, window, window_over};
use hub::Hub;

/// How long the daemon waits, with no window and no session, before it ends.
const IDLE: Duration = Duration::from_secs(5);
/// How long a window has to say hello.
const HELLO: Duration = Duration::from_secs(2);
/// How long a process whose input closed gets to end before it is killed.
const GRACE: Duration = Duration::from_secs(3);
/// How long a session no window shows may stay quiet before it is ended.
const QUIET: Duration = Duration::from_secs(60 * 60);
/// How often a session's wake is checked against the wall clock: the loop's own clock stands
/// still while the machine sleeps, so a wake due meanwhile comes at most this long after.
const WAKE_CHECK: Duration = Duration::from_secs(60);
/// Messages queued for a window, requests from it, commands for a session.
const QUEUE: usize = 1024;
/// Permission requests kept for a window to come: more unanswered than this is a runaway.
const MAX_PENDING: usize = 64;

/// A window's line, whatever carries it: what it asks (its hello first) and where what the
/// daemon says to it goes. Whatever carries the line makes the messages and takes them.
#[derive(Debug)]
pub struct Line {
    pub requests: mpsc::Receiver<ToDaemon>,
    pub outbox: mpsc::Sender<FromDaemon>,
    caller: Caller,
}

/// Where a line's window is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Caller {
    /// On wartend's own machine: by its socket, or in its own process.
    ThisMachine,
    /// On a device that joined wartend, over the network or Bluetooth.
    Device(crate::ipc::DeviceId),
    /// The demo's, which runs nothing.
    Demo,
}

impl Line {
    /// Makes the line of a window on this machine, and its other end: what the window asks
    /// goes in at the sender, and what the daemon says comes out at the receiver.
    #[must_use]
    pub fn pair() -> (Self, mpsc::Sender<ToDaemon>, mpsc::Receiver<FromDaemon>) {
        Self::pair_for(Caller::ThisMachine)
    }

    /// Makes the line of a window at `caller`, and its other end, as [`Line::pair`] does.
    pub(crate) fn pair_for(
        caller: Caller,
    ) -> (Self, mpsc::Sender<ToDaemon>, mpsc::Receiver<FromDaemon>) {
        let (asks, requests) = mpsc::channel(QUEUE);
        let (outbox, says) = mpsc::channel(QUEUE);
        let line = Self {
            requests,
            outbox,
            caller,
        };
        (line, asks, says)
    }
}

/// Where the daemon takes windows from besides its socket.
#[derive(Debug, Default)]
pub struct Options {
    /// The network side, if there is one: the lines of devices that joined are windows too. The
    /// daemon does not end while it serves them, as a service doesn't.
    pub network: Option<crate::net::Config>,
    /// The Bluetooth RFCOMM side, if enabled: the lines of devices that joined over Bluetooth
    /// are windows too.
    #[cfg(any(target_os = "linux", windows))]
    pub bluetooth: Option<crate::net::BluetoothConfig>,
}

/// Runs the daemon; it returns as it ends.
pub fn run(options: Options) -> std::process::ExitCode {
    #[cfg(windows)]
    let _running = match crate::running::hold() {
        Ok(running) => Some(running),
        Err(error) => {
            tracing::warn!(%error, "the installer won't see this daemon running");
            None
        }
    };
    // Closed to the user's other processes: its memory, and the descriptors it holds (the
    // claude processes' and the image decoder's pipes). Windows check it by user, not program.
    #[cfg(target_os = "linux")]
    if let Err(error) =
        rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
    {
        tracing::warn!(%error, "the daemon stays open to the user's other processes");
    }
    let Some(claude) = ClaudeHome::of_user() else {
        tracing::error!(
            "no folder of Claude Code's: neither $CLAUDE_CONFIG_DIR nor a home folder is set"
        );
        return std::process::ExitCode::FAILURE;
    };
    let folder = match ipc::Folder::open() {
        Ok(folder) => folder,
        Err(error) => {
            tracing::error!(%error, "no private place for the daemon");
            return std::process::ExitCode::FAILURE;
        }
    };
    let listener = match ipc::Listener::bind(&folder) {
        Ok(Some(listener)) => listener,
        Ok(None) => {
            tracing::info!("another daemon runs");
            return std::process::ExitCode::SUCCESS;
        }
        Err(error) => {
            tracing::error!(%error, "couldn't listen");
            return std::process::ExitCode::FAILURE;
        }
    };
    // From here a window, `wartend --pair` or `wartend tui` reaches it.
    tracing::info!("taking windows");
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "no runtime");
            return std::process::ExitCode::FAILURE;
        }
    };
    match runtime.block_on(serve(listener, options, claude)) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "the daemon failed");
            std::process::ExitCode::FAILURE
        }
    }
}

/// Runs the daemon in this process for the window at the other end of `line`, and for each
/// window of the same process whose line comes through `more`: no socket, no network, no other
/// program's window. It ends as the last of them hangs up once `more` is closed, and its
/// sessions with it.
pub fn run_within(line: Line, mut more: mpsc::Receiver<Line>) -> std::process::ExitCode {
    let Some(claude) = ClaudeHome::of_user() else {
        tracing::error!(
            "no folder of Claude Code's: neither $CLAUDE_CONFIG_DIR nor a home folder is set"
        );
        return std::process::ExitCode::FAILURE;
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "no runtime");
            return std::process::ExitCode::FAILURE;
        }
    };
    runtime.block_on(async {
        let actors = Actors::start(
            claude,
            Err(ipc::DevicesRefused::Within),
            ipc::Serving::default(),
        );
        let mut windows = JoinSet::new();
        let mut last_window = WindowId::default().next();
        windows.spawn(window_over(line, last_window, actors.shared.clone()));
        let mut taking = true;
        while taking || !windows.is_empty() {
            tokio::select! {
                line = more.recv(), if taking => match line {
                    Some(line) => {
                        last_window = last_window.next();
                        windows.spawn(window_over(line, last_window, actors.shared.clone()));
                    }
                    None => taking = false,
                },
                Some(ended) = windows.join_next(), if !windows.is_empty() => {
                    if let Err(error) = ended {
                        tracing::error!(%error, "a window's connection failed");
                    }
                }
            }
        }
        actors.stop().await;
    });
    std::process::ExitCode::SUCCESS
}

/// The daemon's actors, which every window's connection reaches through [`Shared`].
struct Actors {
    shared: Shared,
    /// How many sessions the hub runs; closed as it ends.
    sessions: watch::Receiver<usize>,
    hub_task: tokio::task::JoinHandle<Hub>,
    keeper_task: Option<tokio::task::JoinHandle<()>>,
}

impl Actors {
    /// Starts the hub and the keepers, on the runtime this is called in. `devices` are the
    /// devices' keeper, or why this daemon has none.
    fn start(
        claude: ClaudeHome,
        devices: Result<crate::net::Devices, ipc::DevicesRefused>,
        serving: ipc::Serving,
    ) -> Self {
        let (hub, requests) = mpsc::channel(QUEUE);
        let (running, sessions) = watch::channel(0usize);
        // With no state folder, nothing keeps the changes, and what is sent for them is dropped.
        let (keeper, jobs) = mpsc::channel(QUEUE);
        let keeper_task =
            snapshots::home().map(|home| tokio::spawn(snapshots::keep(home, claude.clone(), jobs)));
        let (catalog, catalog_queries) = mpsc::channel(QUEUE);
        tokio::spawn(files::keep_catalog(catalog_queries));
        let config = match settings::config_file() {
            Ok(file) => Some(file),
            Err(error) => {
                tracing::warn!(%error, "changes to config.toml go unnoticed");
                None
            }
        };
        let hub_task = tokio::spawn(Hub::default().event_loop(
            requests,
            running,
            tokio::runtime::Handle::current(),
            keeper.clone(),
            catalog.clone(),
            config,
        ));
        let (settings_keeper, settings_changes) = mpsc::channel(QUEUE);
        tokio::spawn(files::keep_settings(settings_changes));
        let (defaults_keeper, default_changes) = mpsc::channel(QUEUE);
        tokio::spawn(files::keep_program_defaults(
            claude.clone(),
            default_changes,
        ));
        Self {
            shared: Shared {
                hub,
                keeper,
                settings_keeper,
                defaults_keeper,
                catalog,
                claude,
                devices,
                serving,
            },
            sessions,
            hub_task,
            keeper_task,
        }
    }

    /// Ends the hub, which ends its sessions, and is awaited; then the keeper, once they have
    /// sent it their last turns. The windows' connections, which hold [`Shared`] too, are
    /// gone by now.
    async fn stop(self) {
        let Self {
            shared: Shared { hub, keeper, .. },
            hub_task,
            keeper_task,
            ..
        } = self;
        drop(hub);
        if let Err(error) = hub_task.await {
            tracing::error!(%error, "the hub failed");
        }
        drop(keeper);
        if let Some(Err(error)) = match keeper_task {
            Some(task) => Some(task.await),
            None => None,
        } {
            tracing::error!(%error, "the changes' keeper failed");
        }
    }
}

/// Why the daemon stopped taking windows.
#[derive(Debug, thiserror::Error)]
enum Failed {
    #[error(transparent)]
    Ipc(#[from] ipc::Error),
    #[cfg(any(target_os = "linux", windows))]
    #[error("couldn't serve over Bluetooth as asked: {0}")]
    Bluetooth(#[source] crate::net::bluetooth::Error),
}

/// Takes windows as they connect, until no window and no session is left for [`IDLE`].
async fn serve(
    listener: ipc::Listener,
    options: Options,
    claude: ClaudeHome,
) -> Result<(), Failed> {
    // Offered before wartend tells what it serves, so that a service BlueZ or Windows refuses
    // is never said to be served; wartend ends rather than serve less than it was asked.
    #[cfg(any(target_os = "linux", windows))]
    let bluetooth = match options.bluetooth {
        Some(config) => Some((
            crate::net::bluetooth::offer()
                .await
                .map_err(Failed::Bluetooth)?,
            config,
        )),
        None => None,
    };
    #[cfg(any(target_os = "linux", windows))]
    let lingers = options.network.is_some() || bluetooth.is_some();
    #[cfg(not(any(target_os = "linux", windows)))]
    let lingers = options.network.is_some();
    // Without the devices, no line from elsewhere is let in.
    let devices = match crate::net::state::devices() {
        Ok(path) => Ok(crate::net::Devices::start(path, lingers)),
        Err(error) => {
            tracing::error!(%error, "no folder to keep the devices in: none is served");
            Err(ipc::DevicesRefused::Unkept(ipc::Unkept(error.to_string())))
        }
    };
    let serving = ipc::Serving {
        network: options
            .network
            .as_ref()
            .filter(|_| devices.is_ok())
            .map(|config| config.listen),
        #[cfg(any(target_os = "linux", windows))]
        bluetooth: bluetooth.is_some() && devices.is_ok(),
        #[cfg(not(any(target_os = "linux", windows)))]
        bluetooth: false,
    };
    let (remote_tx, remote_rx) = mpsc::channel(QUEUE);
    let mut remote_active = false;
    if let (Some(config), Ok(devices)) = (options.network, &devices) {
        remote_active = true;
        let access =
            crate::net::Access::new(devices.clone(), config.fingerprint, remote_tx.clone());
        let line = crate::net::router(access);
        let app = match config.page {
            Some(page) => page.merge(line),
            None => line,
        };
        tokio::spawn(async move {
            if let Err(error) = crate::net::serve(config.listen, config.tls, app).await {
                tracing::error!(%error, "the network side failed");
            }
        });
    }
    #[cfg(any(target_os = "linux", windows))]
    if let (Some((offered, config)), Ok(devices)) = (bluetooth, &devices) {
        remote_active = true;
        let access =
            crate::net::Access::new(devices.clone(), config.fingerprint, remote_tx.clone());
        tokio::spawn(offered.serve(config.tls, access));
    }
    drop(remote_tx);
    let mut network = remote_active.then_some(remote_rx);
    let (listener, _lock) = listener.into_tokio()?;
    let actors = Actors::start(claude, devices, serving);
    let shared = actors.shared.clone();
    let mut sessions = actors.sessions.clone();
    let mut windows = JoinSet::new();
    let mut last_window = WindowId::default();
    // One that serves the network or Bluetooth waits for its windows, however long.
    let mut quiet_since = (!lingers).then(Instant::now);
    loop {
        let idle = async {
            match quiet_since {
                Some(since) => tokio::time::sleep_until(since + IDLE).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            accepted = ipc::AsyncChannel::accept(&listener) => match accepted {
                Ok(channel) => {
                    last_window = last_window.next();
                    windows.spawn(window(channel, last_window, shared.clone()));
                    quiet_since = None;
                }
                Err(error) => tracing::warn!(%error, "refused a connection"),
            },
            line = async {
                match network.as_mut() {
                    Some(lines) => lines.recv().await,
                    None => std::future::pending().await,
                }
            } => match line {
                Some(line) => {
                    last_window = last_window.next();
                    windows.spawn(window_over(line, last_window, shared.clone()));
                    quiet_since = None;
                }
                None => {
                    tracing::error!("the network side ended: ending");
                    break;
                }
            },
            Some(ended) = windows.join_next() => {
                if let Err(error) = ended {
                    tracing::error!(%error, "a window's connection failed");
                }
            },
            changed = sessions.changed() => {
                // As a window asked it to shut down, its sessions ended.
                if changed.is_err() {
                    tracing::info!("the hub ended: ending");
                    break;
                }
            },
            () = idle => {
                tracing::info!("no window and no session for a while: ending");
                break;
            },
        }
        let quiet = !lingers && windows.is_empty() && *sessions.borrow() == 0;
        quiet_since = match (quiet, quiet_since) {
            (true, None) => Some(Instant::now()),
            (true, since @ Some(_)) => since,
            (false, _) => None,
        };
    }
    drop(shared);
    actors.stop().await;
    Ok(())
}

/// Hands the changes' keeper a job; with no keeper (no state folder), it is dropped.
async fn keep(keeper: &mpsc::Sender<snapshots::Job>, job: snapshots::Job) {
    if keeper.send(job).await.is_err() {
        tracing::debug!("nothing keeps the changes");
    }
}

/// Tells a window something; a window gone isn't told.
async fn tell(outbox: &mpsc::Sender<FromDaemon>, message: FromDaemon) {
    if outbox.send(message).await.is_err() {
        tracing::debug!("a window gone");
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    use super::acts::create_project;
    use super::admission::{self, Admitted, Offered};
    use super::connection::{Ask, Connection, DevicesAsk, Effect, manage};
    use super::hub::{Order, Step, ToHub};
    use super::pending::Pending;
    use super::pipes::{Input, QUEUED_BYTES, Unqueued};
    use super::session::{Command, Doing, Place, Reporting, Session};
    use super::*;
    use crate::agent;
    use crate::driver::{Decoded, Driver};
    use crate::external::wire;
    use crate::files::Reach;
    use crate::ids::{PromptId, SessionId};
    use crate::ipc::{
        ActFailure, ActId, CreateProjectError, Generation, HostedId, HostedState, Local, LocalAct,
        LocalRead, ProjectName, StartFailure, Stream,
    };
    use crate::provider::{Conversation, FolderConfiguration, Launch, SignInWith};
    use crate::spawn;

    #[test]
    fn a_daemon_within_the_window_greets_each_window_and_ends_with_the_last() {
        let greet = |asks: &mpsc::Sender<ToDaemon>, says: &mut mpsc::Receiver<FromDaemon>| {
            asks.blocking_send(ToDaemon::Hello {
                protocol: ipc::PROTOCOL,
            })
            .expect("sent");
            assert!(matches!(
                says.blocking_recv(),
                Some(FromDaemon::Hello { protocol, .. }) if protocol == ipc::PROTOCOL
            ));
            assert!(matches!(
                says.blocking_recv(),
                Some(FromDaemon::Hosted(hosted)) if hosted.is_empty()
            ));
        };
        let (line, asks, mut says) = Line::pair();
        let (more, lines) = mpsc::channel(1);
        let daemon = std::thread::spawn(move || run_within(line, lines));
        greet(&asks, &mut says);
        let (second, second_asks, mut second_says) = Line::pair();
        more.blocking_send(second).expect("taken");
        greet(&second_asks, &mut second_says);
        drop(more);

        drop(asks);
        while says.blocking_recv().is_some() {}
        assert!(!daemon.is_finished(), "the second window is there still");
        drop(second_asks);
        while second_says.blocking_recv().is_some() {}
        assert_eq!(
            daemon.join().expect("the daemon ran"),
            std::process::ExitCode::SUCCESS
        );
    }

    #[tokio::test]
    async fn a_line_over_the_network_is_greeted_and_told_what_wartend_serves() {
        let serving = ipc::Serving {
            network: Some(std::net::SocketAddr::from(([192, 0, 2, 1], 7878))),
            bluetooth: true,
        };
        let (line, asks, mut says) = Line::pair();
        let (hub, _hub_requests) = mpsc::channel(8);
        let (settings_keeper, _settings_changes) = mpsc::channel(8);
        let (catalog, _catalog_queries) = mpsc::channel(8);
        let (defaults_keeper, _default_changes) = mpsc::channel(8);
        let shared = Shared {
            hub,
            keeper: no_keeper(),
            settings_keeper,
            defaults_keeper,
            catalog,
            claude: ClaudeHome::moved_to(PathBuf::from("/nowhere")),
            devices: Err(ipc::DevicesRefused::Within),
            serving,
        };
        let window = tokio::spawn(window_over(line, WindowId(1), shared));
        asks.send(ToDaemon::Hello {
            protocol: ipc::PROTOCOL,
        })
        .await
        .expect("sent");
        assert!(matches!(
            says.recv().await,
            Some(FromDaemon::Hello { protocol, .. }) if protocol == ipc::PROTOCOL
        ));
        let request = ActId::default().next();
        asks.send(ToDaemon::Read {
            request,
            read: ipc::Read::Serving,
        })
        .await
        .expect("sent");
        assert_eq!(
            says.recv().await,
            Some(FromDaemon::Answer {
                request,
                answer: ipc::Answer::Serving(serving),
            })
        );
        drop(asks);
        window
            .await
            .expect("the window's connection ends with its line");
    }

    fn launch() -> Launch {
        Launch {
            backend: crate::provider::Backend::Claude,
            cwd: PathBuf::from("/tmp"),
            conversation: Conversation::New(
                SessionId::try_from("11111111-2222-4333-8444-555555555555".to_owned())
                    .expect("a session id"),
            ),
            model: None,
            folder_configuration: FolderConfiguration::Read,
            sign_in: crate::provider::SignInWith::Account,
            origin: crate::provider::Origin::User,
            reply_language: None,
        }
    }

    /// A keeper nobody runs: what is sent to it is dropped.
    fn no_keeper() -> mpsc::Sender<snapshots::Job> {
        mpsc::channel(8).0
    }

    fn place() -> Place {
        Place {
            cwd: PathBuf::new(),
            session: launch().conversation.id().clone(),
        }
    }

    fn reporting() -> Reporting {
        Reporting {
            activity: None,
            identified: None,
            keeper: no_keeper(),
        }
    }

    #[test]
    fn a_session_tells_the_keeper_its_turns() {
        let (changed, _summaries) = mpsc::channel(1);
        let place = place();
        let mut doing = Doing::default();
        let decode_event = |line: &str| match Driver::Claude.decode_output(line.to_owned()) {
            Decoded::Event { event, .. } => event,
            other @ (Decoded::UnreadableRequest { .. } | Decoded::Log(_)) => {
                panic!("expected event, got {other:?}")
            }
        };
        let early = decode_event(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t0","name":"Write","input":{"file_path":"/p/early.rs","content":"x"}}]},"parent_tool_use_id":null}"#,
        );
        doing.saw(&early);
        assert!(doing.follow(false, &place, &changed).is_none());
        assert!(matches!(
            doing.follow(true, &place, &changed),
            Some(snapshots::Job::TurnStarted { .. })
        ));
        assert!(doing.follow(true, &place, &changed).is_none());
        let edit = decode_event(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Edit","input":{"file_path":"/p/a.rs","old_string":"a","new_string":"b"}}]},"parent_tool_use_id":null}"#,
        );
        doing.saw(&edit);
        // An ACP agent's edit, as opencode gives one.
        doing.saw(&agent::Event::ToolCall {
            id: crate::ids::ToolUseId::from("c1".to_owned()),
            call: crate::call::AcpCall {
                title: "edit".to_owned(),
                kind: Some(crate::call::AcpKind::Edit),
                locations: vec![PathBuf::from("/p/b.rs")],
                diffs: Vec::new(),
                input: None,
                status: crate::call::AcpStatus::Completed,
                output: None,
            },
            parent_tool_use_id: None,
        });
        let Some(snapshots::Job::TurnEnded { touched, .. }) = doing.follow(false, &place, &changed)
        else {
            panic!("the turn ends");
        };
        assert_eq!(
            touched,
            BTreeSet::from([PathBuf::from("/p/a.rs"), PathBuf::from("/p/b.rs")])
        );
        assert_eq!(doing, Doing::BetweenTurns);
    }

    #[test]
    fn a_session_named_anew_moves_its_changes_once() {
        let mut place = place();
        let first = place.session.clone();
        let init = |session: &str| {
            let line = format!(
                r#"{{"type":"system","subtype":"init","session_id":"{session}","model":"big-pickle","permissionMode":"default","cwd":"/p"}}"#
            );
            match Driver::Claude.decode_output(line) {
                Decoded::Event { event, .. } => event,
                other @ (Decoded::UnreadableRequest { .. } | Decoded::Log(_)) => {
                    panic!("expected event, got {other:?}")
                }
            }
        };
        assert!(place.saw(&init(first.as_str())).is_none());
        let agents = "66666666-7777-4888-9999-aaaaaaaaaaaa";
        let Some(snapshots::Job::Renamed { from, to }) = place.saw(&init(agents)) else {
            panic!("the changes move");
        };
        assert_eq!((from, to.as_str()), (first, agents));
        assert_eq!(place.session, to);
        assert!(place.saw(&init(agents)).is_none());
    }

    fn piece(key: Generation, text: &str, last: bool) -> ToDaemon {
        ToDaemon::Command {
            key,
            text: text.to_owned(),
            last,
        }
    }

    #[test]
    fn a_connection_works_out_what_requests_come_to() {
        let key = Generation::default().next();
        let unused_key = key.next();
        let mut connection = Connection::new(WindowId(1), Reach::Everything);
        let mut handle = |request| Connection::handle(&mut connection, taken_here(request));
        assert_eq!(
            handle(ToDaemon::Start {
                key,
                launch: launch()
            }),
            vec![Effect::Hub(Ask::Start {
                key,
                launch: launch()
            })]
        );
        assert_eq!(
            handle(ToDaemon::Attach {
                key,
                hosted: HostedId::default().next()
            }),
            vec![Effect::Refuse {
                key,
                failure: StartFailure::KeyInUse
            }]
        );
        assert!(handle(piece(key, "{\"a\":", false)).is_empty());
        assert_eq!(
            handle(piece(key, "1}", true)),
            vec![Effect::Hub(Ask::Line {
                key,
                line: "{\"a\":1}".to_owned()
            })]
        );
        assert!(
            handle(piece(unused_key, "x", true)).is_empty(),
            "no key, no line"
        );
        assert_eq!(
            handle(ToDaemon::Detach { key }),
            vec![Effect::Hub(Ask::Detach { key })]
        );
        assert!(handle(ToDaemon::End { key }).is_empty(), "let go once");
        let hosted = HostedId::default().next();
        assert_eq!(
            handle(ToDaemon::EndHosted { hosted }),
            vec![Effect::Hub(Ask::EndHosted { hosted })],
            "any session, shown here or not"
        );
        let request = crate::ipc::ActId::default().next();
        assert_eq!(
            handle(ToDaemon::Spawn {
                request,
                launch: launch(),
                prompt: Some("hi".to_owned()),
            }),
            vec![Effect::Hub(Ask::Spawn {
                request,
                launch: launch(),
                prompt: Some("hi".to_owned()),
            })]
        );
    }

    #[test]
    fn the_hub_deletes_only_a_session_it_doesnt_host() {
        let (window, other_window) = (WindowId(1), WindowId(2));
        let mut hub = Hub::default();
        drop(hub.handle(
            window,
            Ask::Start {
                key: Generation::default().next(),
                launch: launch(),
            },
        ));
        let request = ActId::default().next();
        let hosted = launch().conversation.id().clone();
        assert!(
            matches!(
                hub.handle(
                    other_window,
                    Ask::DeleteSession {
                        request,
                        backend: crate::provider::Backend::Agy,
                        session: hosted,
                    },
                )
                .as_slice(),
                [Step::Answer(FromDaemon::Done {
                    result: Err(ActFailure::DeleteSession(_)),
                    ..
                })]
            ),
            "a hosted session is refused, whichever window asks"
        );
        let saved = SessionId::new_random();
        assert_eq!(
            hub.handle(
                other_window,
                Ask::DeleteSession {
                    request,
                    backend: crate::provider::Backend::Agy,
                    session: saved.clone(),
                },
            ),
            vec![Step::Delete {
                request,
                backend: crate::provider::Backend::Agy,
                session: saved,
            }]
        );
    }

    #[test]
    fn the_hub_keeps_sessions_past_their_window() {
        let (first_window, second_window) = (WindowId(1), WindowId(2));
        let first_key = Generation::default().next();
        let second_key = first_key.next();
        let mut hub = Hub::default();
        for window in [first_window, second_window] {
            hub.reaches.insert(window, Reach::Everything);
        }
        let started = hub.handle(
            first_window,
            Ask::Start {
                key: first_key,
                launch: launch(),
            },
        );
        let Some(&Step::Start { id: hosted, .. }) = started.first() else {
            panic!("no session started: {started:?}");
        };
        // Listed under the id it was started with, before it has a transcript, so the record
        // Claude Code writes for the same process is known as this one.
        assert_eq!(
            hub.list_for(first_window)
                .first()
                .map(|listed| &listed.session),
            Some(launch().conversation.id())
        );
        assert_eq!(hub.shown_as(first_window, first_key), Some(hosted));
        assert_eq!(
            hub.handle(
                first_window,
                Ask::Wake {
                    key: first_key,
                    wake: None
                }
            ),
            vec![Step::Tell {
                id: hosted,
                command: Order::Wake(None)
            }],
            "a wake goes to the session the window shows"
        );
        assert_eq!(
            hub.handle(
                second_window,
                Ask::Wake {
                    key: second_key,
                    wake: None
                }
            ),
            Vec::new(),
            "not to one it doesn't"
        );
        assert_eq!(
            hub.handle(
                second_window,
                Ask::Attach {
                    key: second_key,
                    hosted
                }
            ),
            vec![Step::Answer(FromDaemon::Failed {
                key: second_key,
                failure: StartFailure::NotHosted
            })],
            "shown in the first window"
        );
        assert_eq!(
            hub.left(first_window),
            vec![
                Step::Tell {
                    id: hosted,
                    command: Order::Detach
                },
                Step::Changed
            ]
        );
        assert!(
            hub.list_for(second_window)
                .iter()
                .all(|listed| !listed.attached)
        );
        assert!(
            hub.handle(
                second_window,
                Ask::EndHosted {
                    hosted: hosted.next()
                }
            )
            .is_empty(),
            "no such session"
        );
        assert_eq!(
            hub.handle(second_window, Ask::EndHosted { hosted }),
            vec![Step::Tell {
                id: hosted,
                command: Order::End
            }],
            "a session shown nowhere ends from any window"
        );
        assert_eq!(
            hub.handle(
                second_window,
                Ask::Attach {
                    key: second_key,
                    hosted
                }
            ),
            vec![
                Step::Tell {
                    id: hosted,
                    command: Order::Attach { key: second_key }
                },
                Step::Changed
            ]
        );
        let session = SessionId::try_from("ee79c043-bfa7-44c0-82b6-509839a05c22".to_owned())
            .expect("a session id");
        assert_eq!(
            hub.handle(
                second_window,
                Ask::Identify {
                    key: second_key,
                    session: session.clone()
                }
            ),
            vec![Step::Changed]
        );
        assert_eq!(
            hub.list_for(second_window)
                .first()
                .map(|listed| listed.session.clone()),
            Some(session)
        );
        assert_eq!(
            hub.handle(second_window, Ask::End { key: second_key }),
            vec![Step::Tell {
                id: hosted,
                command: Order::End
            }]
        );
        assert_eq!(hub.ended(hosted), vec![Step::Changed]);
        assert!(hub.list_for(second_window).is_empty());
    }

    #[test]
    fn the_hub_lists_each_sessions_sign_in() {
        let window = WindowId(1);
        let first_key = Generation::default().next();
        let second_key = first_key.next();
        let mut hub = Hub::default();
        hub.reaches.insert(window, Reach::Everything);
        hub.handle(
            window,
            Ask::Start {
                key: first_key,
                launch: launch(),
            },
        );
        hub.handle(
            window,
            Ask::Start {
                key: second_key,
                launch: Launch {
                    sign_in: SignInWith::ApiKey,
                    ..launch()
                },
            },
        );
        let sign_ins: Vec<SignInWith> = hub
            .list_for(window)
            .iter()
            .map(|listed| listed.sign_in)
            .collect();
        assert_eq!(sign_ins, [SignInWith::Account, SignInWith::ApiKey]);
    }

    #[test]
    fn a_device_hears_and_drives_only_the_hosted_sessions_in_its_reach() {
        let (here, device, stranger) = (WindowId(1), WindowId(2), WindowId(3));
        let mut hub = Hub::default();
        hub.reaches.insert(here, Reach::Everything);
        hub.reaches.insert(
            device,
            Reach::Projects(BTreeSet::from([PathBuf::from("/work/app")])),
        );
        let mut start = |key, cwd: &str| {
            let started = hub.handle(
                here,
                Ask::Start {
                    key,
                    launch: Launch {
                        cwd: PathBuf::from(cwd),
                        ..launch()
                    },
                },
            );
            let Some(&Step::Start { id, .. }) = started.first() else {
                panic!("no session started: {started:?}");
            };
            id
        };
        let first_key = Generation::default().next();
        let offered = start(first_key, "/work/app");
        let unoffered = start(first_key.next(), "/private/notes");
        drop(hub.left(here));
        let listed = |hub: &Hub, window| -> Vec<HostedId> {
            hub.list_for(window)
                .iter()
                .map(|hosted| hosted.id)
                .collect()
        };
        assert_eq!(listed(&hub, here), [offered, unoffered]);
        assert_eq!(listed(&hub, device), [offered]);
        assert_eq!(
            listed(&hub, stranger),
            [],
            "a window not joined reaches none"
        );

        let key = first_key.next().next();
        let request_id = crate::ids::RequestId::try_from("req-1".to_owned()).expect("an id");
        let answer = |hosted| Ask::AnswerHosted {
            hosted,
            request_id: request_id.clone(),
            digest: "0".repeat(64).parse().expect("a digest"),
            decision: crate::ipc::ApprovalDecision::AllowOnce,
        };
        assert!(hub.handle(device, answer(unoffered)).is_empty());
        assert!(
            hub.handle(device, Ask::EndHosted { hosted: unoffered })
                .is_empty()
        );
        assert_eq!(
            hub.handle(
                device,
                Ask::PeekHosted {
                    request: ActId::default(),
                    hosted: unoffered
                }
            ),
            vec![Step::Answer(FromDaemon::HostedPeek {
                request: ActId::default(),
                hosted: unoffered,
                steps: Vec::new(),
            })]
        );
        assert_eq!(
            hub.handle(
                device,
                Ask::Attach {
                    key,
                    hosted: unoffered
                }
            ),
            vec![Step::Answer(FromDaemon::Failed {
                key,
                failure: StartFailure::NotHosted
            })]
        );

        assert_eq!(hub.handle(device, answer(offered)).len(), 1);
        assert_eq!(
            hub.handle(
                device,
                Ask::Attach {
                    key,
                    hosted: offered
                }
            ),
            vec![
                Step::Tell {
                    id: offered,
                    command: Order::Attach { key }
                },
                Step::Changed
            ]
        );
        assert_eq!(
            hub.handle(here, Ask::EndHosted { hosted: unoffered }),
            vec![Step::Tell {
                id: unoffered,
                command: Order::End
            }],
            "a window on this machine reaches every session"
        );
    }

    fn claude_saw(pending: &mut Pending, line: &str) -> String {
        claude_saw_in(pending, line, Path::new("/code/beep"))
    }

    fn claude_saw_in(pending: &mut Pending, line: &str, cwd: &Path) -> String {
        match Driver::Claude.decode_output(line.to_owned()) {
            Decoded::Event { event, wire_line } => {
                pending.saw(
                    HostedId::default(),
                    &event,
                    &wire_line,
                    cwd,
                    crate::provider::Backend::Claude,
                );
                wire_line
            }
            Decoded::Log(raw) => raw,
            Decoded::UnreadableRequest { .. } => panic!("unexpected unreadable request"),
        }
    }

    fn prompt_command(text: &str) -> agent::Command {
        agent::Command::Prompt {
            id: PromptId::new_random(),
            shell: Vec::new(),
            images: Vec::new(),
            text: text.to_owned(),
        }
    }

    #[test]
    fn the_latest_init_is_told_first() {
        let mut pending = Pending::default();
        let first = r#"{"type":"system","subtype":"init","session_id":"11111111-2222-4333-8444-555555555555","model":"m1","permissionMode":"default","cwd":"/code"}"#;
        let later = r#"{"type":"system","subtype":"init","session_id":"11111111-2222-4333-8444-555555555555","model":"m2","permissionMode":"default","cwd":"/code"}"#;
        let asked = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{}}}"#;
        claude_saw(&mut pending, first);
        let asked_wire = claude_saw(&mut pending, asked);
        let later_wire = claude_saw(&mut pending, later);
        claude_saw(
            &mut pending,
            r#"{"type":"system","subtype":"status","status":"requesting"}"#,
        );
        assert_eq!(
            pending.lines().cloned().collect::<Vec<_>>(),
            vec![later_wire, asked_wire]
        );
    }

    #[test]
    fn the_latest_background_tasks_are_told_after_the_init() {
        let mut pending = Pending::default();
        let init = r#"{"type":"system","subtype":"init","session_id":"11111111-2222-4333-8444-555555555555","model":"m","permissionMode":"default","cwd":"/code"}"#;
        let two = r#"{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"t1","task_type":"local_agent","description":"a"},{"task_id":"t2","task_type":"local_bash","description":"b"}]}"#;
        let one = r#"{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"t2","task_type":"local_bash","description":"b"}]}"#;
        let none = r#"{"type":"system","subtype":"background_tasks_changed","tasks":[]}"#;
        let asked = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{}}}"#;
        claude_saw(&mut pending, two);
        let init_wire = claude_saw(&mut pending, init);
        let asked_wire = claude_saw(&mut pending, asked);
        let one_wire = claude_saw(&mut pending, one);
        assert_eq!(
            pending.lines().cloned().collect::<Vec<_>>(),
            vec![init_wire.clone(), one_wire, asked_wire.clone()]
        );
        let none_wire = claude_saw(&mut pending, none);
        assert_eq!(
            pending.lines().cloned().collect::<Vec<_>>(),
            vec![init_wire, none_wire, asked_wire]
        );
    }

    #[test]
    fn open_tasks_are_told_until_they_end() {
        let mut pending = Pending::default();
        let init = r#"{"type":"system","subtype":"init","session_id":"11111111-2222-4333-8444-555555555555","model":"m","permissionMode":"default","cwd":"/code"}"#;
        let list = r#"{"type":"system","subtype":"background_tasks_changed","tasks":[]}"#;
        let started = |id: &str| {
            format!(
                r#"{{"type":"system","subtype":"task_started","task_id":"{id}","is_backgrounded":false,"task_type":"local_agent","description":"d"}}"#
            )
        };
        let (agent, other) = (started("a1"), started("a2"));
        let moved = r#"{"type":"system","subtype":"task_updated","task_id":"a1","patch":{"is_backgrounded":true}}"#;
        let ended = r#"{"type":"system","subtype":"task_notification","task_id":"a2","status":"completed"}"#;
        let asked = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{}}}"#;
        let init_wire = claude_saw(&mut pending, init);
        let list_wire = claude_saw(&mut pending, list);
        let agent_wire = claude_saw(&mut pending, &agent);
        let other_wire = claude_saw(&mut pending, &other);
        let asked_wire = claude_saw(&mut pending, asked);
        let moved_wire = claude_saw(&mut pending, moved);
        assert_eq!(
            pending.lines().cloned().collect::<Vec<_>>(),
            vec![
                init_wire.clone(),
                list_wire.clone(),
                agent_wire.clone(),
                moved_wire.clone(),
                other_wire,
                asked_wire.clone(),
            ]
        );
        claude_saw(&mut pending, ended);
        assert_eq!(
            pending.lines().cloned().collect::<Vec<_>>(),
            vec![
                init_wire.clone(),
                list_wire.clone(),
                agent_wire,
                moved_wire,
                asked_wire.clone(),
            ]
        );
        claude_saw(
            &mut pending,
            r#"{"type":"result","subtype":"success","is_error":false}"#,
        );
        assert_eq!(
            pending.lines().cloned().collect::<Vec<_>>(),
            vec![init_wire, list_wire, asked_wire]
        );
    }

    #[test]
    fn a_tasks_latest_progress_is_told_until_it_ends() {
        let mut pending = Pending::default();
        let progress = |tokens: u32| {
            format!(
                r#"{{"type":"system","subtype":"task_progress","task_id":"a1","description":"d","usage":{{"total_tokens":{tokens},"tool_uses":1,"duration_ms":5}}}}"#
            )
        };
        let (early, late) = (progress(10), progress(20));
        claude_saw(&mut pending, &early);
        let late_wire = claude_saw(&mut pending, &late);
        claude_saw(
            &mut pending,
            r#"{"type":"result","subtype":"success","is_error":false}"#,
        );
        assert_eq!(
            pending.lines().cloned().collect::<Vec<_>>(),
            vec![late_wire]
        );
        claude_saw(
            &mut pending,
            r#"{"type":"system","subtype":"task_notification","task_id":"a1","status":"completed"}"#,
        );
        assert_eq!(pending.lines().count(), 0);
    }

    #[test]
    fn a_prompt_folded_into_a_turn_leaves_the_session_idle_after_it() {
        let mut pending = Pending::default();
        let prompt = |id| agent::Command::Prompt {
            id,
            shell: Vec::new(),
            images: Vec::new(),
            text: "Run the tests".to_owned(),
        };
        let (first_id, folded_id) = (PromptId::new_random(), PromptId::new_random());
        let (first, folded) = (prompt(first_id), prompt(folded_id));
        let lifecycle = |id: PromptId, state: &str| {
            format!(
                r#"{{"type":"command_lifecycle","command_uuid":"{id}","state":"{state}","uuid":"u"}}"#
            )
        };
        pending.sent(&first);
        claude_saw(&mut pending, &lifecycle(first_id, "queued"));
        claude_saw(&mut pending, &lifecycle(first_id, "started"));
        pending.sent(&folded);
        // As Claude Code 2.1.329 tells it: one result for both.
        claude_saw(&mut pending, &lifecycle(folded_id, "queued"));
        claude_saw(&mut pending, &lifecycle(folded_id, "started"));
        claude_saw(&mut pending, &lifecycle(folded_id, "completed"));
        claude_saw(
            &mut pending,
            r#"{"type":"result","subtype":"success","is_error":false}"#,
        );
        claude_saw(&mut pending, &lifecycle(first_id, "completed"));
        assert!(!pending.in_turn());
        assert_eq!(pending.state(), HostedState::Idle);
    }

    #[test]
    fn turns_under_way_are_counted_for_a_window_attaching() {
        let mut pending = Pending::default();
        let prompt = prompt_command("Hi");
        let result = r#"{"type":"result","subtype":"success","is_error":false}"#;
        pending.sent(&prompt);
        pending.sent(&prompt);
        pending.sent(&agent::Command::Shell {
            command: "ls".to_owned(),
        });
        pending.sent(&agent::Command::ControlRequest {
            request_id: crate::ids::RequestId::try_from("gui_1".to_owned()).expect("request id"),
            request: wire::ControlRequest::Interrupt,
        });
        claude_saw(
            &mut pending,
            r#"{"type":"user","message":{"role":"user","content":"<bash-input>ls</bash-input>"},"isReplay":true}"#,
        );
        assert_eq!(pending.turns.count(), 2);
        claude_saw(&mut pending, result);
        assert_eq!(pending.turns.count(), 1);
        claude_saw(&mut pending, result);
        claude_saw(&mut pending, result);
        assert_eq!(pending.turns.count(), 0, "never below none");
    }

    #[test]
    fn what_was_asked_and_not_answered_is_kept() {
        let mut pending = Pending::default();
        let asked = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{}}}"#;
        let asked_wire = claude_saw(&mut pending, asked);
        claude_saw(
            &mut pending,
            r#"{"type":"control_request","request_id":"r2","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{}}}"#,
        );
        claude_saw(
            &mut pending,
            r#"{"type":"control_cancel_request","request_id":"r2"}"#,
        );
        claude_saw(&mut pending, "not json");
        assert_eq!(
            pending.lines().cloned().collect::<Vec<_>>(),
            vec![asked_wire]
        );
        pending.sent(&agent::Command::ControlResponse {
            response: wire::Reply::Success {
                request_id: crate::ids::RequestId::try_from("r1".to_owned()).expect("request id"),
                response: wire::PermissionResult::Deny {
                    message: String::new(),
                    interrupt: false,
                },
            },
        });
        assert_eq!(pending.lines().count(), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_window_joining_hears_the_list_first() {
        let (hub, requests) = mpsc::channel(8);
        let (running, _sessions) = watch::channel(0usize);
        let hub_task = tokio::spawn(Hub::default().event_loop(
            requests,
            running,
            tokio::runtime::Handle::current(),
            no_keeper(),
            mpsc::channel(8).0,
            None,
        ));
        let (outbox, mut told) = mpsc::channel(8);
        hub.send(ToHub::Joined {
            window: WindowId(1),
            outbox,
            reach: Reach::Everything,
        })
        .await
        .expect("the hub listens");
        assert_eq!(told.recv().await, Some(FromDaemon::Hosted(Vec::new())));
        drop(hub);
        hub_task.await.expect("the hub ends");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_shutdown_tells_every_window_and_ends_the_hub() {
        let (hub, requests) = mpsc::channel(8);
        let (running, mut sessions) = watch::channel(0usize);
        let hub_task = tokio::spawn(Hub::default().event_loop(
            requests,
            running,
            tokio::runtime::Handle::current(),
            no_keeper(),
            mpsc::channel(8).0,
            None,
        ));
        let mut heard = Vec::new();
        for window in [WindowId(1), WindowId(2)] {
            let (outbox, mut told) = mpsc::channel(8);
            hub.send(ToHub::Joined {
                window,
                outbox: outbox.clone(),
                reach: Reach::Everything,
            })
            .await
            .expect("the hub listens");
            assert_eq!(told.recv().await, Some(FromDaemon::Hosted(Vec::new())));
            heard.push((outbox, told));
        }
        let asking = heard
            .first()
            .map(|(outbox, _)| outbox.clone())
            .expect("a window");
        hub.send(ToHub::Asked {
            window: WindowId(1),
            ask: Ask::ShutDown,
            outbox: asking,
        })
        .await
        .expect("the hub listens");
        for (_, told) in &mut heard {
            assert_eq!(told.recv().await, Some(FromDaemon::ShuttingDown));
        }
        hub_task.await.expect("the hub ends of itself");
        // The last count it sent comes first, then its end, which `serve` stops on.
        while sessions.changed().await.is_ok() {}
        drop(hub);
    }

    fn taken_here(request: ToDaemon) -> Admitted {
        admission::admit(request, &Offered::Everything).expect("a window here is refused nothing")
    }

    #[test]
    fn a_window_asks_the_hub_to_shut_down() {
        let mut here = Connection::new(WindowId(1), Reach::Everything);
        assert_eq!(
            here.handle(taken_here(ToDaemon::Local(Local::ShutDown))),
            [Effect::Hub(Ask::ShutDown)]
        );
    }

    #[test]
    fn a_window_on_this_machine_manages_the_devices() {
        let request = ActId::default();
        let device = ipc::DeviceId::default().next();
        let asked = |ask| {
            ToDaemon::Local(match ask {
                DevicesAsk::List => Local::Read {
                    request,
                    read: LocalRead::Devices,
                },
                DevicesAsk::Invite => Local::Act {
                    request,
                    act: LocalAct::Invite,
                },
                DevicesAsk::Forget(device) => Local::Act {
                    request,
                    act: LocalAct::ForgetDevice(device),
                },
            })
        };
        for ask in [
            DevicesAsk::List,
            DevicesAsk::Invite,
            DevicesAsk::Forget(device),
        ] {
            let mut here = Connection::new(WindowId(1), Reach::Everything);
            assert_eq!(
                here.handle(taken_here(asked(ask))),
                [Effect::Devices { request, ask }]
            );
        }
    }

    #[tokio::test]
    async fn a_window_is_told_why_no_device_joins() {
        let (outbox, mut told) = mpsc::channel(4);
        manage(
            Err(ipc::DevicesRefused::Within),
            ActId::default(),
            DevicesAsk::Invite,
            outbox,
        )
        .await;
        assert_eq!(
            told.recv().await,
            Some(FromDaemon::Invited {
                request: ActId::default(),
                result: Err(ipc::DevicesRefused::Within),
            })
        );
    }

    #[test]
    fn a_session_ends_a_grace_after_its_input_closed_or_long_alone() {
        let mut session = Session::new(HostedId::default().next());
        assert_eq!(session.kill_at(), None);
        assert_eq!(
            session.quiet_end_at(),
            None,
            "shown, it is never ended for quiet"
        );
        let now = Instant::now();
        session.alone_since = Some(now);
        session.active = now;
        assert_eq!(session.quiet_end_at(), Some(now + QUIET));
        session.input_closed(now);
        assert_eq!(session.kill_at(), Some(now + GRACE));
        session.input_closed(now + GRACE);
        assert_eq!(
            session.kill_at(),
            Some(now + GRACE),
            "the first close counts"
        );
    }

    fn wake(at: std::time::SystemTime) -> ipc::Wake {
        ipc::Wake {
            at,
            line: prompt(PromptId::new_random()),
            why: ipc::WakeReason::UsageLimit,
        }
    }

    fn prompt(id: PromptId) -> String {
        agent::Command::Prompt {
            id,
            shell: Vec::new(),
            images: Vec::new(),
            text: "Go on".to_owned(),
        }
        .encode()
        .expect("encodes")
    }

    #[test]
    fn a_session_waits_for_its_wake_by_the_wall_clock() {
        let mut session = Session::new(HostedId::default().next());
        let now = Instant::now();
        let wall = std::time::SystemTime::now();
        session.alone_since = Some(now);
        session.active = now;
        let at = wall + Duration::from_secs(5 * 60 * 60);
        let set = wake(at);
        session.wake = Some(set.clone());
        assert_eq!(session.quiet_end_at(), None, "kept running for its wake");
        assert_eq!(session.next_deadline(now, wall), Some(now + WAKE_CHECK));
        let soon = at - Duration::from_secs(10);
        assert_eq!(
            session.next_deadline(now, soon),
            Some(now + Duration::from_secs(10))
        );
        assert_eq!(session.take_due_wake(soon), None, "not yet");
        // The machine slept past it: due at once.
        let woken = at + Duration::from_secs(3 * 60 * 60);
        assert_eq!(session.next_deadline(now, woken), Some(now));
        assert_eq!(session.take_due_wake(woken), Some(set.clone()));
        assert_eq!(session.wake, None, "a wake comes once");
        assert_eq!(session.quiet_end_at(), Some(now + QUIET));
        session.wake = Some(set);
        session.input_closed(now);
        assert_eq!(session.next_deadline(now, woken), Some(now + GRACE));
        assert_eq!(
            session.take_due_wake(woken),
            None,
            "an ending session isn't woken"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_wake_prompts_a_session_no_window_shows() {
        let (orders, commands) = mpsc::channel(8);
        let (outbox, mut answers) = mpsc::channel(32);
        let key = Generation::default().next();
        orders
            .send(Command::Wake(Some(wake(std::time::SystemTime::now()))))
            .await
            .expect("queued");
        let later = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            orders
                .send(Command::Attach { key, outbox })
                .await
                .expect("queued");
        });
        let session = Session::new(HostedId::default().next())
            .event_loop(place(), echoing(), commands, None, None, reporting())
            .await;
        later.await.expect("the attaching task");
        assert_eq!(session.lines_in, 1, "the wake's prompt was written");
        assert_eq!(session.wake, None);
        let told = std::iter::from_fn(|| answers.try_recv().ok()).collect::<Vec<_>>();
        assert!(
            matches!(told.first(), Some(FromDaemon::Started { key: started, turns, .. })
                if *started == key && turns.count() == 1),
            "{told:?}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_window_hears_of_its_sessions_wake() {
        let (orders, commands) = mpsc::channel(8);
        let (outbox, mut answers) = mpsc::channel(32);
        let key = Generation::default().next();
        let later = std::time::SystemTime::now() + Duration::from_secs(60 * 60);
        let due = wake(std::time::SystemTime::now());
        let Ok(agent::Command::Prompt { id: woken, .. }) = serde_json::from_str(&due.line) else {
            panic!("a wake's line is a prompt");
        };
        orders
            .send(Command::Wake(Some(wake(later))))
            .await
            .expect("queued");
        orders
            .send(Command::Attach { key, outbox })
            .await
            .expect("queued");
        orders.send(Command::Wake(Some(due))).await.expect("queued");
        let rest = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            orders
                .send(Command::Wake(Some(wake(later))))
                .await
                .expect("queued");
            orders
                .send(Command::Line(prompt(PromptId::new_random())))
                .await
                .expect("queued");
        });
        let session = Session::new(HostedId::default().next())
            .event_loop(place(), echoing(), commands, None, None, reporting())
            .await;
        rest.await.expect("the ordering task");
        assert_eq!(session.lines_in, 2);
        assert_eq!(session.wake, None, "the prompt took the wake's place");
        let told = std::iter::from_fn(|| answers.try_recv().ok()).collect::<Vec<_>>();
        assert!(told.iter().any(|answer| matches!(
            answer,
            FromDaemon::Waking { key: shown, at, why: ipc::WakeReason::UsageLimit }
                if *shown == key && *at == later
        )));
        assert!(told.iter().any(|answer| matches!(
            answer,
            FromDaemon::Woke { key: shown, why: ipc::WakeReason::UsageLimit, prompt }
                if *shown == key && *prompt == woken
        )));
    }

    /// A program that copies stdin to stdout until stdin closes.
    #[cfg(unix)]
    fn echoing() -> spawn::Spawned {
        running(tokio::process::Command::new("cat"))
    }

    /// A program that copies stdin to stdout until stdin closes.
    #[cfg(windows)]
    fn echoing() -> spawn::Spawned {
        let mut command = tokio::process::Command::new("cmd");
        command.args(["/d", "/c", "more"]);
        running(command)
    }

    fn running(mut command: tokio::process::Command) -> spawn::Spawned {
        command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        spawn::Spawned {
            child: command.spawn().expect("the program runs"),
            cwd: std::env::temp_dir(),
        }
    }

    /// A program that prints `line` and ends.
    #[cfg(unix)]
    fn printing(line: &str) -> spawn::Spawned {
        let mut command = tokio::process::Command::new("printf");
        command.args(["%s\\n", line]);
        running(command)
    }

    /// A program that prints `line` and ends. `cmd`'s `echo` prints the rest of its line as it
    /// is, so the line goes unquoted.
    #[cfg(windows)]
    fn printing(line: &str) -> spawn::Spawned {
        let mut command = tokio::process::Command::new("cmd");
        command.raw_arg(format!("/d /c echo {line}"));
        running(command)
    }

    /// A program that prints `line`, then reads a line of its input and ends.
    #[cfg(unix)]
    fn printing_then_reading(line: &str) -> spawn::Spawned {
        let mut command = tokio::process::Command::new("sh");
        command.args([
            "-c",
            "printf '%s\\n' \"$1\"; head -n1 >/dev/null",
            "_",
            line,
        ]);
        running(command)
    }

    /// A program that prints `line`, then reads a line of its input and ends.
    #[cfg(windows)]
    fn printing_then_reading(line: &str) -> spawn::Spawned {
        let mut command = tokio::process::Command::new("cmd");
        command.raw_arg(format!("/d /c echo {line}& set /p read="));
        running(command)
    }

    /// A program that runs for 30 s and reads nothing of its input.
    #[cfg(unix)]
    fn sleeping() -> spawn::Spawned {
        let mut command = tokio::process::Command::new("sleep");
        command.arg("30");
        running(command)
    }

    /// A program that runs for 30 s and reads nothing of its input.
    #[cfg(windows)]
    fn sleeping() -> spawn::Spawned {
        let mut command = tokio::process::Command::new("powershell");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep 30",
        ]);
        running(command)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_session_tells_the_keeper_the_name_its_program_gives() {
        let first = place().session;
        let agents = "66666666-7777-4888-9999-aaaaaaaaaaaa";
        let init = format!(
            r#"{{"type":"system","subtype":"init","session_id":"{agents}","model":"big-pickle","permissionMode":"default","cwd":"/p"}}"#
        );
        let (_orders, commands) = mpsc::channel(8);
        let (keeper, mut jobs) = mpsc::channel(8);
        let (identified_tx, mut identified_rx) = mpsc::unbounded_channel();
        let reporting = Reporting {
            activity: None,
            identified: Some(identified_tx),
            keeper,
        };
        Session::new(HostedId::default().next())
            .event_loop(place(), printing(&init), commands, None, None, reporting)
            .await;
        let Ok(snapshots::Job::Renamed { from, to }) = jobs.try_recv() else {
            panic!("the keeper hears the agent's id");
        };
        assert_eq!((from, to.as_str()), (first, agents));
        assert!(matches!(
            identified_rx.try_recv(),
            Ok((_, id)) if id.as_str() == agents
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_detached_acp_spawn_answers_with_the_agents_renamed_session() {
        let agents = "66666666-7777-4888-9999-aaaaaaaaaaaa";
        let init = format!(
            r#"{{"System":{{"subtype":"init","session_id":"{agents}","model":"big-pickle","permissionMode":"default","cwd":"/tmp"}}}}"#
        );
        let (_orders, commands) = mpsc::channel(8);
        let (outbox, mut answers) = mpsc::channel(8);
        let request = crate::ipc::ActId::default().next();
        let hosted = HostedId::default().next();
        let place = Place {
            cwd: PathBuf::from("/tmp"),
            session: launch().conversation.id().clone(),
        };
        Session::with_backend(hosted, crate::provider::Backend::Agy)
            .event_loop(
                place,
                printing(&init),
                commands,
                None,
                Some(super::session::SpawnReply {
                    request,
                    outbox,
                    prompt: None,
                    parent: None,
                }),
                reporting(),
            )
            .await;
        let expected_id = SessionId::try_from(agents.to_owned()).expect("a session id");
        let expected_name =
            crate::sessions::MessagingName::of(&expected_id, Path::new("/tmp")).to_string();
        assert_eq!(
            answers.try_recv().ok(),
            Some(FromDaemon::Spawned {
                request,
                result: Ok(crate::ipc::SpawnedSession {
                    hosted,
                    session: expected_id,
                    name: expected_name,
                }),
            })
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_session_asks_again_what_a_window_missed() {
        let (orders, commands) = mpsc::channel(8);
        let (outbox, mut answers) = mpsc::channel(32);
        let asked = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{}}}"#;
        let expected = match Driver::Claude.decode_output(asked.to_owned()) {
            Decoded::Event { wire_line, .. } => wire_line,
            other @ (Decoded::UnreadableRequest { .. } | Decoded::Log(_)) => {
                panic!("expected event, got {other:?}")
            }
        };
        let key = Generation::default().next();
        let bye = agent::Command::Shell {
            command: "bye".to_owned(),
        }
        .encode()
        .expect("encodes");
        let process = printing_then_reading(asked);
        let attach = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            orders
                .send(Command::Attach { key, outbox })
                .await
                .expect("queued");
            orders.send(Command::Line(bye)).await.expect("queued");
        });
        let session = Session::new(HostedId::default().next())
            .event_loop(place(), process, commands, None, None, reporting())
            .await;
        attach.await.expect("the attaching task");
        assert_eq!(session.lines_in, 1);
        let mut told = Vec::new();
        while let Some(answer) = answers.recv().await {
            told.push(answer);
        }
        assert!(
            matches!(told.first(), Some(FromDaemon::Started { key: started, .. }) if *started == key)
        );
        assert!(told.iter().any(|answer| matches!(
            answer,
            FromDaemon::Output { key: shown, stream: Stream::Out, text, last: true }
                if *shown == key && text == &expected
        )));
        assert!(matches!(
            told.last(),
            Some(FromDaemon::Ended { key: ended, code: Some(0) }) if *ended == key
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_session_not_reading_its_input_goes_on() {
        let (orders, commands) = mpsc::channel(8);
        let (outbox, mut answers) = mpsc::channel(QUEUE);
        let key = Generation::default().next();
        let place = place();
        let session = tokio::spawn(async move {
            Session::new(HostedId::default().next())
                .event_loop(place, sleeping(), commands, None, None, reporting())
                .await
        });
        // More than a pipe holds: its writing waits on the process for good.
        let unread = agent::Command::Shell {
            command: "x".repeat(4 * 1024 * 1024),
        }
        .encode()
        .expect("encodes");
        orders.send(Command::Line(unread)).await.expect("queued");
        orders
            .send(Command::Attach { key, outbox })
            .await
            .expect("queued");
        let started = tokio::time::timeout(Duration::from_secs(5), answers.recv()).await;
        assert!(
            matches!(started, Ok(Some(FromDaemon::Started { key: shown, .. })) if shown == key)
        );
        drop(orders);
        let ended = tokio::time::timeout(GRACE * 3, session).await;
        assert!(matches!(ended, Ok(Ok(Session { lines_in: 1, .. }))));
        let mut told = Vec::new();
        while let Some(answer) = answers.recv().await {
            told.push(answer);
        }
        assert!(matches!(
            told.last(),
            Some(FromDaemon::Ended { key: ended, code: KILLED }) if *ended == key
        ));
    }

    /// The code a killed process ends with: none on Linux, where a signal ended it; on Windows
    /// the one tokio's kill (`TerminateProcess`) gives it.
    #[cfg(unix)]
    const KILLED: Option<i32> = None;
    #[cfg(windows)]
    const KILLED: Option<i32> = Some(1);

    #[tokio::test(flavor = "current_thread")]
    async fn a_process_input_unread_is_bounded_by_its_bytes() {
        let mut process = sleeping().child;
        let mut input = Input::start(process.stdin.take().expect("its input"));
        let longest = "x".repeat(crate::ipc::MAX_LINE);
        for _ in 0..QUEUED_BYTES / crate::ipc::MAX_LINE {
            assert_eq!(input.queue(longest.clone()), Ok(()));
        }
        tokio::task::yield_now().await;
        assert_eq!(input.queue("one more".to_owned()), Err(Unqueued::Full));
    }

    #[test]
    fn pending_state_follows_turns_and_questions() {
        let mut pending = Pending::default();
        let here = Path::new("/code/beep");
        assert_eq!(pending.state(), HostedState::Idle);
        let prompt = prompt_command("Hi");
        let result = r#"{"type":"result","subtype":"success","is_error":false}"#;
        let ask = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Which colour?","header":"Pick","options":[{"label":"Red","description":""}],"multiSelect":false}]}}}"#;
        let answer = agent::Command::ControlResponse {
            response: wire::Reply::Success {
                request_id: crate::ids::RequestId::try_from("r1".to_owned()).expect("request id"),
                response: wire::PermissionResult::Deny {
                    message: String::new(),
                    interrupt: false,
                },
            },
        };

        pending.sent(&prompt);
        assert_eq!(pending.state(), HostedState::Busy);

        claude_saw_in(&mut pending, ask, here);
        assert!(matches!(
            pending.state(),
            HostedState::Waiting { ref question, .. } if question == "Which colour?"
        ));

        pending.sent(&answer);
        assert_eq!(pending.state(), HostedState::Busy);

        claude_saw_in(&mut pending, result, here);
        assert_eq!(pending.state(), HostedState::Idle);
    }

    #[test]
    fn a_turn_the_session_starts_itself_is_a_turn() {
        let mut pending = Pending::default();
        let streamed =
            r#"{"type":"stream_event","event":{"type":"message_start","message":{"id":"m1"}}}"#;
        let said = r#"{"type":"assistant","message":{"content":[]},"parent_tool_use_id":null}"#;
        let result = r#"{"type":"result","subtype":"success","is_error":false}"#;
        let prompt = prompt_command("Hi");

        claude_saw(&mut pending, streamed);
        assert!(pending.in_turn());
        claude_saw(&mut pending, said);
        claude_saw(&mut pending, result);
        assert!(!pending.in_turn());

        pending.sent(&prompt);
        claude_saw(&mut pending, said);
        claude_saw(&mut pending, result);
        assert!(!pending.in_turn(), "a prompted turn ends with its result");
    }

    #[test]
    fn create_project_makes_a_new_folder_inside_an_existing_one() {
        let root = std::env::temp_dir().join(format!("warte-create-proj-{}", std::process::id()));
        if root.exists() {
            std::fs::remove_dir_all(&root).expect("clean stale temp dir");
        }
        std::fs::create_dir_all(&root).expect("temp root");
        let name = |typed: &str| ProjectName::try_from(typed.to_owned()).expect("a project name");

        let missing = root.join("missing-parent");
        assert_eq!(
            create_project(&missing, &name("ok")),
            Err(CreateProjectError::NoParent(missing))
        );

        let plain = create_project(&root, &name("plain-proj")).expect("creates folder");
        assert!(plain.is_dir());
        assert!(!plain.join(".git").exists());
        assert_eq!(
            create_project(&root, &name("plain-proj")),
            Err(CreateProjectError::AlreadyExists(plain))
        );

        std::fs::remove_dir_all(&root).expect("clean temp dir");
    }
}
