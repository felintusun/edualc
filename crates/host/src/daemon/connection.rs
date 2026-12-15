//! A window's connection: its hello, its requests to the hub and the daemon's actors, and what
//! is said back to it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use tokio::sync::mpsc;

use crate::files::Reach;
use crate::ids::SessionId;
use crate::ipc::{
    self, Act, ActId, Asked, Deframer, DeviceId, DevicesRefused, FromDaemon, Generation, HostedId,
    Local, LocalAct, LocalRead, Refused, StartFailure, Target, ToDaemon,
};
use crate::net::Devices;
use crate::provider::Launch;
use crate::sessions::ClaudeHome;
use crate::{files, sessions, settings, snapshots};

use super::acts::{act_for, act_here};
use super::admission::{self, Admitted, Refusal};
use super::hub::ToHub;

/// What every window's connection reaches: the daemon's actors, and Claude Code's folder.
#[derive(Debug, Clone)]
pub(super) struct Shared {
    pub(super) hub: mpsc::Sender<ToHub>,
    pub(super) keeper: mpsc::Sender<snapshots::Job>,
    pub(super) settings_keeper: mpsc::Sender<files::SettingsChange>,
    pub(super) defaults_keeper: mpsc::Sender<files::DefaultChange>,
    pub(super) catalog: files::Catalog,
    pub(super) claude: ClaudeHome,
    /// The keeper of the devices that joined, or why this daemon has none.
    pub(super) devices: Result<Devices, DevicesRefused>,
    pub(super) serving: ipc::Serving,
}
use super::{Caller, HELLO, Line, QUEUE, keep, tell};

/// Serves a window's connection by the socket, pumping its two directions into a [`Line`].
pub(super) async fn window(channel: ipc::AsyncChannel, id: WindowId, shared: Shared) {
    let (mut reading, writing) = channel.split();
    let (line, requests, answers) = Line::pair();
    let mut deframer = Deframer::default();
    // The socket's two directions: pumps, not actors.
    let reader = tokio::spawn(async move {
        loop {
            match ipc::recv::<ToDaemon>(&mut reading, &mut deframer).await {
                Ok(request) => {
                    if requests.send(request).await.is_err() {
                        return;
                    }
                }
                Err(error) => {
                    tracing::info!(%error, "a window hung up");
                    return;
                }
            }
        }
    });
    let writer = tokio::spawn(write(writing, answers));
    window_over(line, id, shared).await;
    reader.abort();
    if let Err(error) = writer.await {
        tracing::debug!(%error, "the writer ended");
    }
}

/// Serves a window over whatever carries its line: the hello, then its requests to its
/// [`Connection`] and what the hub, the sessions and the daemon's acts answer, until it hangs
/// up.
pub(super) async fn window_over(line: Line, id: WindowId, shared: Shared) {
    let Line {
        mut requests,
        outbox,
        caller,
    } = line;
    let reach = match tokio::time::timeout(HELLO, requests.recv()).await {
        Ok(Some(ToDaemon::Hello { protocol })) => {
            let reach = match caller {
                Caller::ThisMachine => Reach::Everything,
                Caller::Device(_) | Caller::Demo => {
                    match files::worked_in(shared.claude.clone(), &shared.catalog).await {
                        Ok(worked_in) => Reach::Projects(worked_in),
                        Err(error) => {
                            tracing::error!(%error, "listing the projects for a device failed");
                            Reach::Projects(BTreeSet::new())
                        }
                    }
                }
            };
            let claude = shared.claude.clone();
            let (settings, mut live, backends) = tokio::task::spawn_blocking(move || {
                (
                    settings::load().map_err(|error| error.to_string()),
                    sessions::live(&claude),
                    crate::usage::available_backends(),
                )
            })
            .await
            .unwrap_or_else(|error| (Err(error.to_string()), Vec::new(), Vec::new()));
            live.retain(|session| reach.holds(&session.cwd));
            let answer = FromDaemon::Hello {
                protocol: ipc::PROTOCOL,
                settings,
                live,
                home: dirs::home_dir(),
                backends,
            };
            if outbox.send(answer).await.is_err() {
                tracing::warn!("a window left as it came");
                return;
            }
            if protocol != ipc::PROTOCOL {
                tracing::warn!(protocol, "a window of another version");
                return;
            }
            reach
        }
        Ok(Some(_) | None) | Err(_) => {
            tracing::warn!("a connection that didn't say hello");
            return;
        }
    };
    let connection = Connection::new(id, reach)
        .event_loop(requests, outbox, shared)
        .await;
    tracing::info!(window = ?connection.id, "a window's connection ended");
}

/// Asks the devices' keeper what a window asked of it, or tells why there is none to ask, and
/// answers the window.
pub(super) async fn manage(
    devices: Result<Devices, DevicesRefused>,
    request: ActId,
    ask: DevicesAsk,
    outbox: mpsc::Sender<FromDaemon>,
) {
    let answer = match ask {
        DevicesAsk::List => {
            let listed = match &devices {
                Ok(devices) => devices.list().await,
                Err(refused) => Err(refused.clone()),
            };
            FromDaemon::Answer {
                request,
                answer: ipc::Answer::Devices(listed),
            }
        }
        DevicesAsk::Invite => {
            let result = match &devices {
                Ok(devices) => devices.invite().await,
                Err(refused) => Err(refused.clone()),
            };
            FromDaemon::Invited { request, result }
        }
        DevicesAsk::Forget(device) => {
            let forgotten = match &devices {
                Ok(devices) => devices.forget(device).await,
                Err(refused) => Err(refused.clone()),
            };
            FromDaemon::Done {
                request,
                result: forgotten.map_err(ipc::ActFailure::from),
            }
        }
    };
    tell(&outbox, answer).await;
}

/// Writes what is queued for a window, until everything that could queue more is gone.
pub(super) async fn write(mut writing: ipc::Writing, mut answers: mpsc::Receiver<FromDaemon>) {
    while let Some(answer) = answers.recv().await {
        if let Err(error) = ipc::send(&mut writing, &answer).await {
            tracing::info!(%error, "a window stopped listening");
            return;
        }
    }
}

/// What a window's requests come to.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Effect {
    /// For the hub.
    Hub(Ask),
    /// For the daemon's acts, answered to the window.
    Act { request: ActId, act: Act },
    /// What was asked can't be done; the window is told.
    Refuse {
        key: Generation,
        failure: StartFailure,
    },
    /// For the files, answered to the window.
    Read { request: ActId, read: ipc::Read },
    /// For the settings' keeper.
    ChangeSettings(crate::settings::Change),
    /// For the keeper of the programs' own defaults, answered to the window.
    SetProgramDefault {
        request: ActId,
        backend: crate::provider::Backend,
        change: ipc::ProgramDefaultChange,
    },
    /// For the window's watches.
    Watch(files::Order),
    /// For the changes' keeper.
    Looked { session: SessionId },
    Reviewed {
        session: SessionId,
        path: PathBuf,
        mark: snapshots::Mark,
    },
    /// For the devices' keeper, answered to the window.
    Devices { request: ActId, ask: DevicesAsk },
    /// For the daemon's acts on this machine, answered to the window.
    ActHere { request: ActId, act: LocalAct },
    /// Answered to the window: the folder a typed path names.
    TypedFolder { request: ActId, typed: String },
    /// Answered to the window: what this daemon serves.
    Serving { request: ActId },
    /// Told to the window: what it asked was refused.
    Refused { asked: Asked, why: Refused },
}

impl From<Refusal> for Effect {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Start { key, why } => Self::Refuse {
                key,
                failure: StartFailure::Refused(why),
            },
            Refusal::Asked { asked, why } => Self::Refused { asked, why },
        }
    }
}

/// What a window asks of the devices' keeper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DevicesAsk {
    List,
    Invite,
    Forget(DeviceId),
}

/// What a window asks of the hub, by its keys.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Ask {
    Start {
        key: Generation,
        launch: Launch,
    },
    Spawn {
        request: ActId,
        launch: Launch,
        prompt: Option<String>,
    },
    Line {
        key: Generation,
        line: String,
    },
    End {
        key: Generation,
    },
    Attach {
        key: Generation,
        hosted: HostedId,
    },
    Detach {
        key: Generation,
    },
    EndHosted {
        hosted: HostedId,
    },
    AnswerHosted {
        hosted: HostedId,
        request_id: crate::ids::RequestId,
        digest: ipc::ApprovalDigest,
        decision: ipc::ApprovalDecision,
    },
    PeekHosted {
        request: ActId,
        hosted: HostedId,
    },
    /// Deletes a saved session, unless the daemon hosts it.
    DeleteSession {
        request: ActId,
        backend: crate::provider::Backend,
        session: SessionId,
    },
    Identify {
        key: Generation,
        session: SessionId,
    },
    Wake {
        key: Generation,
        wake: Option<ipc::Wake>,
    },
    /// Every session ends, and then the daemon.
    ShutDown,
}

/// The daemon's id for a window's connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct WindowId(pub(super) u64);

impl WindowId {
    pub(super) fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// A window: what it reaches, as last looked up, the keys it shows sessions under, and the line
/// it is sending each in pieces.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Connection {
    pub(super) id: WindowId,
    reach: Reach,
    pub(super) keys: BTreeMap<Generation, String>,
}

impl Connection {
    pub(super) fn new(id: WindowId, reach: Reach) -> Self {
        Self {
            id,
            reach,
            keys: BTreeMap::new(),
        }
    }

    pub(super) async fn event_loop(
        mut self,
        mut requests: mpsc::Receiver<ToDaemon>,
        outbox: mpsc::Sender<FromDaemon>,
        shared: Shared,
    ) -> Self {
        let Shared {
            hub,
            keeper,
            settings_keeper,
            defaults_keeper,
            catalog,
            claude,
            devices,
            serving,
        } = shared;
        let window = self.id;
        if hub
            .send(ToHub::Joined {
                window,
                outbox: outbox.clone(),
                reach: self.reach.clone(),
            })
            .await
            .is_err()
        {
            return self;
        }
        let (watching, watch_orders) = mpsc::channel(QUEUE);
        tokio::spawn(files::watch(claude.clone(), watch_orders, outbox.clone()));
        while let Some(request) = requests.recv().await {
            let offered = admission::offered_to(&self.reach, &request, &claude, &catalog).await;
            if let Some(reach) = offered.reach()
                && reach != self.reach
            {
                self.reach = reach.clone();
                if hub.send(ToHub::Reached { window, reach }).await.is_err() {
                    return self;
                }
            }
            let effects = match admission::admit(request, &offered) {
                Ok(admitted) => self.handle(admitted),
                Err(refusal) => vec![Effect::from(refusal)],
            };
            for effect in effects {
                match effect {
                    Effect::Read { request, read } => {
                        tokio::spawn(files::answer(
                            claude.clone(),
                            request,
                            read,
                            outbox.clone(),
                            catalog.clone(),
                            self.reach.clone(),
                        ));
                    }
                    Effect::ChangeSettings(change) => {
                        let change = files::SettingsChange {
                            change,
                            outbox: outbox.clone(),
                        };
                        if settings_keeper.send(change).await.is_err() {
                            tell(
                                &outbox,
                                FromDaemon::SettingsNotKept(
                                    "the daemon's keeper of the settings has stopped".to_owned(),
                                ),
                            )
                            .await;
                        }
                    }
                    Effect::SetProgramDefault {
                        request,
                        backend,
                        change,
                    } => {
                        let change = files::DefaultChange {
                            backend,
                            change,
                            request,
                            outbox: outbox.clone(),
                        };
                        if defaults_keeper.send(change).await.is_err() {
                            let result = Err(ipc::ActFailure::Crashed);
                            tell(&outbox, FromDaemon::Done { request, result }).await;
                        }
                    }
                    Effect::Watch(order) => {
                        let order = match order {
                            files::Order::Watch(watched, Target::Transcript(place)) => {
                                let reached = files::reached_place(
                                    claude.clone(),
                                    place,
                                    self.reach.clone(),
                                    &catalog,
                                )
                                .await;
                                match reached {
                                    Ok(Some(place)) => {
                                        files::Order::Watch(watched, Target::Transcript(place))
                                    }
                                    Ok(None) => {
                                        let asked = Asked::Watch(watched);
                                        let why = Refused::FolderNotOffered;
                                        tell(&outbox, FromDaemon::Refused { asked, why }).await;
                                        continue;
                                    }
                                    Err(error) => {
                                        tracing::error!(%error, "finding a transcript failed");
                                        continue;
                                    }
                                }
                            }
                            order @ (files::Order::Watch(_, Target::Records)
                            | files::Order::Unwatch(_)) => order,
                        };
                        if watching.send(order).await.is_err() {
                            tracing::debug!("a window's watches ended");
                        }
                    }
                    Effect::Hub(ask) => {
                        let outbox = outbox.clone();
                        if hub
                            .send(ToHub::Asked {
                                window,
                                ask,
                                outbox,
                            })
                            .await
                            .is_err()
                        {
                            return self;
                        }
                    }
                    Effect::Act { request, act } => {
                        let outbox = outbox.clone();
                        tokio::spawn(act_for(claude.clone(), request, act, outbox));
                    }
                    Effect::Refuse { key, failure } => {
                        tell(&outbox, FromDaemon::Failed { key, failure }).await;
                    }
                    Effect::Devices { request, ask } => {
                        tokio::spawn(manage(devices.clone(), request, ask, outbox.clone()));
                    }
                    Effect::ActHere { request, act } => {
                        let outbox = outbox.clone();
                        tokio::spawn(act_here(claude.clone(), request, act, outbox));
                    }
                    Effect::TypedFolder { request, typed } => {
                        let outbox = outbox.clone();
                        tokio::spawn(async move {
                            let read =
                                tokio::task::spawn_blocking(move || files::typed_folder(&typed))
                                    .await;
                            match read {
                                Ok(answer) => {
                                    tell(&outbox, FromDaemon::Answer { request, answer }).await;
                                }
                                Err(error) => tracing::error!(%error, "reading a folder failed"),
                            }
                        });
                    }
                    Effect::Refused { asked, why } => {
                        tell(&outbox, FromDaemon::Refused { asked, why }).await;
                    }
                    Effect::Serving { request } => {
                        let answer = ipc::Answer::Serving(serving);
                        tell(&outbox, FromDaemon::Answer { request, answer }).await;
                    }
                    Effect::Looked { session } => {
                        if changes_reached(&session, &self.reach).await {
                            keep(&keeper, snapshots::Job::Looked { session }).await;
                        }
                    }
                    Effect::Reviewed {
                        session,
                        path,
                        mark,
                    } => {
                        if !changes_reached(&session, &self.reach).await {
                            continue;
                        }
                        keep(
                            &keeper,
                            snapshots::Job::Reviewed {
                                session,
                                path,
                                mark,
                            },
                        )
                        .await;
                    }
                }
            }
        }
        // The window hung up: its sessions run on, shown nowhere.
        if hub.send(ToHub::Left { window }).await.is_err() {
            tracing::debug!("the hub was gone as a window left");
        }
        self
    }

    /// Returns what a request wartend took comes to.
    pub(super) fn handle(&mut self, request: Admitted) -> Vec<Effect> {
        match request.into_request() {
            ToDaemon::Start { key, .. } | ToDaemon::Attach { key, .. }
                if self.keys.contains_key(&key) =>
            {
                vec![Effect::Refuse {
                    key,
                    failure: StartFailure::KeyInUse,
                }]
            }
            ToDaemon::Start { key, launch } => {
                self.keys.insert(key, String::new());
                vec![Effect::Hub(Ask::Start { key, launch })]
            }
            ToDaemon::Spawn {
                request,
                launch,
                prompt,
            } => vec![Effect::Hub(Ask::Spawn {
                request,
                launch,
                prompt,
            })],
            ToDaemon::Attach { key, hosted } => {
                self.keys.insert(key, String::new());
                vec![Effect::Hub(Ask::Attach { key, hosted })]
            }
            ToDaemon::Command { key, text, last } => {
                let Some(line) = self.keys.get_mut(&key) else {
                    return Vec::new();
                };
                if line.len() + text.len() > ipc::MAX_LINE {
                    line.clear();
                    return vec![Effect::Refuse {
                        key,
                        failure: StartFailure::LineTooLong,
                    }];
                }
                line.push_str(&text);
                if last {
                    let line = std::mem::take(line);
                    vec![Effect::Hub(Ask::Line { key, line })]
                } else {
                    Vec::new()
                }
            }
            ToDaemon::End { key } => match self.keys.remove(&key) {
                Some(_) => vec![Effect::Hub(Ask::End { key })],
                None => Vec::new(),
            },
            ToDaemon::Detach { key } => match self.keys.remove(&key) {
                Some(_) => vec![Effect::Hub(Ask::Detach { key })],
                None => Vec::new(),
            },
            ToDaemon::EndHosted { hosted } => vec![Effect::Hub(Ask::EndHosted { hosted })],
            ToDaemon::AnswerHosted {
                hosted,
                request_id,
                digest,
                decision,
            } => vec![Effect::Hub(Ask::AnswerHosted {
                hosted,
                request_id,
                digest,
                decision,
            })],
            ToDaemon::PeekHosted { request, hosted } => {
                vec![Effect::Hub(Ask::PeekHosted { request, hosted })]
            }
            ToDaemon::Identify { key, session } if self.keys.contains_key(&key) => {
                vec![Effect::Hub(Ask::Identify { key, session })]
            }
            ToDaemon::Wake { key, wake } if self.keys.contains_key(&key) => {
                vec![Effect::Hub(Ask::Wake { key, wake })]
            }
            // A second hello, or a key not in use.
            ToDaemon::Hello { .. } | ToDaemon::Identify { .. } | ToDaemon::Wake { .. } => {
                Vec::new()
            }
            ToDaemon::Act {
                act: Act::ChangesLooked { session },
                ..
            } => vec![Effect::Looked { session }],
            ToDaemon::Act {
                act: Act::MarkReviewed { session, path, now },
                ..
            } => vec![Effect::Reviewed {
                session,
                path,
                mark: snapshots::Mark::On(now),
            }],
            ToDaemon::Act {
                act: Act::UnmarkReviewed { session, path },
                ..
            } => vec![Effect::Reviewed {
                session,
                path,
                mark: snapshots::Mark::Off,
            }],
            ToDaemon::Act { request, act } => vec![Effect::Act { request, act }],
            ToDaemon::Read {
                request,
                read: ipc::Read::Serving,
            } => vec![Effect::Serving { request }],
            ToDaemon::Read { request, read } => vec![Effect::Read { request, read }],
            ToDaemon::Local(local) => vec![here(local)],
            ToDaemon::Watch { watched, target } => {
                vec![Effect::Watch(files::Order::Watch(watched, target))]
            }
            ToDaemon::Unwatch(watched) => vec![Effect::Watch(files::Order::Unwatch(watched))],
        }
    }
}

/// Returns whether a window that reaches `reach` reaches the changes kept of `session`.
async fn changes_reached(session: &SessionId, reach: &Reach) -> bool {
    if *reach == Reach::Everything {
        return true;
    }
    let (session, reach) = (session.clone(), reach.clone());
    match tokio::task::spawn_blocking(move || files::reached_changes(&session, &reach)).await {
        Ok(Ok(_)) => true,
        Ok(Err(refused)) => {
            tracing::info!(%refused, "a device acted on changes out of its reach");
            false
        }
        Err(error) => {
            tracing::error!(%error, "reading a session's changes failed");
            false
        }
    }
}

/// Returns what a request only a window on this machine may make comes to; [`admission`]
/// refused it from any other.
fn here(local: Local) -> Effect {
    match local {
        Local::ShutDown => Effect::Hub(Ask::ShutDown),
        Local::ChangeSettings(change) => Effect::ChangeSettings(change),
        Local::Act { request, act } => match act {
            LocalAct::DeleteSession { backend, session } => Effect::Hub(Ask::DeleteSession {
                request,
                backend,
                session,
            }),
            LocalAct::SetProgramDefault { backend, change } => Effect::SetProgramDefault {
                request,
                backend,
                change,
            },
            LocalAct::Invite => Effect::Devices {
                request,
                ask: DevicesAsk::Invite,
            },
            LocalAct::ForgetDevice(device) => Effect::Devices {
                request,
                ask: DevicesAsk::Forget(device),
            },
            act @ (LocalAct::TrustForClaudeCode { .. }
            | LocalAct::StoreApiKey(_)
            | LocalAct::RemoveApiKey
            | LocalAct::CreateProject { .. }) => Effect::ActHere { request, act },
        },
        Local::Read { request, read } => match read {
            LocalRead::TypedFolder(typed) => Effect::TypedFolder { request, typed },
            LocalRead::Devices => Effect::Devices {
                request,
                ask: DevicesAsk::List,
            },
        },
    }
}
