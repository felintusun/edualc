//! A window's line over the network: a WebSocket at `/api/line`, let in only by the opening in
//! its first frame (a device's proof, or a join code), never by the address, which proxies log.

use std::time::Duration;

use axum::Router;
use axum::extract::Query;
use axum::extract::ws::{CloseCode, CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::Kept;
use super::devices::{Claim, Devices};
use super::listener::Hearing;
use crate::daemon::{Caller, Line};
use crate::ipc::pairing::Fingerprint;
use crate::ipc::pake::Answering;
use crate::ipc::{
    self, Deframer, DeviceId, DeviceName, FromDaemon, Joined, MAX_FRAME, Opening, PROTOCOL, Pair,
    PairAnswer, PairOutcome, PairProof, PairRefused, ToDaemon, TransportKind,
};

/// How long a line has to say its opening.
const AUTH_WITHIN: Duration = Duration::from_secs(5);
/// The most bytes of the frame that holds the opening: far more than a proof or a join comes
/// to, far less than a message.
const MOST_AUTH: usize = 1024;
/// How often a line is pinged, and how long one that says nothing, not even a pong, is kept: a
/// window whose network went away is let go of, so that it can take its sessions back as it
/// comes again.
const PING: Duration = Duration::from_secs(15);
const SILENT: Duration = Duration::from_secs(45);
const REFUSED: CloseCode = warte_core::ipc::OPENING_REFUSED;

/// Who a line is let in as.
#[derive(Debug, Clone)]
enum Gate {
    /// Devices that joined, by their proofs, and new ones, by join codes. The proofs cover
    /// this server's certificate.
    Devices {
        devices: Devices,
        fingerprint: Fingerprint,
    },
    /// Anyone, to the demo, which runs nothing and holds no secret.
    Demo,
}

/// What a line is checked against, and where it goes once it passes.
#[derive(Debug, Clone)]
pub struct Access {
    gate: Gate,
    lines: mpsc::Sender<Line>,
}

/// What a line's opening comes to.
#[derive(Debug)]
pub(super) enum Entry {
    /// A window's line, carried as long as it is let in.
    In(Admitted),
    /// A device joined: it is told so, and the line ends.
    Joined(Joined),
    /// A device pairs with a short code: it is answered, its proof checked, and the line ends.
    Pairing(Pairing),
    /// A device's short code isn't tried: it is told why, and the line ends.
    NotPairing(PairRefused),
    Refused,
}

/// A device pairing with a short code: wartend's answer to send it, and what checks its proof.
///
/// Dropped before its proof, as its device goes away, its code is spent as a wrong one.
#[derive(Debug)]
pub(super) struct Pairing {
    answering: Answering,
    answer: PairAnswer,
    claim: Claim,
    name: DeviceName,
    transport: TransportKind,
}

impl Pairing {
    /// Returns wartend's answer, to send the device first.
    pub(super) const fn answer(&self) -> &PairAnswer {
        &self.answer
    }

    /// Checks the device's proof, and returns wartend's last word to it: the device it is now,
    /// if its proof holds; if not, the code is spent and counted as wrong.
    pub(super) async fn finish(self, proof: PairProof) -> PairOutcome {
        let Self {
            answering,
            claim,
            name,
            transport,
            ..
        } = self;
        claim.prove(answering, proof, name, transport).await
    }
}

impl Access {
    #[must_use]
    pub fn new(devices: Devices, fingerprint: Fingerprint, lines: mpsc::Sender<Line>) -> Self {
        Self {
            gate: Gate::Devices {
                devices,
                fingerprint,
            },
            lines,
        }
    }

    /// For the demo: any demo opening of the negotiated protocol is let in.
    #[must_use]
    pub fn demo(lines: mpsc::Sender<Line>) -> Self {
        Self {
            gate: Gate::Demo,
            lines,
        }
    }

    /// Returns what a line that says `opening` first, in `protocol`, comes to.
    pub(super) async fn open(
        &self,
        opening: Opening,
        protocol: u32,
        transport: TransportKind,
    ) -> Entry {
        if opening.protocol() != protocol {
            return Entry::Refused;
        }
        match (&self.gate, opening) {
            (
                Gate::Devices {
                    devices,
                    fingerprint,
                },
                Opening::Device(auth),
            ) => {
                let device = auth.device;
                match devices.admit(auth, protocol, *fingerprint, transport).await {
                    Some(kept) => Entry::In(Admitted::Device { device, kept }),
                    None => Entry::Refused,
                }
            }
            (Gate::Devices { devices, .. }, Opening::Join(join)) => devices
                .join(join, transport)
                .await
                .map_or(Entry::Refused, Entry::Joined),
            (
                Gate::Devices {
                    devices,
                    fingerprint,
                },
                Opening::Pair(Pair {
                    slot,
                    name,
                    message,
                    ..
                }),
            ) => {
                let claim = match devices.claim(slot).await {
                    Ok(claim) => claim,
                    Err(refused) => return Entry::NotPairing(refused),
                };
                match Answering::start(claim.code(), &message, *fingerprint) {
                    Ok((answering, answer)) => Entry::Pairing(Pairing {
                        answering,
                        answer,
                        claim,
                        name,
                        transport,
                    }),
                    // Not a guess anyone can learn from, but no honest window sends it: the
                    // claim, dropped, spends the code as a wrong one.
                    Err(error) => {
                        tracing::info!(%error, "a pairing device's message isn't one");
                        Entry::Refused
                    }
                }
            }
            (Gate::Demo, Opening::Demo { .. }) => Entry::In(Admitted::Demo),
            (Gate::Devices { .. }, Opening::Demo { .. })
            | (Gate::Demo, Opening::Device(_) | Opening::Join(_) | Opening::Pair(_)) => {
                Entry::Refused
            }
        }
    }

    /// Hands a window's line, let in, to the daemon.
    pub(super) async fn admit(&self, line: Line) -> bool {
        self.lines.send(line).await.is_ok()
    }
}

/// A line let in: whose window it is, and, for a device, what cuts it.
#[derive(Debug)]
pub(super) enum Admitted {
    /// Carried until the device is forgotten.
    Device {
        device: DeviceId,
        kept: Kept,
    },
    Demo,
}

impl Admitted {
    pub(super) fn caller(&self) -> Caller {
        match self {
            Self::Device { device, .. } => Caller::Device(*device),
            Self::Demo => Caller::Demo,
        }
    }

    /// Returns as the line is to be cut: never, for the demo.
    pub(super) async fn cut(&mut self) {
        match self {
            Self::Device { kept, .. } => kept.forgotten().await,
            Self::Demo => std::future::pending().await,
        }
    }
}

/// Returns the line's route.
pub fn router(access: Access) -> Router {
    Router::new()
        .route("/api/line", get(line))
        .layer(axum::Extension(access))
}

/// What a line asks with.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Asked {
    /// The protocol the window speaks.
    protocol: Option<u32>,
}

async fn line(
    axum::Extension(access): axum::Extension<Access>,
    Query(Asked { protocol }): Query<Asked>,
    headers: axum::http::HeaderMap,
    heard: Option<axum::Extension<axum::extract::ConnectInfo<Hearing>>>,
    upgrade: WebSocketUpgrade,
) -> Response {
    if let Some(origin) = headers.get(axum::http::header::ORIGIN) {
        let allowed = origin
            .to_str()
            .ok()
            .zip(
                headers
                    .get(axum::http::header::HOST)
                    .and_then(|host| host.to_str().ok()),
            )
            .is_some_and(|(origin, host)| origin_matches_host(origin, host));
        if !allowed {
            return (StatusCode::FORBIDDEN, "cross-origin WebSocket refused").into_response();
        }
    }
    let Some(protocol) = protocol.filter(|&p| p == PROTOCOL) else {
        return (
            StatusCode::CONFLICT,
            format!("wartend speaks protocol {PROTOCOL}"),
        )
            .into_response();
    };
    upgrade
        .max_message_size(MAX_FRAME)
        .max_frame_size(MAX_FRAME)
        .on_upgrade(move |socket| {
            // Served over TLS, the connection says when it last read; the demo's, in plain, not.
            let heard = heard.map(|axum::Extension(axum::extract::ConnectInfo(heard))| heard);
            carry(socket, heard, protocol, access)
        })
}

/// Returns whether a browser `Origin` header names the same host and port as the request's
/// `Host` header. Native clients send no `Origin` and don't reach this check.
fn origin_matches_host(origin: &str, host: &str) -> bool {
    let Ok(uri) = origin.parse::<axum::http::Uri>() else {
        return false;
    };
    let Some(scheme) = uri.scheme_str() else {
        return false;
    };
    let default_port = match scheme {
        "https" => 443,
        "http" => 80,
        _ => return false,
    };
    if uri.path_and_query().is_some_and(|pq| pq.as_str() != "/") {
        return false;
    }
    let Some(origin_auth) = uri.authority() else {
        return false;
    };
    let Ok(host_auth) = host.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    origin_auth.host().eq_ignore_ascii_case(host_auth.host())
        && origin_auth.port_u16().unwrap_or(default_port)
            == host_auth.port_u16().unwrap_or(default_port)
}

/// Lets a line in, tells a device that joined, or closes it; then carries a line let in.
async fn carry(mut socket: WebSocket, heard: Option<Hearing>, protocol: u32, access: Access) {
    let entry = match before_in::<Opening>(&mut socket).await {
        Ok(opening) => access.open(opening, protocol, TransportKind::Network).await,
        Err(Unadmitted::Refused) => Entry::Refused,
        // Not closed as refused: a window told so pairs again, and a slow network is no reason.
        Err(Unadmitted::Silent) => {
            tracing::info!("a line let go of: it said nothing in time");
            return;
        }
    };
    let mut admitted = match entry {
        Entry::In(admitted) => admitted,
        Entry::Joined(joined) => {
            if let Err(error) = send(&mut socket, &joined).await {
                tracing::info!(%error, "a device that joined was gone before it was told");
            }
            return;
        }
        Entry::Pairing(pairing) => {
            pair(&mut socket, pairing).await;
            return;
        }
        Entry::NotPairing(refused) => {
            if let Err(error) = send(&mut socket, &PairAnswer::Refused(refused)).await {
                tracing::debug!(%error, "a device refused a pairing was gone before it was told");
            }
            return;
        }
        Entry::Refused => {
            tracing::info!("a line refused: neither a device's proof nor a join code");
            refuse(&mut socket).await;
            return;
        }
    };
    let (line, asks, says) = Line::pair_for(admitted.caller());
    if !access.admit(line).await {
        tracing::debug!("the daemon takes no lines");
        return;
    }
    if let Cut::Forgotten =
        carry_on(&mut socket, Silence::new(heard), asks, says, &mut admitted).await
    {
        tracing::info!("a forgotten device's line cut");
        refuse(&mut socket).await;
    }
}

/// Answers a device that pairs with a short code, checks its proof, and tells it its last
/// word.
async fn pair(socket: &mut WebSocket, pairing: Pairing) {
    if let Err(error) = send(socket, pairing.answer()).await {
        tracing::info!(%error, "a pairing device was gone before it was answered");
        return;
    }
    match before_in::<PairProof>(socket).await {
        Ok(proof) => {
            let outcome = pairing.finish(proof).await;
            if let Err(error) = send(socket, &outcome).await {
                tracing::info!(%error, "a pairing device was gone before it was told");
            }
        }
        // Its claim, dropped, spends the code as a wrong one.
        Err(Unadmitted::Refused | Unadmitted::Silent) => {
            tracing::info!("a pairing device went away before its proof");
        }
    }
}

/// Closes the line as refused, which a window takes as a sign to pair again.
async fn refuse(socket: &mut WebSocket) {
    let refused = Message::Close(Some(CloseFrame {
        code: REFUSED,
        reason: "refused".into(),
    }));
    if let Err(error) = socket.send(refused).await {
        tracing::debug!(%error, "a refused line was gone");
    }
}

/// Sends `message` in a frame of its own.
async fn send(socket: &mut WebSocket, message: &impl serde::Serialize) -> Result<(), SendError> {
    let frame = ipc::frame(message)?;
    socket.send(Message::Binary(frame.into())).await?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
enum SendError {
    #[error(transparent)]
    Frame(#[from] ipc::Error),
    #[error(transparent)]
    Socket(#[from] axum::Error),
}

/// Why a line isn't let in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unadmitted {
    /// Its first frame isn't an opening, in a frame of its own and in size.
    Refused,
    /// Nothing came in time, or the connection broke first: the network's doing as likely as
    /// the window's.
    Silent,
}

/// Reads a frame said before the line is let in, as its opening, in time and within its size.
async fn before_in<T: serde::de::DeserializeOwned>(
    socket: &mut WebSocket,
) -> Result<T, Unadmitted> {
    let first = tokio::time::timeout(AUTH_WITHIN, socket.recv())
        .await
        .map_err(|_late| Unadmitted::Silent)?;
    let frame = match first {
        Some(Ok(Message::Binary(frame))) => frame,
        Some(Ok(Message::Text(_) | Message::Ping(_) | Message::Pong(_) | Message::Close(_))) => {
            return Err(Unadmitted::Refused);
        }
        Some(Err(_)) | None => return Err(Unadmitted::Silent),
    };
    if frame.len() > MOST_AUTH {
        return Err(Unadmitted::Refused);
    }
    ipc::deframe::<T>(&frame).map_err(|_unreadable| Unadmitted::Refused)
}

/// Why a line that was let in ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cut {
    /// The window or the daemon hung up, or the line went silent.
    Ended,
    /// Its device was forgotten.
    Forgotten,
}

/// How long a line has been silent: since its last message or pong, or, where its connection
/// says so, since anything at all arrived, a message only part of the way there too.
struct Silence {
    heard: Option<Hearing>,
    message: Instant,
}

impl Silence {
    fn new(heard: Option<Hearing>) -> Self {
        Self {
            heard,
            message: Instant::now(),
        }
    }

    /// When the line is to be taken as gone, unless it says something before.
    fn ends_at(&self) -> Instant {
        let read = self.heard.as_ref().map(|Hearing(read)| *read.borrow());
        read.map_or(self.message, |read| read.max(self.message)) + SILENT
    }
}

/// Carries what the window says to the daemon, and what the daemon says to the window, until
/// either ends, the line goes silent (see [`Silence`]), or `admitted` is cut.
async fn carry_on(
    socket: &mut WebSocket,
    mut silence: Silence,
    asks: mpsc::Sender<ToDaemon>,
    mut says: mpsc::Receiver<FromDaemon>,
    admitted: &mut Admitted,
) -> Cut {
    let mut deframer = Deframer::<ToDaemon>::default();
    let mut ping = tokio::time::interval(PING);
    loop {
        // A device forgotten is cut before anything else it says is taken; a message already
        // there is taken before the line is judged silent.
        tokio::select! {
            biased;
            () = admitted.cut() => return Cut::Forgotten,
            message = socket.recv() => match message {
                Some(Ok(Message::Binary(bytes))) => {
                    if let Err(error) = deframer.push(&bytes) {
                        tracing::info!(%error, "a line sent what can't be read");
                        return Cut::Ended;
                    }
                    while let Some(request) = deframer.take() {
                        if asks.send(request).await.is_err() {
                            return Cut::Ended;
                        }
                    }
                    // A line is silent from when its last request was taken, not from before:
                    // a daemon slow to take it is not the window's silence.
                    silence.message = Instant::now();
                }
                Some(Ok(Message::Pong(_) | Message::Ping(_))) => silence.message = Instant::now(),
                // Messages are binary; and a line closed, or broken, is done.
                Some(Ok(Message::Text(_) | Message::Close(_)) | Err(_)) | None => return Cut::Ended,
            },
            answer = says.recv() => {
                let Some(answer) = answer else {
                    // The daemon is done with this window.
                    return Cut::Ended;
                };
                match send(socket, &answer).await {
                    Ok(()) => {}
                    Err(SendError::Frame(error)) => {
                        tracing::warn!(%error, "a message too large to send");
                    }
                    Err(SendError::Socket(_)) => return Cut::Ended,
                }
            },
            _ = ping.tick() => {
                if socket.send(Message::Ping(Vec::new().into())).await.is_err() {
                    return Cut::Ended;
                }
            },
            () = tokio::time::sleep_until(silence.ends_at()) => {
                // Something arrived meanwhile: a message part of the way there.
                if Instant::now() < silence.ends_at() {
                    continue;
                }
                tracing::info!("a line let go of: it said nothing for a while");
                return Cut::Ended;
            },
        }
    }
}

#[cfg(test)]
mod tests;
