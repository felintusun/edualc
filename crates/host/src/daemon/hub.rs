//! The hub: the sessions the daemon runs, and which window shows each.

use std::collections::BTreeMap;
use std::path::PathBuf;

use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use crate::files::Reach;
use crate::ids::SessionId;
use crate::ipc::{
    ActFailure, ActId, ApprovalDecision, ApprovalDigest, FromDaemon, Generation, Hosted, HostedId,
    HostedState, StartFailure,
};
use crate::provider::{Launch, SignInWith};
use crate::snapshots;

use super::connection::{Ask, WindowId};
use super::session::{Command, Reporting, SessionActivity, SpawnReply, host};
use super::{QUEUE, tell};

/// What the hub is told.
#[derive(Debug)]
pub(super) enum ToHub {
    /// A window connected: it hears the list of the sessions in its reach from now on.
    Joined {
        window: WindowId,
        outbox: mpsc::Sender<FromDaemon>,
        reach: Reach,
    },
    /// What a window reaches changed, as the projects this machine worked in did.
    Reached { window: WindowId, reach: Reach },
    Asked {
        window: WindowId,
        ask: Ask,
        outbox: mpsc::Sender<FromDaemon>,
    },
    /// A window hung up: its sessions run on, shown nowhere.
    Left { window: WindowId },
}

/// A session as the hub keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Kept {
    pub(super) cwd: PathBuf,
    pub(super) session: SessionId,
    pub(super) backend: crate::provider::Backend,
    /// What it was started signed in with: a window attaching to it is told.
    pub(super) sign_in: SignInWith,
    /// Messaging name of the session that started this one via `start_session`, if any.
    pub(super) parent: Option<String>,
    /// One-line summary of what the session is doing right now.
    pub(super) doing: String,
    /// Number of conversation steps seen so far, for live peeking.
    pub(super) steps: u32,
    /// The window and key it is shown under.
    pub(super) shown: Option<(WindowId, Generation)>,
    pub(super) state: HostedState,
}

/// The sessions the daemon runs, which window shows each, and what each window reaches.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Hub {
    pub(super) sessions: BTreeMap<HostedId, Kept>,
    pub(super) last: HostedId,
    /// A window not here reaches no session.
    pub(super) reaches: BTreeMap<WindowId, Reach>,
}

/// What the hub's own decisions come to.
#[derive(Debug, PartialEq)]
pub(super) enum Step {
    /// A new session, as `id`, shown under the window's key.
    Start { id: HostedId, launch: Launch },
    /// A new detached session, as `id`, answered to the caller once open.
    Spawn {
        id: HostedId,
        request: ActId,
        launch: Launch,
        prompt: Option<String>,
    },
    /// To a session.
    Tell { id: HostedId, command: Order },
    /// Something the window is told.
    Answer(FromDaemon),
    /// A saved session the hub doesn't host is deleted, and the window told.
    Delete {
        request: ActId,
        backend: crate::provider::Backend,
        session: SessionId,
    },
    /// The list changed: every window hears it.
    Changed,
    /// Every window is told, and the hub ends, its sessions with it.
    ShutDown,
}

/// What the hub tells a session (`Attach` carries the outbox, added by the loop).
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Order {
    Line(String),
    Wake(Option<crate::ipc::Wake>),
    Attach {
        key: Generation,
    },
    Detach,
    Answer {
        request_id: crate::ids::RequestId,
        digest: ApprovalDigest,
        decision: ApprovalDecision,
    },
    Peek {
        request: ActId,
    },
    End,
}

impl Hub {
    pub(super) async fn event_loop(
        mut self,
        mut requests: mpsc::Receiver<ToHub>,
        running: watch::Sender<usize>,
        runtime: tokio::runtime::Handle,
        keeper: mpsc::Sender<snapshots::Job>,
        catalog: crate::files::Catalog,
        config: Option<PathBuf>,
    ) -> Self {
        let mut windows: BTreeMap<WindowId, mpsc::Sender<FromDaemon>> = BTreeMap::new();
        // The watch ends as this loop does, its channel closing.
        let (settings_reader, mut settings_read) = mpsc::channel(1);
        if let Some(file) = config {
            tokio::spawn(crate::files::reread_settings(file, settings_reader));
        }
        let mut orders: BTreeMap<HostedId, mpsc::Sender<Command>> = BTreeMap::new();
        let (activity_tx, mut activity_updates) =
            mpsc::unbounded_channel::<(HostedId, SessionActivity)>();
        let (identified_tx, mut identified_updates) =
            mpsc::unbounded_channel::<(HostedId, SessionId)>();
        let mut tasks = JoinSet::new();
        // Which session each task runs: one that panics gives back no `Session` to say.
        let mut hosting: BTreeMap<tokio::task::Id, HostedId> = BTreeMap::new();
        // A window asked to shut down: the loop ends, and below, every session with it.
        let mut shutting_down = false;
        loop {
            let steps = tokio::select! {
                request = requests.recv() => match request {
                    Some(ToHub::Joined { window, outbox, reach }) => {
                        self.reaches.insert(window, reach);
                        tell(&outbox, FromDaemon::Hosted(self.list_for(window))).await;
                        windows.insert(window, outbox);
                        Vec::new()
                    }
                    Some(ToHub::Reached { window, reach }) => {
                        if self.reaches.get(&window) != Some(&reach) {
                            self.reaches.insert(window, reach);
                            if let Some(outbox) = windows.get(&window) {
                                tell(outbox, FromDaemon::Hosted(self.list_for(window))).await;
                            }
                        }
                        Vec::new()
                    }
                    Some(ToHub::Asked { window, ask, outbox }) => {
                        let steps = self.handle(window, ask);
                        let mut rest = Vec::new();
                        for step in steps {
                            match step {
                                Step::Start { id, launch } => {
                                    let (order, commands) = mpsc::channel(QUEUE);
                                    orders.insert(id, order);
                                    let key = self.key_of(id);
                                    let shown = key.map(|key| (key, outbox.clone()));
                                    let task = tasks.spawn(host(
                                        id,
                                        launch,
                                        runtime.clone(),
                                        commands,
                                        shown,
                                        None,
                                        Reporting {
                                            activity: Some(activity_tx.clone()),
                                            identified: Some(identified_tx.clone()),
                                            keeper: keeper.clone(),
                                        },
                                    ));
                                    hosting.insert(task.id(), id);
                                }
                                Step::Spawn {
                                    id,
                                    request,
                                    launch,
                                    prompt,
                                } => {
                                    let (order, commands) = mpsc::channel(QUEUE);
                                    orders.insert(id, order);
                                    let parent = match &launch.origin {
                                        crate::provider::Origin::User => None,
                                        crate::provider::Origin::Session { parent } => {
                                            Some(parent.clone())
                                        }
                                    };
                                    let task = tasks.spawn(host(
                                        id,
                                        launch,
                                        runtime.clone(),
                                        commands,
                                        None,
                                        Some(SpawnReply {
                                            request,
                                            outbox: outbox.clone(),
                                            prompt,
                                            parent,
                                        }),
                                        Reporting {
                                            activity: Some(activity_tx.clone()),
                                            identified: Some(identified_tx.clone()),
                                            keeper: keeper.clone(),
                                        },
                                    ));
                                    hosting.insert(task.id(), id);
                                }
                                Step::Tell { id, command: Order::Attach { key } } => {
                                    send(&orders, id, Command::Attach { key, outbox: outbox.clone() }).await;
                                }
                                Step::Tell { id, command: Order::Peek { request } } => {
                                    send(&orders, id, Command::Peek { request, outbox: outbox.clone() }).await;
                                }
                                Step::Answer(answer) => tell(&outbox, answer).await,
                                Step::Delete { request, backend, session } => {
                                    tokio::spawn(super::acts::delete_session(
                                        catalog.clone(),
                                        keeper.clone(),
                                        request,
                                        backend,
                                        session,
                                        outbox.clone(),
                                    ));
                                }
                                other @ (Step::Tell { .. } | Step::Changed | Step::ShutDown) => rest.push(other),
                            }
                        }
                        rest
                    }
                    Some(ToHub::Left { window }) => {
                        windows.remove(&window);
                        self.reaches.remove(&window);
                        self.left(window)
                    }
                    // The daemon ends: the sessions' orders close, and each ends.
                    None => break,
                },
                Some(read) = settings_read.recv() => {
                    for outbox in windows.values() {
                        tell(outbox, FromDaemon::SettingsRead(read.clone())).await;
                    }
                    Vec::new()
                },
                Some((id, activity)) = activity_updates.recv() => self.set_activity(id, activity),
                Some((id, session)) = identified_updates.recv() => self.identify(id, session),
                Some(ended) = tasks.join_next_with_id() => {
                    let task = match &ended {
                        Ok((task, _)) => *task,
                        Err(error) => error.id(),
                    };
                    match (hosting.remove(&task), ended) {
                        (Some(_) | None, Ok((_, session))) => {
                            orders.remove(&session.id);
                            self.ended(session.id)
                        }
                        // Its process is killed as the task drops it; it goes from the list, and
                        // the window showing it is told it ended, rather than waiting on it.
                        (Some(id), Err(error)) => {
                            tracing::error!(%error, ?id, "a session failed");
                            orders.remove(&id);
                            let shown = self.sessions.get(&id).and_then(|kept| kept.shown);
                            if let Some((window, key)) = shown
                                && let Some(outbox) = windows.get(&window)
                            {
                                tell(outbox, FromDaemon::Ended { key, code: None }).await;
                            }
                            self.ended(id)
                        }
                        (None, Err(error)) => {
                            tracing::error!(%error, "a session failed, which ran nothing known");
                            Vec::new()
                        }
                    }
                },
            };
            for step in steps {
                match step {
                    Step::Tell { id, command } => {
                        let command = match command {
                            Order::Line(line) => Command::Line(line),
                            Order::Wake(wake) => Command::Wake(wake),
                            Order::Detach => Command::Detach,
                            Order::Answer {
                                request_id,
                                digest,
                                decision,
                            } => Command::Answer {
                                request_id,
                                digest,
                                decision,
                            },
                            Order::End => {
                                // Its orders closing ends it.
                                orders.remove(&id);
                                continue;
                            }
                            Order::Attach { .. } | Order::Peek { .. } => continue,
                        };
                        send(&orders, id, command).await;
                    }
                    Step::Changed => {
                        for (window, outbox) in &windows {
                            tell(outbox, FromDaemon::Hosted(self.list_for(*window))).await;
                        }
                    }
                    Step::ShutDown => {
                        tracing::info!(
                            sessions = self.sessions.len(),
                            "shutting down, as a window asked"
                        );
                        for outbox in windows.values() {
                            tell(outbox, FromDaemon::ShuttingDown).await;
                        }
                        shutting_down = true;
                    }
                    Step::Start { .. }
                    | Step::Spawn { .. }
                    | Step::Answer(_)
                    | Step::Delete { .. } => {}
                }
            }
            running.send_replace(self.sessions.len());
            if shutting_down {
                break;
            }
        }
        orders.clear();
        while tasks.join_next().await.is_some() {}
        self
    }

    pub(super) fn key_of(&self, id: HostedId) -> Option<Generation> {
        self.sessions
            .get(&id)
            .and_then(|kept| kept.shown)
            .map(|(_, key)| key)
    }

    /// Returns the session a window shows under `key`.
    pub(super) fn shown_as(&self, window: WindowId, key: Generation) -> Option<HostedId> {
        self.sessions
            .iter()
            .find(|(_, kept)| kept.shown == Some((window, key)))
            .map(|(id, _)| *id)
    }

    /// Returns what a window's ask comes to.
    pub(super) fn handle(&mut self, window: WindowId, ask: Ask) -> Vec<Step> {
        match ask {
            Ask::Start { key, launch } => {
                self.last = self.last.next();
                let id = self.last;
                let parent = match &launch.origin {
                    crate::provider::Origin::User => None,
                    crate::provider::Origin::Session { parent } => Some(parent.clone()),
                };
                self.sessions.insert(
                    id,
                    Kept {
                        cwd: launch.cwd.clone(),
                        session: launch.conversation.id().clone(),
                        backend: launch.backend,
                        sign_in: launch.sign_in,
                        parent,
                        doing: String::new(),
                        steps: 0,
                        shown: Some((window, key)),
                        state: HostedState::Idle,
                    },
                );
                vec![Step::Start { id, launch }, Step::Changed]
            }
            Ask::Spawn {
                request,
                launch,
                prompt,
            } => {
                self.last = self.last.next();
                let id = self.last;
                let parent = match &launch.origin {
                    crate::provider::Origin::User => None,
                    crate::provider::Origin::Session { parent } => Some(parent.clone()),
                };
                self.sessions.insert(
                    id,
                    Kept {
                        cwd: launch.cwd.clone(),
                        session: launch.conversation.id().clone(),
                        backend: launch.backend,
                        sign_in: launch.sign_in,
                        parent,
                        doing: String::new(),
                        steps: 0,
                        shown: None,
                        state: HostedState::Idle,
                    },
                );
                vec![
                    Step::Spawn {
                        id,
                        request,
                        launch,
                        prompt,
                    },
                    Step::Changed,
                ]
            }
            Ask::Line { key, line } => match self.shown_as(window, key) {
                Some(id) => vec![Step::Tell {
                    id,
                    command: Order::Line(line),
                }],
                None => Vec::new(),
            },
            Ask::Wake { key, wake } => match self.shown_as(window, key) {
                Some(id) => vec![Step::Tell {
                    id,
                    command: Order::Wake(wake),
                }],
                None => Vec::new(),
            },
            Ask::End { key } => match self.shown_as(window, key) {
                Some(id) => vec![Step::Tell {
                    id,
                    command: Order::End,
                }],
                None => Vec::new(),
            },
            Ask::Detach { key } => match self.shown_as(window, key) {
                Some(id) => {
                    if let Some(kept) = self.sessions.get_mut(&id) {
                        kept.shown = None;
                    }
                    vec![
                        Step::Tell {
                            id,
                            command: Order::Detach,
                        },
                        Step::Changed,
                    ]
                }
                None => Vec::new(),
            },
            Ask::Attach { key, hosted } if !self.reaches(window, hosted) => {
                vec![Step::Answer(FromDaemon::Failed {
                    key,
                    failure: StartFailure::NotHosted,
                })]
            }
            Ask::Attach { key, hosted } => match self.sessions.get_mut(&hosted) {
                Some(kept) if kept.shown.is_none() => {
                    kept.shown = Some((window, key));
                    vec![
                        Step::Tell {
                            id: hosted,
                            command: Order::Attach { key },
                        },
                        Step::Changed,
                    ]
                }
                Some(_) | None => vec![Step::Answer(FromDaemon::Failed {
                    key,
                    failure: StartFailure::NotHosted,
                })],
            },
            Ask::EndHosted { hosted } if self.reaches(window, hosted) => vec![Step::Tell {
                id: hosted,
                command: Order::End,
            }],
            Ask::AnswerHosted {
                hosted,
                request_id,
                digest,
                decision,
            } if self.reaches(window, hosted) => vec![Step::Tell {
                id: hosted,
                command: Order::Answer {
                    request_id,
                    digest,
                    decision,
                },
            }],
            Ask::PeekHosted { request, hosted } if self.reaches(window, hosted) => {
                vec![Step::Tell {
                    id: hosted,
                    command: Order::Peek { request },
                }]
            }
            Ask::PeekHosted { request, hosted } => vec![Step::Answer(FromDaemon::HostedPeek {
                request,
                hosted,
                steps: Vec::new(),
            })],
            Ask::DeleteSession {
                request, session, ..
            } if self.sessions.values().any(|kept| kept.session == session) => {
                vec![Step::Answer(FromDaemon::Done {
                    request,
                    result: Err(ActFailure::DeleteSession("it is still running".to_owned())),
                })]
            }
            Ask::DeleteSession {
                request,
                backend,
                session,
            } => vec![Step::Delete {
                request,
                backend,
                session,
            }],
            Ask::EndHosted { .. } | Ask::AnswerHosted { .. } => Vec::new(),
            Ask::ShutDown => vec![Step::ShutDown],
            Ask::Identify { key, session } => match self.shown_as(window, key) {
                Some(id) => {
                    if let Some(kept) = self.sessions.get_mut(&id) {
                        kept.session = session;
                    }
                    vec![Step::Changed]
                }
                None => Vec::new(),
            },
        }
    }

    /// Lets go of what a window that hung up showed; it is shown nowhere, and runs on.
    pub(super) fn left(&mut self, window: WindowId) -> Vec<Step> {
        let mut steps = Vec::new();
        for (id, kept) in &mut self.sessions {
            if kept.shown.is_some_and(|(shown_in, _)| shown_in == window) {
                kept.shown = None;
                steps.push(Step::Tell {
                    id: *id,
                    command: Order::Detach,
                });
            }
        }
        if !steps.is_empty() {
            steps.push(Step::Changed);
        }
        steps
    }

    pub(super) fn ended(&mut self, id: HostedId) -> Vec<Step> {
        if self.sessions.remove(&id).is_some() {
            vec![Step::Changed]
        } else {
            Vec::new()
        }
    }

    pub(super) fn set_activity(
        &mut self,
        id: HostedId,
        activity: super::session::SessionActivity,
    ) -> Vec<Step> {
        let Some(kept) = self.sessions.get_mut(&id) else {
            return Vec::new();
        };
        if kept.state == activity.state
            && kept.doing == activity.doing
            && kept.steps == activity.steps
        {
            return Vec::new();
        }
        kept.state = activity.state;
        kept.doing = activity.doing;
        kept.steps = activity.steps;
        vec![Step::Changed]
    }

    pub(super) fn identify(&mut self, id: HostedId, session: SessionId) -> Vec<Step> {
        let Some(kept) = self.sessions.get_mut(&id) else {
            return Vec::new();
        };
        if kept.session == session {
            return Vec::new();
        }
        kept.session = session;
        vec![Step::Changed]
    }

    /// Returns whether `window` reaches session `hosted`: the hub hosts it, in a project the
    /// window reaches.
    fn reaches(&self, window: WindowId, hosted: HostedId) -> bool {
        match (self.reaches.get(&window), self.sessions.get(&hosted)) {
            (Some(reach), Some(kept)) => reach.holds(&kept.cwd),
            (None, _) | (_, None) => false,
        }
    }

    /// Returns the sessions `window` reaches, as it is told them.
    pub(super) fn list_for(&self, window: WindowId) -> Vec<Hosted> {
        self.sessions
            .iter()
            .filter(|(id, _)| self.reaches(window, **id))
            .map(|(id, kept)| Hosted {
                id: *id,
                session: kept.session.clone(),
                cwd: kept.cwd.clone(),
                backend: kept.backend,
                sign_in: kept.sign_in,
                attached: kept.shown.is_some(),
                parent: kept.parent.clone(),
                doing: kept.doing.clone(),
                steps: kept.steps,
                state: kept.state.clone(),
            })
            .collect()
    }
}

pub(super) async fn send(
    orders: &BTreeMap<HostedId, mpsc::Sender<Command>>,
    id: HostedId,
    command: Command,
) {
    if let Some(order) = orders.get(&id)
        && order.send(command).await.is_err()
    {
        tracing::debug!(?id, "an order for a session that ended");
    }
}
