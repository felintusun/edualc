//! A native window's line to wartend over the network (the Android app's): a WebSocket over TLS
//! with wartend's certificate pinned, reached again when the network comes back.

use std::net::SocketAddr;
use std::time::Duration;

use async_channel::{Receiver, Sender};
use futures_util::SinkExt as _;
use futures_util::stream::{SplitSink, SplitStream};
use tokio::io::{ReadHalf, WriteHalf};
use tokio_tungstenite::tungstenite::Message;

use crate::app::Event;
use crate::ids::SessionId;
use crate::ipc::pairing::{Endpoint, Invitation, Server};
use crate::ipc::{
    self, ActId, Answer, Deframer, DeviceName, FromDaemon, Join, PROTOCOL, Read, ShortCode,
    ToDaemon, bluetooth, stream, ws,
};
use crate::link::{self, Greeting, Inbox, Link, NotGreeted, QUEUE};
use crate::sessions::Saved;

/// How often the window pings wartend, and how long a line that says nothing, not even a pong
/// to wartend's pings, is taken to be alive.
const PING: Duration = Duration::from_secs(15);
const SILENT: Duration = Duration::from_secs(45);
/// How long wartend may take to greet a window once its line is open.
const GREETING: Duration = Duration::from_secs(10);
/// How long wartend may take to answer what a window asks before it opens (`Connected::ask`).
const ANSWER: Duration = Duration::from_secs(30);
/// How long the window waits before reaching wartend again, first and at most.
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LAST_RETRY: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Line(#[from] ws::Error),
    #[error(transparent)]
    Stream(#[from] stream::Error),
    #[error("couldn't start the window's line to wartend: {0}")]
    Runtime(#[source] std::io::Error),
    #[error(transparent)]
    Ungreeted(#[from] NotGreeted),
    #[error("wartend answered another question")]
    Unanswered,
    #[error("this machine has no name to join wartend by")]
    Unnamed,
}

impl Error {
    /// Returns whether reaching wartend again could go otherwise: not if it refused the
    /// window's token or version, or shows another certificate.
    fn passes(&self) -> bool {
        match self {
            Self::Line(
                ws::Error::Token
                | ws::Error::CodeRefused
                | ws::Error::Pairing(_)
                | ws::Error::Version(_)
                | ws::Error::Certificate(_),
            )
            | Self::Stream(
                stream::Error::Certificate(_)
                | stream::Error::Unsupported
                | stream::Error::CodeRefused
                | stream::Error::Pairing(_)
                | stream::Error::Refused,
            )
            | Self::Ungreeted(_)
            | Self::Unnamed => false,
            Self::Line(_) | Self::Stream(_) | Self::Runtime(_) | Self::Unanswered => true,
        }
    }
}

/// TLS over Bluetooth RFCOMM.
type BluetoothLine = tokio_rustls::client::TlsStream<bluetooth::RfcommStream>;

/// An open line to wartend: a WebSocket over TLS, or TLS over Bluetooth RFCOMM. Each is held
/// split, as it is carried: the window reads while it writes.
#[derive(Debug)]
enum Transport {
    Ws {
        writing: SplitSink<ws::Line, Message>,
        reading: SplitStream<ws::Line>,
    },
    Stream {
        writing: WriteHalf<BluetoothLine>,
        reading: ReadHalf<BluetoothLine>,
        buffer: Vec<u8>,
    },
}

impl Transport {
    fn ws(line: ws::Line) -> Self {
        let (writing, reading) = futures_util::StreamExt::split(line);
        Self::Ws { writing, reading }
    }

    fn stream(line: BluetoothLine) -> Self {
        let (reading, writing) = tokio::io::split(line);
        Self::Stream {
            writing,
            reading,
            buffer: vec![0; stream::READ_BUFFER],
        }
    }

    async fn send(&mut self, message: &ToDaemon) -> Result<(), Error> {
        match self {
            Self::Ws { writing, .. } => Ok(ws::send(writing, message).await?),
            Self::Stream { writing, .. } => Ok(stream::send(writing, message).await?),
        }
    }

    async fn recv(&mut self, deframer: &mut Deframer<FromDaemon>) -> Result<FromDaemon, Error> {
        match self {
            Self::Ws { reading, .. } => Ok(ws::recv(reading, deframer).await?),
            Self::Stream {
                reading, buffer, ..
            } => Ok(stream::recv(reading, deframer, buffer).await?),
        }
    }
}

/// A line to wartend, greeted, its thread not started yet.
#[derive(Debug)]
pub struct Connected {
    runtime: tokio::runtime::Runtime,
    socket: Transport,
    deframer: Deframer<FromDaemon>,
    /// What wartend tells as the window connects.
    pub greeting: Greeting,
    addresses: Vec<SocketAddr>,
    server: Server,
    /// What wartend said while the window waited for an answer (`ask`), for the app, in order.
    early: Vec<FromDaemon>,
}

/// A greeted line ready to be started with [`Ready::run`], its [`Greeting`] already taken.
#[derive(Debug)]
pub struct Ready {
    runtime: tokio::runtime::Runtime,
    socket: Transport,
    deframer: Deframer<FromDaemon>,
    addresses: Vec<SocketAddr>,
    server: Server,
    early: Vec<FromDaemon>,
}

impl Connected {
    /// Splits off the [`Greeting`] so the caller can inspect it before starting the line thread.
    #[must_use]
    pub fn into_ready(self) -> (Ready, Greeting) {
        (
            Ready {
                runtime: self.runtime,
                socket: self.socket,
                deframer: self.deframer,
                addresses: self.addresses,
                server: self.server,
                early: self.early,
            },
            self.greeting,
        )
    }

    /// Asks wartend where it keeps session `id`'s transcript, and the folder the session was
    /// started in if that is known, for a window that goes on with it.
    pub fn saved(&mut self, id: &SessionId) -> Result<Saved, Error> {
        let Answer::Saved(saved) = self.ask(Read::Saved(id.clone()))? else {
            return Err(Error::Unanswered);
        };
        Ok(saved)
    }

    /// Asks wartend to read something, and waits for its answer, up to [`ANSWER`]: before the
    /// app runs, for where it is to work, which is on wartend's machine. A line gone silent
    /// meanwhile isn't waited on for ever.
    pub fn ask(&mut self, read: Read) -> Result<Answer, Error> {
        let request = ActId::default();
        let Self {
            runtime,
            socket,
            deframer,
            early,
            server,
            ..
        } = self;
        let asked = async {
            socket.send(&ToDaemon::Read { request, read }).await?;
            loop {
                match socket.recv(deframer).await? {
                    FromDaemon::Answer {
                        request: answered,
                        answer,
                    } if answered == request => return Ok::<_, Error>(answer),
                    message @ (FromDaemon::Hello { .. }
                    | FromDaemon::Started { .. }
                    | FromDaemon::Failed { .. }
                    | FromDaemon::Output { .. }
                    | FromDaemon::Ended { .. }
                    | FromDaemon::Done { .. }
                    | FromDaemon::Trusted { .. }
                    | FromDaemon::Hosted(_)
                    | FromDaemon::ShuttingDown
                    | FromDaemon::Refused { .. }
                    | FromDaemon::Answer { .. }
                    | FromDaemon::Lines { .. }
                    | FromDaemon::Changed(_)
                    | FromDaemon::ApiKeyStored { .. }
                    | FromDaemon::ClaudeTrust { .. }
                    | FromDaemon::OverviewChunk { .. }
                    | FromDaemon::SettingsNotKept(_)
                    | FromDaemon::SettingsRead(_)
                    | FromDaemon::Created { .. }
                    | FromDaemon::TurnChanged { .. }
                    | FromDaemon::Spawned { .. }
                    | FromDaemon::HostedPeek { .. }
                    | FromDaemon::Waking { .. }
                    | FromDaemon::Woke { .. }
                    | FromDaemon::Invited { .. }) => early.push(message),
                }
            }
        };
        runtime.block_on(async {
            tokio::time::timeout(ANSWER, asked)
                .await
                .map_err(|_late| Error::from(ws::Error::Slow(server.authority())))?
        })
    }
}

/// Connects to `server`. Blocking: on a thread of the window's own.
pub fn connect(server: &Server) -> Result<Connected, Error> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(Error::Runtime)?;
    let (addresses, socket, deframer, greeting) = runtime.block_on(async {
        let addresses = match server {
            Server::Paired(_) | Server::Demo(_) => ws::lookup(server).await?,
            Server::Bluetooth(_) => Vec::new(),
        };
        let (socket, deframer, greeting) = greet(server, &addresses).await?;
        Ok::<_, Error>((addresses, socket, deframer, greeting))
    })?;
    Ok(Connected {
        runtime,
        socket,
        deframer,
        greeting,
        addresses,
        server: server.clone(),
        early: Vec::new(),
    })
}

/// Joins wartend, by this machine's name, with the code `invitation` holds, and returns the
/// server to reach it by from then on. Blocking: on a thread of the window's own.
///
/// # Errors
///
/// `CodeRefused` of [`ws::Error`] or [`stream::Error`] if wartend didn't take the code,
/// [`Error::Unnamed`] if this machine has no name to join by, and as [`connect`] fails
/// otherwise.
pub fn join(invitation: Invitation) -> Result<Server, Error> {
    let name = DeviceName::of_this_machine().ok_or(Error::Unnamed)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(Error::Runtime)?;
    let join = Join {
        protocol: PROTOCOL,
        code: invitation.code.clone(),
        name,
    };
    let joined = runtime.block_on(async {
        match &invitation.endpoint {
            Endpoint::Network { host, port } => {
                Ok::<_, Error>(ws::join(host, *port, invitation.fingerprint, join).await?)
            }
            Endpoint::Bluetooth(address) => {
                let rfcomm = bluetooth::connect(*address).await?;
                Ok(stream::join(rfcomm, *address, invitation.fingerprint, join).await?)
            }
        }
    })?;
    Ok(invitation.joined(joined))
}

/// Pairs with the wartend at `endpoint` with the short code `code`, by this machine's name, and
/// returns the server to reach it by from then on. Blocking: on a thread of the window's own.
///
/// # Errors
///
/// `Pairing` of [`ws::Error`] or [`stream::Error`] if wartend didn't take the code or doesn't
/// know it, [`Error::Unnamed`] if this machine has no name to join by, and as [`connect`]
/// fails otherwise.
pub fn pair(endpoint: Endpoint, code: &ShortCode) -> Result<Server, Error> {
    let name = DeviceName::of_this_machine().ok_or(Error::Unnamed)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(Error::Runtime)?;
    let (joined, fingerprint) = runtime.block_on(async {
        match &endpoint {
            Endpoint::Network { host, port } => {
                Ok::<_, Error>(ws::pair(host, *port, code, name).await?)
            }
            Endpoint::Bluetooth(address) => {
                let rfcomm = bluetooth::connect(*address).await?;
                Ok(stream::pair(rfcomm, *address, code, name).await?)
            }
        }
    })?;
    Ok(endpoint.joined(fingerprint, joined))
}

/// Lists OS-paired Bluetooth machines currently advertising `wartend`'s RFCOMM service.
/// Blocking: call off the UI thread.
///
/// # Errors
///
/// Fails if Bluetooth discovery isn't supported on this platform or the system Bluetooth service
/// can't be reached.
pub fn discover_bluetooth() -> Result<Vec<bluetooth::FoundDevice>, Error> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(Error::Runtime)?;
    Ok(runtime.block_on(bluetooth::discover())?)
}

/// Goes through the handshakes and the token, then takes the hello and the sessions wartend
/// runs, which come first. Each step is bounded in time, so that a line that opens and then
/// says nothing, as when the network changes just then, is given up rather than waited on.
async fn greet(
    server: &Server,
    addresses: &[SocketAddr],
) -> Result<(Transport, Deframer<FromDaemon>, Greeting), Error> {
    let mut socket = match server {
        Server::Paired(_) | Server::Demo(_) => Transport::ws(ws::connect(server, addresses).await?),
        Server::Bluetooth(pairing) => {
            let rfcomm = bluetooth::connect(pairing.address).await?;
            Transport::stream(stream::connect(rfcomm, pairing).await?)
        }
    };
    let mut deframer = Deframer::default();
    let greeted = async {
        socket.send(&ToDaemon::Hello { protocol: PROTOCOL }).await?;
        let hello = match socket.recv(&mut deframer).await {
            Ok(hello) => hello,
            // A wartend of another version may speak otherwise. One that only hangs up, or a
            // line that breaks, is the network's doing (wartend refuses another version before
            // the line opens, HTTP 409): reached again, not given up on for good.
            Err(
                Error::Line(ws::Error::Frame(ipc::Error::Unreadable(_)))
                | Error::Stream(stream::Error::Frame(ipc::Error::Unreadable(_))),
            ) => {
                return Err(NotGreeted::Version.into());
            }
            Err(error) => return Err(error),
        };
        let hosted = socket.recv(&mut deframer).await?;
        Ok::<_, Error>(link::greeted(hello, hosted)?)
    };
    let greeting = tokio::time::timeout(GREETING, greeted)
        .await
        .map_err(|_late| ws::Error::Slow(server.authority()))??;
    Ok((socket, deframer, greeting))
}

/// Starts the thread that carries the line; what wartend says comes to the app as `events`.
pub fn run(connected: Connected, events: Sender<Event>) -> (Link, Greeting) {
    let (ready, greeting) = connected.into_ready();
    (ready.run(events), greeting)
}

impl Ready {
    /// Starts the thread that carries the line; what wartend says comes to the app as `events`.
    pub fn run(self, events: Sender<Event>) -> Link {
        let Self {
            runtime,
            socket,
            deframer,
            mut addresses,
            server,
            early,
        } = self;
        let (link, queue) = async_channel::bounded(QUEUE);
        std::thread::spawn(move || {
            runtime.block_on(async {
                let mut socket = socket;
                let mut deframer = deframer;
                let mut early = early;
                loop {
                    if !carry(socket, deframer, early, &queue, &events).await {
                        return;
                    }
                    if events.send(Event::LineLost).await.is_err() {
                        return;
                    }
                    let Some((again, deframed, greeting)) =
                        reach_again(&server, &mut addresses, &queue, &events).await
                    else {
                        return;
                    };
                    let reconnected = Event::Reconnected {
                        hosted: greeting.hosted,
                        live: greeting.live,
                    };
                    if events.send(reconnected).await.is_err() {
                        return;
                    }
                    socket = again;
                    deframer = deframed;
                    early = Vec::new();
                }
            });
        });
        link
    }
}

/// Reaches wartend again, waiting longer after each failure, and dropping what the window asks
/// meanwhile; none once the window closed, or wartend refuses it for good (the app is told
/// why).
async fn reach_again(
    server: &Server,
    addresses: &mut Vec<SocketAddr>,
    queue: &Receiver<ToDaemon>,
    events: &Sender<Event>,
) -> Option<(Transport, Deframer<FromDaemon>, Greeting)> {
    let mut wait = FIRST_RETRY;
    loop {
        let waited = tokio::time::sleep(wait);
        tokio::pin!(waited);
        loop {
            tokio::select! {
                () = &mut waited => break,
                asked = queue.recv() => if asked.is_err() {
                    // The window closed.
                    return None;
                },
            }
        }
        // Its name looked up anew: the phone may be on another network now.
        if matches!(server, Server::Paired(_) | Server::Demo(_)) {
            match ws::lookup(server).await {
                Ok(found) if !found.is_empty() => *addresses = found,
                Ok(_) => {}
                Err(error) => tracing::info!(%error, "wartend's name wasn't found again"),
            }
        }
        match greet(server, addresses).await {
            Ok(reached) => {
                tracing::info!("reached wartend again");
                return Some(reached);
            }
            Err(error) if error.passes() => {
                tracing::info!(%error, ?wait, "wartend not reached again yet");
                wait = (wait * 2).min(LAST_RETRY);
            }
            Err(error) => {
                tracing::warn!(%error, "wartend refuses the window now");
                if events
                    .send(Event::SeatFailed(format!(
                        "wartend isn't reached again: {error}"
                    )))
                    .await
                    .is_err()
                {
                    tracing::debug!("the window closed");
                }
                return None;
            }
        }
    }
}

/// Writes what is queued and reads what wartend says, until the line is lost (true) or the
/// window closes (false). Each way is its own loop, the two polled together: a message waiting
/// for wartend to read doesn't stop the window reading, which would leave both ends writing and
/// neither reading. The window pings wartend, and takes a line silent for [`SILENT`] as lost.
async fn carry(
    transport: Transport,
    deframer: Deframer<FromDaemon>,
    early: Vec<FromDaemon>,
    queue: &Receiver<ToDaemon>,
    events: &Sender<Event>,
) -> bool {
    match transport {
        Transport::Ws { writing, reading } => {
            carry_ws(writing, reading, deframer, early, queue, events).await
        }
        Transport::Stream {
            writing,
            reading,
            buffer,
        } => carry_stream(writing, reading, buffer, deframer, early, queue, events).await,
    }
}

async fn carry_stream(
    mut writing: WriteHalf<BluetoothLine>,
    mut reading: ReadHalf<BluetoothLine>,
    mut buffer: Vec<u8>,
    mut deframer: Deframer<FromDaemon>,
    early: Vec<FromDaemon>,
    queue: &Receiver<ToDaemon>,
    events: &Sender<Event>,
) -> bool {
    let write = async {
        let mut ping = tokio::time::interval(PING);
        loop {
            let sent = tokio::select! {
                message = queue.recv() => match message {
                    Ok(message) => stream::send(&mut writing, &message).await,
                    Err(_closed) => return false,
                },
                _ = ping.tick() => stream::send_heartbeat(&mut writing).await,
            };
            if let Err(error) = sent {
                tracing::warn!(%error, "lost wartend");
                return true;
            }
        }
    };
    let read = async {
        let mut inbox = Inbox::default();
        for message in early {
            if let Some(event) = inbox.take(message)
                && events.send(event).await.is_err()
            {
                return false;
            }
        }
        loop {
            // Each chunk, a heartbeat or part of a message, says the line is alive: a large
            // message takes a while over Bluetooth.
            match tokio::time::timeout(
                SILENT,
                stream::next(&mut reading, &mut deframer, &mut buffer),
            )
            .await
            {
                Ok(Ok(Some(message))) => {
                    if let Some(event) = inbox.take(message)
                        && events.send(event).await.is_err()
                    {
                        return false;
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(error)) => {
                    tracing::warn!(%error, "lost wartend");
                    return true;
                }
                Err(_silent) => {
                    tracing::warn!("wartend went silent: the line is taken as lost");
                    return true;
                }
            }
        }
    };
    tokio::select! {
        lost = write => lost,
        lost = read => lost,
    }
}

async fn carry_ws(
    mut writing: SplitSink<ws::Line, Message>,
    mut reading: SplitStream<ws::Line>,
    mut deframer: Deframer<FromDaemon>,
    early: Vec<FromDaemon>,
    queue: &Receiver<ToDaemon>,
    events: &Sender<Event>,
) -> bool {
    let write = async {
        let mut ping = tokio::time::interval(PING);
        loop {
            let sent = tokio::select! {
                message = queue.recv() => match message {
                    Ok(message) => ws::send(&mut writing, &message).await,
                    // The window closed.
                    Err(_closed) => return false,
                },
                _ = ping.tick() => writing
                    .send(Message::Ping(Vec::new().into()))
                    .await
                    .map_err(ws::Error::from),
            };
            if let Err(error) = sent {
                tracing::warn!(%error, "lost wartend");
                return true;
            }
        }
    };
    let read = async {
        let mut inbox = Inbox::default();
        for message in early {
            if let Some(event) = inbox.take(message)
                && events.send(event).await.is_err()
            {
                return false;
            }
        }
        loop {
            // Each frame, wartend's pings and the pongs to the window's among them, says the
            // line is alive: an idle line hears nothing else.
            match tokio::time::timeout(SILENT, ws::next(&mut reading, &mut deframer)).await {
                Ok(Ok(Some(message))) => {
                    if let Some(event) = inbox.take(message)
                        && events.send(event).await.is_err()
                    {
                        return false;
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(error)) => {
                    tracing::warn!(%error, "lost wartend");
                    return true;
                }
                Err(_silent) => {
                    tracing::warn!("wartend went silent: the line is taken as lost");
                    return true;
                }
            }
        }
    };
    tokio::select! {
        lost = write => lost,
        lost = read => lost,
    }
}
