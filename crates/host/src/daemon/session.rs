//! One session's process, as the daemon runs it, and what it tells the hub and the changes'
//! keeper.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::SystemTime;

use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::agent;
use crate::driver::{Decoded, Driver};
use crate::external::wire::System;
use crate::ids::{PromptId, RequestId, SessionId};
use crate::ipc::{
    self, ActId, ApprovalDecision, ApprovalDigest, FromDaemon, Generation, HostedId, HostedState,
    SpawnedSession, StartFailure, Stream, WakeReason,
};
use crate::provider::{Backend, Launch};
use crate::sessions::MessagingName;
use crate::{snapshots, spawn};

use super::pending::Pending;
use super::pipes::{Input, Unqueued, pump, send_line};
use super::{GRACE, QUEUE, QUIET, WAKE_CHECK, keep, tell};

/// A session's turn, as its lines tell it, for the changes' keeper (sans-io).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) enum Doing {
    #[default]
    BetweenTurns,
    /// With the files the agent's editing tools named so far.
    Turn { touched: BTreeSet<PathBuf> },
}

impl Doing {
    /// Takes an event the process wrote, keeping the files it names while a turn is under way.
    pub(super) fn saw(&mut self, event: &agent::Event) {
        let Self::Turn { touched } = self else {
            return;
        };
        match event {
            agent::Event::Assistant { message, .. } => {
                touched.extend(snapshots::edited_in(&message.content));
            }
            agent::Event::ToolCall { call, .. } => touched.extend(snapshots::edited_by(call)),
            agent::Event::Stream { .. }
            | agent::Event::AgentMessageChunk { .. }
            | agent::Event::AgentThoughtChunk { .. }
            | agent::Event::User(_)
            | agent::Event::System(_)
            | agent::Event::Result(_)
            | agent::Event::RateLimits(_)
            | agent::Event::ControlRequest { .. }
            | agent::Event::PermissionAsked { .. }
            | agent::Event::ControlAnswered(_)
            | agent::Event::RequestCancelled { .. }
            | agent::Event::RequestResolved { .. }
            | agent::Event::CommandLifecycle { .. }
            | agent::Event::PromptEdited { .. } => {}
        }
    }

    /// Returns what to tell the keeper as the session becomes `busy` or not: that a turn
    /// starts, or that it ends, its changes in short to go to `changed`.
    pub(super) fn follow(
        &mut self,
        busy: bool,
        place: &Place,
        changed: &mpsc::Sender<crate::changes::Summary>,
    ) -> Option<snapshots::Job> {
        match (std::mem::take(self), busy) {
            (Self::BetweenTurns, true) => {
                *self = Self::Turn {
                    touched: BTreeSet::new(),
                };
                Some(snapshots::Job::TurnStarted {
                    session: place.session.clone(),
                    cwd: place.cwd.clone(),
                })
            }
            (Self::Turn { touched }, false) => Some(snapshots::Job::TurnEnded {
                session: place.session.clone(),
                touched,
                done: changed.clone(),
            }),
            (doing, _) => {
                *self = doing;
                None
            }
        }
    }
}

/// Snapshot of a running session's live state, current activity, and peek step count.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct SessionActivity {
    pub(super) state: HostedState,
    pub(super) doing: String,
    pub(super) steps: u32,
}

/// Whom a session tells about itself: the hub, what it does and its agent id; the changes'
/// keeper, its turns.
#[derive(Debug)]
pub(super) struct Reporting {
    pub(super) activity: Option<mpsc::UnboundedSender<(HostedId, SessionActivity)>>,
    pub(super) identified: Option<mpsc::UnboundedSender<(HostedId, SessionId)>>,
    pub(super) keeper: mpsc::Sender<snapshots::Job>,
}

/// Who asked for a detached session, and the first prompt to send once it starts.
#[derive(Debug)]
pub(super) struct SpawnReply {
    pub(super) request: ActId,
    pub(super) outbox: mpsc::Sender<FromDaemon>,
    pub(super) prompt: Option<String>,
    pub(super) parent: Option<String>,
}

/// Where a session works, and its changes' name.
#[derive(Debug)]
pub(super) struct Place {
    pub(super) cwd: PathBuf,
    /// The id its program goes by: its changes are kept under it.
    pub(super) session: SessionId,
}

impl Place {
    /// Takes an event the process wrote. Where it names the session otherwise (an ACP agent
    /// names its own once it opened the session), returns the move of its changes to that name.
    pub(super) fn saw(&mut self, event: &agent::Event) -> Option<snapshots::Job> {
        let agent::Event::System(System::Init { session_id, .. }) = event else {
            return None;
        };
        if *session_id == self.session {
            return None;
        }
        let from = std::mem::replace(&mut self.session, session_id.clone());
        Some(snapshots::Job::Renamed {
            from,
            to: session_id.clone(),
        })
    }
}

/// Starts a session's process and runs it, telling the window it is shown in.
pub(super) async fn host(
    id: HostedId,
    launch: Launch,
    runtime: tokio::runtime::Handle,
    commands: mpsc::Receiver<Command>,
    shown: Option<(Generation, mpsc::Sender<FromDaemon>)>,
    spawn_reply: Option<SpawnReply>,
    reporting: Reporting,
) -> Session {
    let session = Session::with_backend(id, launch.backend);
    let mut place = Place {
        cwd: launch.cwd.clone(),
        session: launch.conversation.id().clone(),
    };
    let spawned = tokio::task::spawn_blocking(move || {
        spawn::CheckedLaunch::check(launch).and_then(|checked| spawn::spawn(checked, &runtime))
    })
    .await;
    let failure = match spawned {
        Ok(Ok(spawned)) => {
            place.cwd.clone_from(&spawned.cwd);
            return session
                .event_loop(place, spawned, commands, shown, spawn_reply, reporting)
                .await;
        }
        Ok(Err(error)) => StartFailure::from(error),
        Err(error) => {
            tracing::error!(%error, "starting a session failed");
            StartFailure::Crashed
        }
    };
    if let Some((key, outbox)) = shown {
        tell(
            &outbox,
            FromDaemon::Failed {
                key,
                failure: failure.clone(),
            },
        )
        .await;
    }
    if let Some(reply) = spawn_reply {
        tell(
            &reply.outbox,
            FromDaemon::Spawned {
                request: reply.request,
                result: Err(failure),
            },
        )
        .await;
    }
    session
}

/// What a session's loop is told.
#[derive(Debug)]
pub(super) enum Command {
    Line(String),
    /// Its wake, set or cleared (see [`ipc::Wake`]).
    Wake(Option<ipc::Wake>),
    /// Shown in a window from now on, under its key.
    Attach {
        key: Generation,
        outbox: mpsc::Sender<FromDaemon>,
    },
    Detach,
    /// Answers a pending permission request from another window without attaching.
    Answer {
        request_id: RequestId,
        digest: ApprovalDigest,
        decision: ApprovalDecision,
    },
    /// Sends the session's recent conversation steps to a peeking window.
    Peek {
        request: crate::ipc::ActId,
        outbox: mpsc::Sender<FromDaemon>,
    },
}

/// Where a session's process is in its life (sans-io: the event loop says what happened and
/// when, and is told what to do).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Running,
    /// Its input closed at this time; it is killed if it hasn't ended a while after.
    Closing(Instant),
    Killed,
}

/// A session's process, as the daemon runs it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Session {
    pub(super) id: HostedId,
    pub(super) backend: Backend,
    pub(super) driver: Driver,
    pub(super) phase: Phase,
    /// What it asked the user and wasn't answered: asked again of a window that attaches.
    pub(super) pending: Pending,
    pub(super) lines_in: u64,
    /// Since when no window shows it.
    pub(super) alone_since: Option<Instant>,
    /// When it last said or was told something.
    pub(super) active: Instant,
    /// A prompt it is to be given at a time, shown in a window then or not.
    pub(super) wake: Option<ipc::Wake>,
}

impl Session {
    #[cfg(test)]
    pub(super) fn new(id: HostedId) -> Self {
        Self::with_backend(id, Backend::Claude)
    }

    pub(super) fn with_backend(id: HostedId, backend: Backend) -> Self {
        Self {
            id,
            backend,
            driver: Driver::of(backend),
            phase: Phase::Running,
            pending: Pending::default(),
            lines_in: 0,
            alone_since: None,
            active: Instant::now(),
            wake: None,
        }
    }

    /// Marks the input closed at `now`; a process that doesn't end within [`GRACE`] is killed.
    pub(super) fn input_closed(&mut self, now: Instant) {
        if self.phase == Phase::Running {
            self.phase = Phase::Closing(now);
        }
    }

    /// Returns when the process is to be killed, if it is to be.
    pub(super) fn kill_at(&self) -> Option<Instant> {
        match self.phase {
            Phase::Closing(since) => Some(since + GRACE),
            Phase::Running | Phase::Killed => None,
        }
    }

    /// When, alone and quiet, it is to be ended: never while it waits for its wake, which
    /// needs it running.
    pub(super) fn quiet_end_at(&self) -> Option<Instant> {
        let alone = self.alone_since?;
        (self.phase == Phase::Running && self.wake.is_none())
            .then(|| alone.max(self.active) + QUIET)
    }

    /// When its wake is next looked at, `now` being `wall` by the wall clock: when it is due,
    /// or a [`WAKE_CHECK`] from now if that is sooner.
    pub(super) fn wake_check_at(&self, now: Instant, wall: SystemTime) -> Option<Instant> {
        let wake = self
            .wake
            .as_ref()
            .filter(|_| self.phase == Phase::Running)?;
        let left = wake.at.duration_since(wall).unwrap_or_default();
        Some(now + left.min(WAKE_CHECK))
    }

    /// Takes its wake if it is due at `wall` and the process runs to be given it.
    pub(super) fn take_due_wake(&mut self, wall: SystemTime) -> Option<ipc::Wake> {
        let due =
            self.phase == Phase::Running && self.wake.as_ref().is_some_and(|wake| wake.at <= wall);
        if due { self.wake.take() } else { None }
    }

    /// Returns the first thing it is to do after `now`: be killed, ended, or woken.
    pub(super) fn next_deadline(&self, now: Instant, wall: SystemTime) -> Option<Instant> {
        [
            self.kill_at(),
            self.quiet_end_at(),
            self.wake_check_at(now, wall),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Queues a line for the process's input without waiting, so that a process that isn't
    /// reading holds up nothing else. One that has left [`QUEUE`] lines or
    /// [`QUEUED_BYTES`](super::pipes::QUEUED_BYTES) unread has hung, and is ended as a closed
    /// input ends it.
    pub(super) fn write(&mut self, stdin: &mut Option<Input>, line: String) {
        let Some(input) = stdin.as_mut() else {
            return;
        };
        match input.queue(line) {
            Ok(()) => {}
            Err(Unqueued::Closed) => {
                tracing::debug!(id = ?self.id, "claude's input closed");
            }
            Err(Unqueued::Full) => {
                tracing::warn!(id = ?self.id, "claude isn't reading its input: ending it");
                *stdin = None;
                self.input_closed(Instant::now());
            }
        }
    }

    /// Encodes `command` for the process, updates pending state, and queues it on `stdin`.
    fn deliver_command(
        &mut self,
        command: agent::Command,
        stdin: &mut Option<Input>,
        last_activity: &mut SessionActivity,
        activity: Option<&mpsc::UnboundedSender<(HostedId, SessionActivity)>>,
    ) {
        self.pending.sent(&command);
        self.publish_activity(last_activity, activity);
        match self.driver.encode_command(command) {
            Ok(Some(encoded)) => self.write(stdin, encoded),
            Ok(None) => {
                tracing::warn!(id = ?self.id, "a command the program has no input for");
            }
            Err(error) => {
                tracing::warn!(%error, id = ?self.id, "couldn't encode command for driver");
            }
        }
    }

    /// Runs the session until the process ends: lines to its input, its output to the window
    /// that shows it, and its end.
    pub(super) async fn event_loop(
        mut self,
        mut place: Place,
        spawned: spawn::Spawned,
        mut commands: mpsc::Receiver<Command>,
        shown: Option<(Generation, mpsc::Sender<FromDaemon>)>,
        spawn_reply: Option<SpawnReply>,
        reporting: Reporting,
    ) -> Self {
        let cwd = place.cwd.clone();
        let Reporting {
            activity,
            identified,
            keeper,
        } = reporting;
        let mut doing = Doing::default();
        // What the keeper says a turn changed; this loop keeps a sender, so it stays open.
        let (changed, mut turns_changed) = mpsc::channel(QUEUE);
        let spawn::Spawned { mut child, .. } = spawned;
        let Some(pid) = child.id() else {
            return self;
        };
        let mut shown = shown;
        let mut last_activity = SessionActivity::default();
        if shown.is_none() {
            self.alone_since = Some(Instant::now());
        }
        if let Some((key, outbox)) = &shown {
            tell(
                outbox,
                FromDaemon::Started {
                    key: *key,
                    pid,
                    turns: crate::turns::Turns::default(),
                },
            )
            .await;
        }
        let mut stdin = child.stdin.take().map(Input::start);
        // Detached spawns send their first prompt straight away; an agent-delegated prompt is
        // framed as untrusted peer data rather than a direct prompt from the user. Claude Code's
        // session id is fixed at launch, whereas ACP sessions answer once `System::Init` gives
        // the agent's id.
        let mut waiting_spawn = if let Some(reply) = spawn_reply {
            if let Some(text) = reply.prompt.filter(|text| !text.trim().is_empty()) {
                let text = match reply.parent.as_deref() {
                    Some(parent) => crate::acp::outbox::delegated_prompt(parent, &text),
                    None => text,
                };
                let prompt = agent::Command::Prompt {
                    id: PromptId::new_random(),
                    shell: Vec::new(),
                    images: Vec::new(),
                    text,
                };
                self.deliver_command(prompt, &mut stdin, &mut last_activity, activity.as_ref());
                if let Some(job) = doing.follow(self.pending.in_turn(), &place, &changed) {
                    keep(&keeper, job).await;
                }
            }
            if self.driver == Driver::Acp {
                Some((reply.request, reply.outbox))
            } else {
                answer_spawned(reply.request, &reply.outbox, self.id, &place).await;
                None
            }
        } else {
            None
        };
        let (lines, mut output) = mpsc::channel(QUEUE);
        let pumps = [
            child
                .stdout
                .take()
                .map(|out| tokio::spawn(pump(out, Stream::Out, lines.clone()))),
            child
                .stderr
                .take()
                .map(|err| tokio::spawn(pump(err, Stream::Err, lines.clone()))),
        ];
        drop(lines);
        let mut commands_open = true;
        let mut output_open = true;
        let code = loop {
            let deadline = self
                .next_deadline(Instant::now(), SystemTime::now())
                .map(tokio::time::sleep_until);
            let deadline = async {
                match deadline {
                    Some(sleep) => sleep.await,
                    None => std::future::pending().await,
                }
            };
            // A command for the process, from a window or its wake.
            let input: Option<(String, Option<WakeReason>)> = tokio::select! {
                command = commands.recv(), if commands_open && self.phase == Phase::Running => match command {
                    Some(Command::Line(line)) => Some((line, None)),
                    Some(Command::Wake(wake)) => {
                        self.wake = wake;
                        None
                    }
                    Some(Command::Attach { key, outbox }) => {
                        self.alone_since = None;
                        let turns = self.pending.turns.clone();
                        tell(&outbox, FromDaemon::Started { key, pid, turns }).await;
                        // What it asked meanwhile, asked again.
                        for line in self.pending.lines() {
                            send_line(&outbox, key, Stream::Out, line).await;
                        }
                        if let Some(wake) = &self.wake {
                            tell(&outbox, FromDaemon::Waking { key, at: wake.at, why: wake.why }).await;
                        }
                        shown = Some((key, outbox));
                        None
                    }
                    Some(Command::Detach) => {
                        shown = None;
                        self.alone_since = Some(Instant::now());
                        None
                    }
                    Some(Command::Answer {
                        request_id,
                        digest,
                        decision,
                    }) => {
                        if let Some((command, allowed)) =
                            self.pending.build_answer(&request_id, digest, decision)
                        {
                            self.active = Instant::now();
                            self.deliver_command(
                                command,
                                &mut stdin,
                                &mut last_activity,
                                activity.as_ref(),
                            );
                            if let Some((key, outbox)) = &shown {
                                let resolved = agent::Event::RequestResolved {
                                    request_id,
                                    allowed,
                                };
                                if let Ok(line) = serde_json::to_string(&resolved) {
                                    send_line(outbox, *key, Stream::Out, &line).await;
                                }
                            }
                        }
                        None
                    }
                    Some(Command::Peek { request, outbox }) => {
                        tell(
                            &outbox,
                            FromDaemon::HostedPeek {
                                request,
                                hosted: self.id,
                                steps: self.pending.steps(),
                            },
                        )
                        .await;
                        None
                    }
                    None => {
                        commands_open = false;
                        stdin = None;
                        self.input_closed(Instant::now());
                        None
                    }
                },
                line = output.recv(), if output_open => match line {
                    Some((Stream::Out, line)) => {
                        self.active = Instant::now();
                        match self.driver.decode_output(line) {
                            Decoded::Event { event, wire_line } => {
                                doing.saw(&event);
                                if let Some(job) = place.saw(&event) {
                                    if let snapshots::Job::Renamed { to, .. } = &job {
                                        self.publish_identified(to.clone(), identified.as_ref());
                                    }
                                    keep(&keeper, job).await;
                                }
                                if matches!(event, agent::Event::System(System::Init { .. }))
                                    && let Some((request, outbox)) = waiting_spawn.take()
                                {
                                    answer_spawned(request, &outbox, self.id, &place).await;
                                }
                                self.pending
                                    .saw(self.id, &event, &wire_line, &cwd, self.backend);
                                self.publish_activity(&mut last_activity, activity.as_ref());
                                if let Some(job) = doing.follow(self.pending.in_turn(), &place, &changed) {
                                    keep(&keeper, job).await;
                                }
                                if let Some((key, outbox)) = &shown {
                                    send_line(outbox, *key, Stream::Out, &wire_line).await;
                                }
                            }
                            Decoded::UnreadableRequest {
                                reply_to_process,
                                notice,
                            } => {
                                if !reply_to_process.is_empty() {
                                    self.write(&mut stdin, reply_to_process);
                                }
                                if let Some((key, outbox)) = &shown {
                                    send_line(outbox, *key, Stream::Err, &notice).await;
                                }
                            }
                            Decoded::Log(line) => {
                                if !line.is_empty()
                                    && let Some((key, outbox)) = &shown
                                {
                                    send_line(outbox, *key, Stream::Err, &line).await;
                                }
                            }
                        }
                        None
                    }
                    Some((Stream::Err, line)) => {
                        self.active = Instant::now();
                        if let Some((key, outbox)) = &shown {
                            send_line(outbox, *key, Stream::Err, &line).await;
                        }
                        None
                    }
                    None => {
                        output_open = false;
                        None
                    }
                },
                Some(summary) = turns_changed.recv() => {
                    if let Some((key, outbox)) = &shown {
                        tell(outbox, FromDaemon::TurnChanged { key: *key, summary }).await;
                    }
                    None
                },
                ended = child.wait() => {
                    // Its error output went only to a window showing it; how it ended is kept here.
                    match &ended {
                        Ok(status) => tracing::info!(id = ?self.id, phase = ?self.phase, %status, "a session's process ended"),
                        Err(error) => tracing::warn!(id = ?self.id, phase = ?self.phase, %error, "a session's process ended unseen"),
                    }
                    break ended.ok().and_then(|status| status.code());
                }
                () = deadline => {
                    let now = Instant::now();
                    if let Some(wake) = self.take_due_wake(SystemTime::now()) {
                        Some((wake.line, Some(wake.why)))
                    } else if self.kill_at().is_some_and(|at| at <= now) {
                        self.phase = Phase::Killed;
                        if let Err(error) = child.start_kill() {
                            tracing::warn!(%error, id = ?self.id, "couldn't kill claude");
                        }
                        None
                    } else if self.quiet_end_at().is_some_and(|at| at <= now) {
                        // Alone and quiet for long: ended as a closed input ends it.
                        stdin = None;
                        self.input_closed(now);
                        None
                    } else {
                        // The wake's time was looked at again and hasn't come yet.
                        None
                    }
                }
            };
            let Some((line, woke)) = input else {
                continue;
            };
            self.lines_in += 1;
            self.active = Instant::now();
            let command = match serde_json::from_str::<agent::Command>(&line) {
                Ok(command) => command,
                Err(error) => {
                    tracing::warn!(%error, id = ?self.id, "dropping unreadable command from window");
                    continue;
                }
            };
            let prompt = match &command {
                agent::Command::Prompt { id, .. } => Some(*id),
                agent::Command::Shell { .. }
                | agent::Command::ControlRequest { .. }
                | agent::Command::ControlResponse { .. }
                | agent::Command::Choose { .. }
                | agent::Command::EditQueued { .. }
                | agent::Command::CancelQueued { .. } => None,
            };
            // You go on yourself: what was to wake the session is done.
            if woke.is_none() && prompt.is_some() {
                self.wake = None;
            }
            self.deliver_command(command, &mut stdin, &mut last_activity, activity.as_ref());
            if let Some(job) = doing.follow(self.pending.in_turn(), &place, &changed) {
                keep(&keeper, job).await;
            }
            if let (Some(why), Some(prompt), Some((key, outbox))) = (woke, prompt, &shown) {
                tell(
                    outbox,
                    FromDaemon::Woke {
                        key: *key,
                        why,
                        prompt,
                    },
                )
                .await;
            }
        };
        // What it wrote goes out before its end is told.
        for pump in pumps.into_iter().flatten() {
            if let Err(error) = pump.await {
                tracing::debug!(%error, "an output pump failed");
            }
        }
        while let Some((stream, line)) = output.recv().await {
            if stream == Stream::Out {
                match self.driver.decode_output(line) {
                    Decoded::Event { event, wire_line } => {
                        doing.saw(&event);
                        if let Some(job) = place.saw(&event) {
                            if let snapshots::Job::Renamed { to, .. } = &job {
                                self.publish_identified(to.clone(), identified.as_ref());
                            }
                            keep(&keeper, job).await;
                        }
                        if matches!(event, agent::Event::System(System::Init { .. }))
                            && let Some((request, outbox)) = waiting_spawn.take()
                        {
                            answer_spawned(request, &outbox, self.id, &place).await;
                        }
                        if let Some((key, outbox)) = &shown {
                            send_line(outbox, *key, Stream::Out, &wire_line).await;
                        }
                    }
                    Decoded::UnreadableRequest { notice, .. } => {
                        if let Some((key, outbox)) = &shown {
                            send_line(outbox, *key, Stream::Err, &notice).await;
                        }
                    }
                    Decoded::Log(line) => {
                        if !line.is_empty()
                            && let Some((key, outbox)) = &shown
                        {
                            send_line(outbox, *key, Stream::Err, &line).await;
                        }
                    }
                }
            } else if let Some((key, outbox)) = &shown {
                send_line(outbox, *key, Stream::Err, &line).await;
            }
        }
        if let Some((request, outbox)) = waiting_spawn.take() {
            tell(
                &outbox,
                FromDaemon::Spawned {
                    request,
                    result: Err(StartFailure::Acp(
                        "the session ended before it opened".to_owned(),
                    )),
                },
            )
            .await;
        }
        // A turn the process ended in ends with it.
        if let Some(job) = doing.follow(false, &place, &changed) {
            keep(&keeper, job).await;
        }
        if let Some((key, outbox)) = &shown {
            tell(outbox, FromDaemon::Ended { key: *key, code }).await;
        }
        self
    }

    pub(super) fn publish_activity(
        &self,
        last: &mut SessionActivity,
        updates: Option<&mpsc::UnboundedSender<(HostedId, SessionActivity)>>,
    ) {
        let next = SessionActivity {
            state: self.pending.state(),
            doing: self.pending.doing().to_owned(),
            steps: self.pending.steps_count(),
        };
        if next == *last {
            return;
        }
        *last = next.clone();
        if let Some(tx) = updates
            && tx.send((self.id, next)).is_err()
        {
            tracing::debug!(id = ?self.id, "hub ended before activity update");
        }
    }

    fn publish_identified(
        &self,
        session: SessionId,
        updates: Option<&mpsc::UnboundedSender<(HostedId, SessionId)>>,
    ) {
        if let Some(tx) = updates
            && tx.send((self.id, session)).is_err()
        {
            tracing::debug!(id = ?self.id, "hub ended before session id update");
        }
    }
}

async fn answer_spawned(
    request: ActId,
    outbox: &mpsc::Sender<FromDaemon>,
    hosted: HostedId,
    place: &Place,
) {
    let name = MessagingName::of(&place.session, &place.cwd).to_string();
    tell(
        outbox,
        FromDaemon::Spawned {
            request,
            result: Ok(SpawnedSession {
                hosted,
                session: place.session.clone(),
                name,
            }),
        },
    )
    .await;
}
