//! A window's line over the network: a WebSocket at `/api/line`, let in only by the token in its
//! first frame, never in the address, which proxies log.

use std::time::Duration;

use axum::Router;
use axum::extract::Query;
use axum::extract::ws::{CloseCode, CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::listener::Hearing;
use crate::daemon::Line;
use crate::ipc::pairing::Fingerprint;
use crate::ipc::{self, Auth, Deframer, FromDaemon, MAX_FRAME, PROTOCOL, ToDaemon, Token};

/// How long a line has to show its token.
const AUTH_WITHIN: Duration = Duration::from_secs(5);
/// The most bytes of the frame that holds the token: far more than a token comes to, far less
/// than a message.
const MOST_AUTH: usize = 1024;
/// How often a line is pinged, and how long one that says nothing, not even a pong, is kept: a
/// window whose network went away is let go of, so that it can take its sessions back as it
/// comes again.
const PING: Duration = Duration::from_secs(15);
const SILENT: Duration = Duration::from_secs(45);
/// The close code of a line that shows a wrong token (an application's, in 4000–4999).
const REFUSED: CloseCode = 4401;

/// What a paired TLS line's proof must be made with: the token, and this server's certificate.
#[derive(Debug, Clone)]
struct Secret {
    token: Token,
    fingerprint: Fingerprint,
}

/// What a line is checked against, and where it goes once it passes.
#[derive(Debug, Clone)]
pub struct Access {
    /// What a line must prove; none for the demo, which runs nothing and holds no secret.
    secret: Option<Secret>,
    lines: mpsc::Sender<Line>,
}

impl Access {
    #[must_use]
    pub fn new(token: Token, fingerprint: Fingerprint, lines: mpsc::Sender<Line>) -> Self {
        Self {
            secret: Some(Secret { token, fingerprint }),
            lines,
        }
    }

    /// For the demo: any proof carrying the negotiated protocol is let in.
    #[must_use]
    pub fn demo(lines: mpsc::Sender<Line>) -> Self {
        Self {
            secret: None,
            lines,
        }
    }

    /// Returns whether `auth` proves the expected secret for `protocol`.
    pub(super) fn verifies(&self, auth: &Auth, protocol: u32) -> bool {
        match &self.secret {
            Some(secret) => auth.verifies(&secret.token, protocol, Some(secret.fingerprint)),
            None => auth.protocol == protocol,
        }
    }

    /// Hands an authenticated window line to the daemon.
    pub(super) async fn admit(&self, line: Line) -> bool {
        self.lines.send(line).await.is_ok()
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
    heard: Option<axum::Extension<axum::extract::ConnectInfo<Hearing>>>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let Some(protocol) = protocol.filter(|&p| p == PROTOCOL) else {
        return (
            StatusCode::CONFLICT,
            format!("edualcd speaks protocol {PROTOCOL}"),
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

/// Lets a line in or closes it, then carries it.
async fn carry(mut socket: WebSocket, heard: Option<Hearing>, protocol: u32, access: Access) {
    match let_in(&mut socket, protocol, &access).await {
        Ok(()) => {}
        Err(Unadmitted::Refused) => {
            tracing::info!("a line refused: it didn't show the token");
            let refused = Message::Close(Some(CloseFrame {
                code: REFUSED,
                reason: "refused".into(),
            }));
            if let Err(error) = socket.send(refused).await {
                tracing::debug!(%error, "a refused line was gone");
            }
            return;
        }
        // Not closed as refused: a window told so pairs again, and a slow network is no reason.
        Err(Unadmitted::Silent) => {
            tracing::info!("a line let go of: it showed no token in time");
            return;
        }
    }
    let (line, asks, says) = Line::pair();
    if !access.admit(line).await {
        tracing::debug!("the daemon takes no lines");
        return;
    }
    carry_on(socket, Silence::new(heard), asks, says).await;
}

/// Why a line isn't let in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unadmitted {
    /// Its first frame isn't the token, in a frame of its own and in size.
    Refused,
    /// Nothing came in time, or the connection broke first: the network's doing as likely as
    /// the window's.
    Silent,
}

/// Checks that the line's first frame proves `access`'s secret bound to `protocol` (or carries
/// `protocol` on a demo server), in time and within its size.
async fn let_in(socket: &mut WebSocket, protocol: u32, access: &Access) -> Result<(), Unadmitted> {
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
    let admitted = frame.len() <= MOST_AUTH
        && ipc::deframe::<Auth>(&frame).is_ok_and(|auth| access.verifies(&auth, protocol));
    if admitted {
        Ok(())
    } else {
        Err(Unadmitted::Refused)
    }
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
/// either ends, or the line goes silent (see [`Silence`]).
async fn carry_on(
    mut socket: WebSocket,
    mut silence: Silence,
    asks: mpsc::Sender<ToDaemon>,
    mut says: mpsc::Receiver<FromDaemon>,
) {
    let mut deframer = Deframer::<ToDaemon>::default();
    let mut ping = tokio::time::interval(PING);
    loop {
        // A message already there is taken before the line is judged silent.
        tokio::select! {
            biased;
            message = socket.recv() => match message {
                Some(Ok(Message::Binary(bytes))) => {
                    if let Err(error) = deframer.push(&bytes) {
                        tracing::info!(%error, "a line sent what can't be read");
                        return;
                    }
                    while let Some(request) = deframer.take() {
                        if asks.send(request).await.is_err() {
                            return;
                        }
                    }
                    // A line is silent from when its last request was taken, not from before:
                    // a daemon slow to take it is not the window's silence.
                    silence.message = Instant::now();
                }
                Some(Ok(Message::Pong(_) | Message::Ping(_))) => silence.message = Instant::now(),
                // Messages are binary; and a line closed, or broken, is done.
                Some(Ok(Message::Text(_) | Message::Close(_)) | Err(_)) | None => return,
            },
            answer = says.recv() => {
                let Some(answer) = answer else {
                    // The daemon is done with this window.
                    return;
                };
                match ipc::frame(&answer) {
                    Ok(frame) => {
                        if socket.send(Message::Binary(frame.into())).await.is_err() {
                            return;
                        }
                    }
                    Err(error) => tracing::warn!(%error, "a message too large to send"),
                }
            },
            _ = ping.tick() => {
                if socket.send(Message::Ping(Vec::new().into())).await.is_err() {
                    return;
                }
            },
            () = tokio::time::sleep_until(silence.ends_at()) => {
                // Something arrived meanwhile: a message part of the way there.
                if Instant::now() < silence.ends_at() {
                    continue;
                }
                tracing::info!("a line let go of: it said nothing for a while");
                return;
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_silent_from_whatever_it_last_said() {
        let message = Instant::now();
        let alone = Silence {
            heard: None,
            message,
        };
        assert_eq!(alone.ends_at(), message + SILENT);
        let read = tokio::sync::watch::Sender::new(message - PING);
        let heard = Silence {
            heard: Some(Hearing(read.subscribe())),
            message,
        };
        assert_eq!(heard.ends_at(), message + SILENT);
        read.send_replace(message + PING);
        assert_eq!(heard.ends_at(), message + PING + SILENT);
    }
}
