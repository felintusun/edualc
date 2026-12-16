//! The ACP adapter (`wartend --agy-adapter`): runs agy or opencode over the Agent Client
//! Protocol for the daemon, in place of `claude`, with the session's inbox for other sessions.

mod agents;
pub(crate) mod brain;
mod inbox;
mod listing;
mod local;
pub(crate) mod outbox;
mod quotas;
mod tool;
pub(crate) mod translate;

pub(crate) use agents::Agent;
pub(crate) use listing::{ExternalSession, ListingError, delete_session, list_sessions};
pub(crate) use quotas::{QuotaError, agy_quotas};

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::PathBuf;

use tokio::io::AsyncWriteExt as _;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::process::ChildStdin;
use tokio::sync::mpsc;

use crate::agent;
use crate::external::agy;
use crate::external::tool_input::StartSessionInput;
use crate::external::wire::{BackgroundTask, System};
use crate::folder::{Folder, FolderError};
use crate::ids::{RequestId, SessionId};
use crate::ipc::{self, ActId, Channel, Deframer, FromDaemon, PROTOCOL, SpawnedSession, ToDaemon};
use crate::link::{NotGreeted, greeted};
use crate::provider::{Conversation, FolderConfiguration, Launch, Origin, SignInWith};
use crate::sessions::{ClaudeHome, MessagingName, same_repository};
use crate::settings::{self, PeerMessages};
use crate::trust;
use agents::on_path;
use listing::resolve_conversation;
use local::{Contained, Ending, Own, ToolListener, ToolWrite};
use outbox::{Job, Outcome, Places, SendArguments};
use quotas::quotas;
use translate::{CallId, Effect, Start, ToolServer, Translator};

/// The first argument that makes this program an ACP session's adapter.
pub const ADAPTER_FLAG: &str = "--agy-adapter";
/// The first argument that makes it the messaging tool an agent starts.
pub const TOOL_FLAG: &str = "--agy-tool";
/// What the loop is told and hasn't heard yet, at most.
const QUEUE: usize = 256;
/// The most one call of the tool may send, as much as a peer may post to the inbox.
const TOOL_CALL_BYTES: u64 = 1024 * 1024;
/// How long the agent gets to end once its input closed, before it is killed.
const GRACE: std::time::Duration = std::time::Duration::from_secs(3);
/// The adapter's command line, as `spawn` writes it.
#[derive(Debug, clap::Parser)]
#[command(name = "wartend --agy-adapter", disable_help_flag = true)]
struct Args {
    /// The agent this adapter serves.
    #[arg(long, value_enum, default_value_t = Agent::Agy)]
    agent: Agent,
    #[arg(long)]
    cwd: PathBuf,
    /// A new session, under this id (or the new id of a forked session).
    #[arg(long = "session-id", value_parser = session_id, conflicts_with = "resume")]
    session_id: Option<SessionId>,
    /// A session to continue.
    #[arg(long, value_parser = session_id, conflicts_with = "fork")]
    resume: Option<SessionId>,
    /// A session to fork into `--session-id`.
    #[arg(long, value_parser = session_id)]
    fork: Option<SessionId>,
    #[arg(long)]
    model: Option<String>,
    /// The session that started this one through `start_session`.
    #[arg(long = "spawned-by")]
    spawned_by: Option<String>,
    /// ISO 639-1 language code when speech output asks the model to reply in its language.
    #[arg(long = "reply-language")]
    reply_language: Option<String>,
}

fn session_id(id: &str) -> Result<SessionId, String> {
    SessionId::try_from(id.to_owned()).map_err(|error| error.to_string())
}

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("{0}")]
    Arguments(#[from] clap::Error),
    #[error("the adapter needs --session-id or --resume")]
    NoSession,
    #[error("{0} has no session {1}")]
    NoConversation(Agent, SessionId),
    #[error("couldn't list {0}'s sessions: {1}")]
    Listing(Agent, #[source] ListingError),
    #[error("continuing {0} sessions isn't supported yet")]
    ResumeNotSupported(Agent),
    #[error("forking {0} sessions isn't supported yet")]
    ForkNotSupported(Agent),
    #[cfg(unix)]
    #[error("no runtime folder (XDG_RUNTIME_DIR)")]
    NoRuntime,
    #[cfg(windows)]
    #[error("couldn't open the pipe for Warte's tool: {0}")]
    ToolPipe(#[source] ipc::Error),
    #[cfg(windows)]
    #[error("couldn't make a random name for the tool's pipe: {0}")]
    Random(#[source] getrandom::Error),
    #[error(
        "no folder of Claude Code's to publish the session's record in ($CLAUDE_CONFIG_DIR or a home folder)"
    )]
    NoClaudeHome,
    #[cfg(unix)]
    #[error("couldn't make the session's folder: {0}")]
    Folder(#[source] std::io::Error),
    #[error("{} isn't on PATH; {}", .0, .0.install_hint())]
    NotOnPath(Agent),
    #[error("couldn't make the job that ends the agent's processes with the session: {0}")]
    Contain(#[source] std::io::Error),
    #[error("couldn't start {0}: {1}")]
    Start(Agent, #[source] std::io::Error),
    #[error("couldn't find this program: {0}")]
    Program(#[source] std::io::Error),
    #[error(transparent)]
    Inbox(#[from] inbox::Error),
    #[error("couldn't run: {0}")]
    Runtime(#[source] std::io::Error),
}

/// Runs the adapter until the window's side closes or the agent ends.
pub fn run_adapter() -> std::process::ExitCode {
    match adapter() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            // The window shows what the adapter says on stderr.
            eprintln!("Warte: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// Runs the messaging tool the agent starts (see [`tool`]).
pub fn run_tool() -> std::process::ExitCode {
    tool::run()
}

fn adapter() -> Result<(), Error> {
    let args = <Args as clap::Parser>::try_parse_from(std::env::args_os().skip(1))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(Error::Runtime)?;
    let adapted = runtime.block_on(adapt(args));
    // Threads of the runtime's still read the agent's pipes where a process it started holds
    // them open (Node behind a launcher killed on Windows), and would hold the adapter's exit,
    // and with it the end of that process, forever.
    runtime.shutdown_background();
    adapted
}

/// Returns how you want other sessions' messages let in, as the settings say now. Settings
/// that can't be read ask about each new sender, so that nobody comes in unasked.
fn peer_messages() -> PeerMessages {
    match settings::load() {
        Ok(settings) => settings.peer_messages,
        Err(error) => {
            tracing::warn!(%error, "the settings can't be read: asking about each new sender");
            PeerMessages::AskEachSender
        }
    }
}

/// Returns the reply language currently configured for speech output, if `config.toml` can be
/// read cleanly; `Err` preserves the session's existing reply language instead of clearing it.
async fn live_reply_language() -> Option<Option<crate::tts::SpeechLanguage>> {
    tokio::task::spawn_blocking(|| {
        settings::load()
            .ok()
            .map(|loaded| loaded.tts_reply_language())
    })
    .await
    .ok()
    .flatten()
}

/// What the loop is told.
#[derive(Debug)]
enum Heard {
    Window(Option<String>),
    Agent(Option<String>),
    AgentLog(String),
    /// Another session's message, and whether you want each new sender asked about.
    Peer(inbox::IncomingPost, PeerMessages),
    Tool(CallId, tool::Request, ToolWrite),
    /// A background tool call's answer, ready to send back to the tool, plus a newly spawned
    /// peer's messaging name to let in.
    ToolDone(CallId, tool::Answer, Option<String>),
    Quotas(Option<RequestId>, Result<agy::Quotas, QuotaError>),
}

async fn adapt(args: Args) -> Result<(), Error> {
    let Args {
        agent,
        cwd,
        session_id,
        resume,
        fork,
        model,
        spawned_by,
        reply_language,
    } = args;
    let (id, start) = starting(agent, session_id, resume, fork).await?;
    // The name the daemon knows the session by, as it names Claude Code's (see `spawn`).
    let name = MessagingName::of(&id, &cwd);
    let own = Own::make(agent)?;
    let tools = ToolListener::bind(&own)?;
    let claude = ClaudeHome::of_user().ok_or(Error::NoClaudeHome)?;
    let inbox = inbox::Inbox::open(&claude, agent, &id, &cwd, &name)?;
    tracing::info!(inbox = %inbox.socket().display(), %name, "the session's inbox is open");
    let program = on_path(agent.program()).ok_or(Error::NotOnPath(agent))?;
    // Held until the adapter ends: on Windows the agent's processes end with it, unless the
    // agent ended by itself.
    let contained = Contained::agents().map_err(Error::Contain)?;
    let mut process = agent
        .start(&program, &cwd)
        .map_err(|source| Error::Start(agent, source))?;
    let program = std::env::current_exe().map_err(Error::Program)?;
    let allow_spawn = spawned_by.is_none();
    let mut translator = Translator::new(
        agent,
        id.clone(),
        cwd.clone(),
        start.clone(),
        model,
        ToolServer {
            program,
            socket: own.tool(),
            allow_spawn,
        },
    );
    if agent == Agent::Agy && matches!(start, Start::New) {
        translator.set_initial_mode(crate::files::agy_startup_mode());
    }
    if let Some(parent) = spawned_by {
        translator.let_sender_in(parent);
    }
    translator.set_reply_language(
        reply_language
            .as_deref()
            .and_then(crate::tts::SpeechLanguage::from_iso_code),
    );

    let (heard, mut hearing) = mpsc::channel::<Heard>(QUEUE);
    let mut agent_in = process.stdin.take();
    if let Some(said) = process.stdout.take() {
        tokio::spawn(hear_lines(said, heard.clone(), |line| {
            Some(Heard::Agent(line))
        }));
    }
    if let Some(logged) = process.stderr.take() {
        tokio::spawn(hear_lines(logged, heard.clone(), |line| {
            line.map(Heard::AgentLog)
        }));
    }
    tokio::spawn(hear_lines(tokio::io::stdin(), heard.clone(), |line| {
        Some(Heard::Window(line))
    }));
    let (posted, posts) = mpsc::channel::<inbox::IncomingPost>(QUEUE);
    tokio::spawn(hear_posts(posts, heard.clone()));
    tokio::spawn(hear_tool_calls(tools, heard.clone()));
    let mut out = Out {
        window: tokio::io::stdout(),
        agent: agent_in.take(),
        program: agent,
        inbox,
        places: Places::of_user(&claude),
        claude,
        cwd,
        calls: HashMap::new(),
        name,
        allow_spawn,
        tasks: Vec::new(),
        heard,
    };
    let started = translator.start();
    out.carry_out(&mut translator, started).await;
    // Told to end, it ends as when its input closes, and takes its files away.
    let mut ending = Ending::listen().map_err(Error::Runtime)?;
    // Once the window's side closed, when the agent has had its while to end: Cursor's CLI
    // (2026.12.10) doesn't end as its input closes, and its output would never end the loop.
    let mut agent_due: Option<tokio::time::Instant> = None;
    let mut waited = false;
    loop {
        let said = tokio::select! {
            () = ending.told() => break,
            () = out.inbox.take(&posted) => continue,
            () = tokio::time::sleep_until(agent_due.unwrap_or_else(tokio::time::Instant::now)),
                if agent_due.is_some() => {
                waited = true;
                break;
            }
            said = hearing.recv() => said,
        };
        let Some(said) = said else { break };
        if matches!(said, Heard::Window(None)) {
            if agent_due.is_none() {
                agent_due = Some(tokio::time::Instant::now() + GRACE);
            }
            // Tell agents that advertise `session/close` to end the session cleanly (stopping
            // subagents and flushing state) before closing stdin.
            let closing = translator.closing();
            out.carry_out(&mut translator, closing).await;
            out.agent = None;
            continue;
        }
        if let Heard::ToolDone(call, answer, spawned_peer) = said {
            if let Some(peer) = spawned_peer {
                translator.let_sender_in(peer);
            }
            translator.tool_told(call, &answer);
            out.answer(call, answer).await;
            out.sync_status(&translator);
            continue;
        }
        if matches!(said, Heard::Window(Some(_)))
            && let Some(language) = live_reply_language().await
        {
            // Re-read the live speech reply language off the async loop so switching language in
            // Settings applies on the next turn without blocking or clearing on transient errors.
            translator.set_reply_language(language);
        }
        let ControlFlow::Continue(effects) = out.heard(&mut translator, said) else {
            break;
        };
        out.carry_out(&mut translator, effects).await;
    }
    // Its input closed, the agent ends; one that doesn't within a while is killed.
    drop(out);
    let grace = if waited {
        std::time::Duration::ZERO
    } else {
        GRACE
    };
    let ended = match tokio::time::timeout(grace, process.wait()).await {
        // It ended by itself: `contained`, dropped as the adapter ends, lets what it left
        // running on purpose go on.
        Ok(ended) => ended,
        Err(_late) => {
            if let Err(error) = process.start_kill() {
                tracing::warn!(%error, %agent, "couldn't kill the agent");
            }
            contained.end_with_adapter();
            process.wait().await
        }
    };
    tracing::info!(?ended, %agent, "the agent ended");
    drop(own);
    Ok(())
}

/// Returns the session's id and how it starts: new with `session_id`, a fork of `fork`, or
/// `resume` continued.
async fn starting(
    agent: Agent,
    session_id: Option<SessionId>,
    resume: Option<SessionId>,
    fork: Option<SessionId>,
) -> Result<(SessionId, Start), Error> {
    match (session_id, resume, fork) {
        (Some(id), None, None) => Ok((id, Start::New)),
        (Some(id), None, Some(of)) => {
            if !agent.can_fork() {
                return Err(Error::ForkNotSupported(agent));
            }
            let conversation = resolve_conversation(agent, &of)
                .await
                .map_err(|source| Error::Listing(agent, source))?
                .ok_or(Error::NoConversation(agent, of))?;
            Ok((id, Start::Fork(conversation)))
        }
        (None, Some(id), None) => {
            if !agent.loads_sessions() {
                return Err(Error::ResumeNotSupported(agent));
            }
            let conversation = resolve_conversation(agent, &id)
                .await
                .map_err(|source| Error::Listing(agent, source))?
                .ok_or_else(|| Error::NoConversation(agent, id.clone()))?;
            let start = match agent {
                Agent::Agy => Start::Resume(conversation),
                // Their histories Warte doesn't read: `session/load` replays them.
                Agent::Opencode | Agent::Cursor => Start::ResumeReplay(conversation),
            };
            Ok((id, start))
        }
        _ => Err(Error::NoSession),
    }
}

/// Tells the loop each line `read` gives, and its end, as `heard_as` makes them; `None` from
/// it tells nothing.
async fn hear_lines<Read>(
    read: Read,
    heard: mpsc::Sender<Heard>,
    heard_as: impl Fn(Option<String>) -> Option<Heard>,
) where
    Read: tokio::io::AsyncRead + Unpin,
{
    let mut lines = BufReader::new(read).lines();
    loop {
        // An input that fails to read has ended.
        let line = lines.next_line().await.ok().flatten();
        let ended = line.is_none();
        if let Some(said) = heard_as(line)
            && heard.send(said).await.is_err()
        {
            tracing::debug!("the adapter's loop ended before its input did");
            return;
        }
        if ended {
            return;
        }
    }
}

/// Tells the loop each post to the session's inbox, with how you want new senders let in as
/// the settings say when it comes.
async fn hear_posts(mut posts: mpsc::Receiver<inbox::IncomingPost>, heard: mpsc::Sender<Heard>) {
    while let Some(post) = posts.recv().await {
        let peer_messages = tokio::task::spawn_blocking(peer_messages)
            .await
            .unwrap_or(PeerMessages::AskEachSender);
        if heard.send(Heard::Peer(post, peer_messages)).await.is_err() {
            return;
        }
    }
}

/// Tells the loop each call of Warte's tool, numbered as they come, with where its answer
/// goes.
async fn hear_tool_calls(tools: ToolListener, heard: mpsc::Sender<Heard>) {
    let mut next = 0;
    loop {
        let (read, write) = match tools.accept().await {
            Ok(call) => call,
            Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {
                tracing::warn!(%error, "the tool's pipe closed: its calls go unheard");
                return;
            }
            Err(error) => {
                tracing::debug!(%error, "a call of the tool that didn't come through");
                continue;
            }
        };
        next += 1;
        let call = CallId(next);
        let heard = heard.clone();
        tokio::spawn(async move {
            let mut line = String::new();
            let read = BufReader::new(read.take(TOOL_CALL_BYTES))
                .read_line(&mut line)
                .await;
            match read.ok().and_then(|_| serde_json::from_str(&line).ok()) {
                Some(request) => {
                    if heard.send(Heard::Tool(call, request, write)).await.is_err() {
                        tracing::debug!("a tool call after the adapter's loop ended");
                    }
                }
                None => tracing::debug!("a tool call that isn't one"),
            }
        });
    }
}

/// Where the translator's effects go.
#[derive(Debug)]
struct Out {
    window: tokio::io::Stdout,
    agent: Option<ChildStdin>,
    /// Which agent it is.
    program: Agent,
    /// Where other sessions post to this one, under the session's id and name.
    inbox: inbox::Inbox,
    /// Where the running sessions' records and inboxes are, for the messaging tool.
    places: Places,
    /// Claude Code's folder, for checking folder trust when starting a Claude Code session.
    claude: ClaudeHome,
    /// The folder the session works in.
    cwd: PathBuf,
    /// The tool's calls waiting for their answer.
    calls: HashMap<CallId, ToolWrite>,
    /// The session's name for messaging, which the messages it sends come from.
    name: MessagingName,
    /// Whether this session is permitted to start further sessions.
    allow_spawn: bool,
    /// The subagents last told to the window.
    tasks: Vec<BackgroundTask>,
    /// Where what is asked in the background comes back to the loop.
    heard: mpsc::Sender<Heard>,
}

impl Out {
    /// Gives the translator what the loop heard, and returns what it says to do; `Break` once
    /// the agent has ended.
    fn heard(&mut self, translator: &mut Translator, said: Heard) -> ControlFlow<(), Vec<Effect>> {
        let effects = match said {
            Heard::Window(Some(line)) => translator.window_said(&line),
            Heard::Window(None) => {
                // The daemon closed the session's input: the agent's goes too, and it ends.
                self.agent = None;
                Vec::new()
            }
            Heard::Agent(Some(line)) => translator.agent_said(&line),
            Heard::Agent(None) => return ControlFlow::Break(()),
            Heard::AgentLog(line) => {
                eprintln!("{}: {line}", self.program);
                Vec::new()
            }
            Heard::Peer(post, peer_messages) => {
                translator.peer(post.content, post.verified_sender.as_deref(), peer_messages)
            }
            Heard::Tool(call, request, write) => {
                self.calls.insert(call, write);
                match request {
                    tool::Request::Send { to, message } => {
                        translator.tool_called(call, to, message)
                    }
                    tool::Request::List => translator.listing_asked(call),
                    tool::Request::StartSession {
                        backend,
                        cwd,
                        model,
                        prompt,
                    } => translator.start_session_asked(
                        call,
                        StartSessionInput {
                            backend,
                            cwd,
                            model,
                            prompt,
                        },
                    ),
                }
            }
            Heard::ToolDone(..) => Vec::new(),
            Heard::Quotas(request, told) => translator.quotas_told(request, told),
        };
        ControlFlow::Continue(effects)
    }

    /// Does what the translator said. What the tool is answered goes back to the translator,
    /// as the agent tells nothing of an MCP tool's result.
    async fn carry_out(&mut self, translator: &mut Translator, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::ToAgent(message) => match message.to_line() {
                    Ok(line) => {
                        if let Some(agent) = self.agent.as_mut()
                            && write_line(agent, &line).await.is_err()
                        {
                            tracing::debug!("the agent's input closed");
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "a line for the agent that can't be written: not sent");
                    }
                },
                Effect::ToWindow(event) => self.tell(&event).await,
                Effect::Named(id) => self.named(&id),
                Effect::Send {
                    call,
                    to,
                    message,
                    class,
                } => {
                    let told = self
                        .carried(Job::Send(SendArguments { to, message, class }))
                        .await;
                    translator.tool_told(call, &told);
                    self.answer(call, told).await;
                }
                Effect::List(call) => {
                    let told = self.carried(Job::List).await;
                    translator.tool_told(call, &told);
                    self.answer(call, told).await;
                }
                Effect::StartSession { call, input } => self.start_session(call, input),
                Effect::AnswerTool { call, answer } => self.answer(call, answer).await,
                Effect::Subagents { conversation } => self.subagents(conversation).await,
                Effect::Quotas { request } => self.ask_quotas(request),
            }
        }
        self.sync_status(translator);
    }

    /// Publishes the session's current live status in its inbox record when it changes.
    fn sync_status(&mut self, translator: &Translator) {
        if let Err(error) = self.inbox.set_status(translator.status()) {
            tracing::warn!(%error, "couldn't update the session's live status");
        }
    }

    /// Asks the daemon to start a detached session in the background; the answer comes back
    /// to the loop.
    fn start_session(&self, call: CallId, input: StartSessionInput) {
        if !self.allow_spawn {
            let heard = self.heard.clone();
            let told = tool::Answer {
                text: "Sessions started by another session cannot start further sessions."
                    .to_owned(),
                error: true,
            };
            tokio::spawn(async move {
                if heard.send(Heard::ToolDone(call, told, None)).await.is_err() {
                    tracing::debug!("a start_session refusal finished after the adapter ended");
                }
            });
            return;
        }
        let default_cwd = self.cwd.clone();
        let claude = self.claude.clone();
        let caller = self.name.to_string();
        let heard = self.heard.clone();
        tokio::spawn(async move {
            let answer = tokio::task::spawn_blocking(move || {
                spawn_in_daemon(&claude, &default_cwd, caller, input)
            })
            .await
            .unwrap_or_else(|error| Err(SpawnSessionError::Task(error)));
            let (told, spawned_peer) = match answer {
                Ok((program, cwd, spawned)) => {
                    let peer = spawned.name.clone();
                    (
                        tool::Answer {
                            text: format!(
                                "Started {program} session in {}.\nName: {}\nSession ID: {}\nUse \
                                 send_message with to={:?} to talk to it.",
                                cwd.display(),
                                spawned.name,
                                spawned.session,
                                spawned.name,
                            ),
                            error: false,
                        },
                        Some(peer),
                    )
                }
                Err(error) => (
                    tool::Answer {
                        text: error.to_string(),
                        error: true,
                    },
                    None,
                ),
            };
            if heard
                .send(Heard::ToolDone(call, told, spawned_peer))
                .await
                .is_err()
            {
                tracing::debug!("a start_session finished after the adapter's loop ended");
            }
        });
    }

    /// Asks the agent for its plan's quotas in the background; the answer comes back to the
    /// loop.
    fn ask_quotas(&self, request: Option<RequestId>) {
        let agent = self.program;
        let cwd = self.cwd.clone();
        let heard = self.heard.clone();
        tokio::spawn(async move {
            let told = quotas(agent, cwd).await;
            if heard.send(Heard::Quotas(request, told)).await.is_err() {
                tracing::debug!("the plan's quotas came after the adapter's loop ended");
            }
        });
    }

    /// Sends an event to the window, through the daemon.
    async fn tell(&mut self, event: &agent::Event) {
        match serde_json::to_string(event) {
            Ok(line) => {
                if write_line(&mut self.window, &line).await.is_err() {
                    tracing::debug!("the window's side closed");
                }
            }
            Err(error) => {
                tracing::warn!(%error, "an event for the window that can't be written: not sent");
            }
        }
    }

    /// Tells the window the subagents the agent keeps for `conversation`, if they changed.
    async fn subagents(&mut self, conversation: String) {
        let Ok(conversation) = SessionId::try_from(conversation) else {
            tracing::debug!("a conversation id that isn't agy's: no subagents read");
            return;
        };
        let tasks = brain::tasks(&conversation);
        if tasks != self.tasks {
            self.tasks.clone_from(&tasks);
            self.tell(&agent::Event::System(System::BackgroundTasksChanged {
                tasks,
            }))
            .await;
        }
    }

    /// Carries out a call of Warte's tool (see [`outbox::carry_out`]).
    async fn carried(&self, job: Job) -> tool::Answer {
        let sender = self.name.clone();
        let places = self.places.clone();
        let carried =
            tokio::task::spawn_blocking(move || outbox::carry_out(&places, &sender, &job))
                .await
                .unwrap_or(Outcome::Refused(outbox::Refusal::Failed));
        let (text, error) = carried.told();
        tool::Answer { text, error }
    }

    async fn answer(&mut self, call: CallId, answer: tool::Answer) {
        let Some(mut write) = self.calls.remove(&call) else {
            return;
        };
        let line = match serde_json::to_string(&answer) {
            Ok(line) => line,
            Err(error) => {
                // Dropping the socket ends the call, which the tool then reports as failed.
                tracing::warn!(%error, "an answer for the tool that can't be written: not sent");
                return;
            }
        };
        if write_line(&mut write, &line).await.is_err() {
            tracing::debug!("the tool's call went away");
        }
    }

    /// Renames the session to the agent's id: its record says so, with the name that id gives
    /// it, for other sessions and the running list.
    fn named(&mut self, id: &SessionId) {
        self.name = MessagingName::of(id, &self.cwd);
        if let Err(error) = self.inbox.rename(id, &self.name) {
            tracing::warn!(%error, "couldn't publish the session under the agent's id");
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum SpawnSessionError {
    #[error(transparent)]
    Folder(#[from] FolderError),
    #[error(
        "start_session stays within this project and its git worktrees; {} is outside {}",
        target.display(),
        allowed.display()
    )]
    OutsideProject { target: PathBuf, allowed: PathBuf },
    #[error(
        "{} isn't trusted in Warte, and {} has no option to start without its settings",
        folder.display(),
        backend.program()
    )]
    Untrusted {
        backend: crate::provider::Backend,
        folder: PathBuf,
    },
    #[error("couldn't reach Warte's daemon: {0}")]
    Ipc(#[from] ipc::Error),
    #[error(transparent)]
    Greet(#[from] NotGreeted),
    #[error("{0}")]
    Start(#[from] ipc::StartFailure),
    #[error("Warte's daemon ended before starting the session")]
    Closed,
    #[error("Warte failed while starting the session: {0}")]
    Task(#[source] tokio::task::JoinError),
}

/// Connects to the running daemon and asks it to start a detached session within the caller's
/// project or git worktrees.
fn spawn_in_daemon(
    claude: &ClaudeHome,
    default_cwd: &std::path::Path,
    parent: String,
    input: StartSessionInput,
) -> Result<(&'static str, PathBuf, SpawnedSession), SpawnSessionError> {
    let cwd = Folder::at(input.cwd.unwrap_or_else(|| default_cwd.to_path_buf()))?.into_path();
    if !same_repository(default_cwd, &cwd) {
        return Err(SpawnSessionError::OutsideProject {
            target: cwd,
            allowed: default_cwd.to_path_buf(),
        });
    }
    let folder = ipc::Folder::open()?;
    let mut channel = Channel::connect(&folder)?;
    let mut deframer = Deframer::default();
    channel.send(&ToDaemon::Hello { protocol: PROTOCOL })?;
    let hello = channel.recv(&mut deframer)?;
    let hosted = channel.recv(&mut deframer)?;
    let greeting = greeted(hello, hosted)?;
    let trusted = greeting
        .settings
        .as_ref()
        .is_ok_and(|settings| trust::trusted_in_warte(&cwd, settings))
        || trust::accepted_in_terminal(claude, &cwd);
    let folder_configuration =
        if !input.backend.capabilities(SignInWith::Account).folder_trust || trusted {
            FolderConfiguration::Read
        } else if input.backend.skips_folder_settings() {
            FolderConfiguration::Skipped
        } else {
            return Err(SpawnSessionError::Untrusted {
                backend: input.backend,
                folder: cwd,
            });
        };
    let request = ActId::default().next();
    let launch = Launch {
        backend: input.backend,
        cwd: cwd.clone(),
        conversation: Conversation::New(SessionId::new_random()),
        model: input.model,
        folder_configuration,
        sign_in: SignInWith::Account,
        origin: Origin::Session { parent },
        reply_language: None,
    };
    channel.send(&ToDaemon::Spawn {
        request,
        launch,
        prompt: input.prompt,
    })?;
    loop {
        match channel.recv(&mut deframer)? {
            FromDaemon::Spawned {
                request: answered,
                result,
            } if answered == request => {
                return Ok((input.backend.program(), cwd, result?));
            }
            FromDaemon::ShuttingDown => return Err(SpawnSessionError::Closed),
            FromDaemon::Hello { .. }
            | FromDaemon::Started { .. }
            | FromDaemon::Failed { .. }
            | FromDaemon::Output { .. }
            | FromDaemon::Ended { .. }
            | FromDaemon::Done { .. }
            | FromDaemon::Trusted { .. }
            | FromDaemon::ClaudeTrust { .. }
            | FromDaemon::Hosted(_)
            | FromDaemon::HostedPeek { .. }
            | FromDaemon::Refused { .. }
            | FromDaemon::Answer { .. }
            | FromDaemon::OverviewChunk { .. }
            | FromDaemon::Lines { .. }
            | FromDaemon::Changed(_)
            | FromDaemon::SettingsNotKept(_)
            | FromDaemon::SettingsRead(_)
            | FromDaemon::ApiKeyStored { .. }
            | FromDaemon::Created { .. }
            | FromDaemon::TurnChanged { .. }
            | FromDaemon::Spawned { .. }
            | FromDaemon::Waking { .. }
            | FromDaemon::Woke { .. }
            | FromDaemon::Invited { .. } => {}
        }
    }
}

async fn write_line(
    to: &mut (impl tokio::io::AsyncWrite + Unpin),
    line: &impl std::fmt::Display,
) -> std::io::Result<()> {
    to.write_all(format!("{line}\n").as_bytes()).await?;
    to.flush().await
}

#[cfg(unix)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_load_and_fork_according_to_capabilities() {
        assert!(Agent::Opencode.loads_sessions());
        assert!(Agent::Opencode.can_fork());
        assert!(Agent::Agy.loads_sessions());
        assert!(Agent::Agy.can_fork());
        assert!(Agent::Cursor.loads_sessions());
        assert!(!Agent::Cursor.can_fork());
    }
}
