//! A native window's WebSocket to edualcd's `/api/line`, over TLS, its first frame the device's
//! proof or a join code.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

use super::pairing::{self, Fingerprint, Server};
use super::pake::{PairFailed, Pairing};
use super::{
    Deframer, DeviceName, Join, Joined, MAX_FRAME, OPENING_REFUSED as REFUSED, Opening, ShortCode,
};

/// How long reaching edualcd may take: the connection, TLS and the WebSocket's handshake.
const REACH: Duration = Duration::from_secs(10);

/// A window's line to edualcd, its handshakes done: over TLS, or, to a demo, over the
/// connection itself.
pub type Line = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("couldn't reach edualcd at {address}: {source}")]
    Unreachable {
        address: String,
        #[source]
        source: std::io::Error,
    },
    #[error("edualcd at {0} didn't answer in time")]
    Slow(String),
    #[error(
        "edualcd at {0} shows another certificate than the one paired with: if it was made anew, \
         pair again with the address `edualcd --pair` prints; if not, something stands between"
    )]
    Certificate(String),
    #[error("edualcd doesn't know this device any more: pair again")]
    Token,
    #[error("edualcd refused the join code: it was used or it expired; pair with a new one")]
    CodeRefused,
    #[error(transparent)]
    Pairing(#[from] PairFailed),
    #[error("edualcd runs another version of edualc ({0})")]
    Version(String),
    /// Something other than edualcd's line answered (a proxy in front of it, say, while it
    /// restarts): reached again, as the network's doing, not given up on as another version.
    #[error("{address} answered {status} in place of edualcd's line: {said}")]
    Answered {
        address: String,
        status: StatusCode,
        said: String,
    },
    #[error("the line: {0}")]
    Io(#[source] std::io::Error),
    #[error(transparent)]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error(transparent)]
    Frame(#[from] super::Error),
    #[error("the other side hung up")]
    Closed,
    #[error("{0} is reached over Bluetooth, not TCP/IP")]
    NotNetwork(String),
}

/// Returns how big a message and a frame may be; a peer sending more is broken or hostile.
fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_FRAME))
        .max_frame_size(Some(MAX_FRAME))
}

/// Looks up the addresses `server` names on the runtime's blocking threads, so that what else
/// runs there goes on meanwhile.
pub async fn lookup(server: &Server) -> Result<Vec<SocketAddr>, Error> {
    let (host, port) = server
        .network()
        .ok_or_else(|| Error::NotNetwork(server.authority()))?;
    lookup_host(host, port).await
}

async fn lookup_host(host: &str, port: u16) -> Result<Vec<SocketAddr>, Error> {
    let authority = pairing::authority(host, port);
    let found = tokio::time::timeout(REACH, tokio::net::lookup_host((host, port)))
        .await
        .map_err(|_late| Error::Slow(authority.clone()))?
        .map_err(|source| Error::Unreachable {
            address: authority,
            source,
        })?;
    Ok(found.collect())
}

/// Opens the window's end of the line to `server` at one of `addresses`, and shows the device's
/// proof.
pub async fn connect(server: &Server, addresses: &[SocketAddr]) -> Result<Line, Error> {
    let authority = server.authority();
    let (line_url, tls) = match server {
        Server::Paired(pairing) => (pairing.line_url(), Some(pairing.fingerprint)),
        Server::Demo(_) => (
            server
                .line_url()
                .ok_or_else(|| Error::NotNetwork(authority.clone()))?,
            None,
        ),
        Server::Bluetooth(_) => return Err(Error::NotNetwork(authority)),
    };
    let opening = server.opening();
    let reached = open(&authority, addresses, line_url, pinned_to(tls), &opening);
    tokio::time::timeout(REACH, reached)
        .await
        .map_err(|_elapsed| Error::Slow(authority))?
}

/// Joins the edualcd at `host:port`, whose certificate is `fingerprint`, as a new device: shows
/// it `join` and returns the device's id and token.
///
/// # Errors
///
/// [`Error::CodeRefused`] if edualcd didn't take the code, and as [`connect`] fails otherwise.
pub async fn join(
    host: &str,
    port: u16,
    fingerprint: Fingerprint,
    join: Join,
) -> Result<Joined, Error> {
    let authority = pairing::authority(host, port);
    let joined = async {
        let addresses = lookup_host(host, port).await?;
        let opening = Opening::Join(join);
        let line_url = pairing::line_url(host, port);
        let mut socket = open(
            &authority,
            &addresses,
            line_url,
            pinned_to(Some(fingerprint)),
            &opening,
        )
        .await?;
        match recv(&mut socket, &mut Deframer::default()).await {
            Err(Error::Token) => Err(Error::CodeRefused),
            answered => answered,
        }
    };
    tokio::time::timeout(REACH, joined)
        .await
        .map_err(|_elapsed| Error::Slow(authority))?
}

/// Pairs with the edualcd at `host:port` as a new device, with the short code `code`, by the
/// name `name`: returns the device's id and token, and the certificate to pin from then on.
///
/// # Errors
///
/// [`Error::Pairing`] if edualcd didn't take the code or doesn't know it, and as [`connect`]
/// fails otherwise.
pub async fn pair(
    host: &str,
    port: u16,
    code: &ShortCode,
    name: DeviceName,
) -> Result<(Joined, Fingerprint), Error> {
    let authority = pairing::authority(host, port);
    let paired = async {
        let addresses = lookup_host(host, port).await?;
        let (pairing, opening) = Pairing::start(code, name);
        let tls = Connector::Rustls(super::tls::pairing_client().into());
        let line_url = pairing::line_url(host, port);
        let mut socket = open(&authority, &addresses, line_url, tls, &opening).await?;
        let MaybeTlsStream::Rustls(secured) = socket.get_ref() else {
            return Err(Error::Certificate(authority.clone()));
        };
        let seen = super::tls::seen(secured.get_ref().1)
            .ok_or_else(|| Error::Certificate(authority.clone()))?;
        let answer = recv(&mut socket, &mut Deframer::default()).await?;
        let (confirming, proof) = pairing.answered(answer, seen)?;
        send(&mut socket, &proof).await?;
        let outcome = recv(&mut socket, &mut Deframer::default()).await?;
        Ok(confirming.outcome(outcome)?)
    };
    tokio::time::timeout(REACH, paired)
        .await
        .map_err(|_elapsed| Error::Slow(authority))?
}

/// Returns the TLS of a line to the edualcd whose certificate is `pinned`, or, to a demo, none.
fn pinned_to(pinned: Option<Fingerprint>) -> Connector {
    match pinned {
        Some(fingerprint) => Connector::Rustls(super::tls::client(fingerprint).into()),
        None => Connector::Plain,
    }
}

/// Opens a line at `line_url` on one of `addresses`, with `tls`. Its first frame is `opening`.
async fn open(
    authority: &str,
    addresses: &[SocketAddr],
    line_url: String,
    tls: Connector,
    opening: &Opening,
) -> Result<Line, Error> {
    let stream = tokio::net::TcpStream::connect(addresses)
        .await
        .map_err(|source| Error::Unreachable {
            address: authority.to_owned(),
            source,
        })?;
    stream.set_nodelay(true).map_err(Error::Io)?;
    let opened = tokio_tungstenite::client_async_tls_with_config(
        line_url,
        stream,
        Some(config()),
        Some(tls),
    )
    .await;
    let mut socket = match opened {
        Ok((socket, _response)) => socket,
        // The TLS handshake's, or the connection's.
        Err(tokio_tungstenite::tungstenite::Error::Io(error)) => {
            return Err(refused_certificate(error, authority));
        }
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            let said = response
                .body()
                .as_deref()
                .map_or_default(|body| String::from_utf8_lossy(body).into_owned());
            // Only edualcd's own refusal of another version is that; whatever else answers may
            // answer otherwise as the line is tried again.
            return Err(match response.status() {
                StatusCode::CONFLICT => Error::Version(said),
                status => Error::Answered {
                    address: authority.to_owned(),
                    status,
                    said,
                },
            });
        }
        Err(error) => return Err(error.into()),
    };
    // Neither token nor code is in the address: the line's first frame carries them.
    send(&mut socket, opening).await?;
    Ok(socket)
}

/// Turns a TLS handshake's failure into an error that names a mismatch with the pinned
/// certificate.
fn refused_certificate(error: io::Error, authority: &str) -> Error {
    let mismatch = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        .is_some_and(|tls| {
            matches!(
                tls,
                rustls::Error::InvalidCertificate(
                    rustls::CertificateError::ApplicationVerificationFailure
                )
            )
        });
    if mismatch {
        Error::Certificate(authority.to_owned())
    } else {
        Error::Unreachable {
            address: authority.to_owned(),
            source: error,
        }
    }
}

/// Sends a message, in a frame of its own.
pub async fn send<S, T>(socket: &mut S, message: &T) -> Result<(), Error>
where
    S: SinkExt<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
    T: Serialize,
{
    let frame = super::frame(message)?;
    socket.send(Message::Binary(frame.into())).await?;
    Ok(())
}

/// Waits for the next message, passing over pings, pongs and text frames; tungstenite answers
/// pings itself.
pub async fn recv<S, T>(socket: &mut S, deframer: &mut Deframer<T>) -> Result<T, Error>
where
    S: StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
    T: DeserializeOwned,
{
    loop {
        if let Some(message) = next(socket, deframer).await? {
            return Ok(message);
        }
    }
}

/// Waits for the next frame and returns the message it completes. `None` for a frame that
/// completes none: part of a message, or a ping, a pong or a text frame, which say only that
/// the other side is there. A line watched for silence counts each frame, not each message.
///
/// # Errors
///
/// Fails when the line closes or breaks, or a frame doesn't read; [`Error::Token`] when the
/// line was closed for its token.
pub async fn next<S, T>(socket: &mut S, deframer: &mut Deframer<T>) -> Result<Option<T>, Error>
where
    S: StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
    T: DeserializeOwned,
{
    if let Some(message) = deframer.take() {
        return Ok(Some(message));
    }
    match socket.next().await {
        Some(Ok(Message::Binary(bytes))) => {
            deframer.push(&bytes)?;
            Ok(deframer.take())
        }
        Some(Ok(Message::Close(Some(close)))) if close.code == CloseCode::from(REFUSED) => {
            Err(Error::Token)
        }
        Some(Ok(Message::Close(_))) | None => Err(Error::Closed),
        Some(Ok(Message::Text(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {
            Ok(None)
        }
        Some(Err(error)) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncRead, AsyncWrite};

    use super::*;
    use crate::ipc::{Auth, DeviceId, FromDaemon, PROTOCOL, ToDaemon, Token};

    /// The other end of a line, its handshake done: the tests' edualcd.
    async fn accept<S>(stream: S) -> WebSocketStream<S>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        tokio_tungstenite::accept_async_with_config(stream, Some(config()))
            .await
            .expect("handshake")
    }

    /// What each end of an in-memory pair holds unread, as a socket's buffer would.
    const PAIR_BUFFER: usize = 64 * 1024;

    /// The window's end over `stream`, its handshake done.
    async fn client<S>(stream: S) -> WebSocketStream<S>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        tokio_tungstenite::client_async_with_config("ws://edualcd/", stream, Some(config()))
            .await
            .expect("handshake")
            .0
    }

    #[tokio::test]
    async fn a_demo_is_reached_without_tls() {
        use crate::ipc::pairing::Demo;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port");
        let address = listener.local_addr().expect("its address");
        let demo = tokio::spawn(async move {
            let (stream, _peer) = listener.accept().await.expect("a connection");
            let mut asked = None;
            let mut socket = tokio_tungstenite::accept_hdr_async(
                stream,
                |request: &tokio_tungstenite::tungstenite::handshake::server::Request, response| {
                    asked = request.uri().query().map(str::to_owned);
                    Ok(response)
                },
            )
            .await
            .expect("handshake");
            let opening: Opening = recv(&mut socket, &mut Deframer::default())
                .await
                .expect("the opening");
            (asked, opening == Opening::Demo { protocol: PROTOCOL })
        });
        let server = Server::Demo(Demo {
            host: "127.0.0.1".to_owned(),
            port: address.port(),
        });
        connect(&server, &[address]).await.expect("reached");
        assert_eq!(
            demo.await.expect("the demo ran"),
            (Some(format!("protocol={PROTOCOL}")), true)
        );
    }

    #[tokio::test]
    async fn a_ping_is_heard_as_no_message() {
        let (window_end, daemon_end) = tokio::io::duplex(PAIR_BUFFER);
        let daemon = tokio::spawn(async move {
            let mut socket = accept(daemon_end).await;
            socket
                .send(Message::Ping(Vec::new().into()))
                .await
                .expect("pinged");
            send(&mut socket, &FromDaemon::Hosted(Vec::new()))
                .await
                .expect("sent");
            socket
        });
        let mut socket = client(window_end).await;
        let mut deframer = Deframer::<FromDaemon>::default();
        let pinged = next(&mut socket, &mut deframer).await.expect("a frame");
        assert!(pinged.is_none(), "{pinged:?}");
        let said = next(&mut socket, &mut deframer).await.expect("a frame");
        assert!(matches!(said, Some(FromDaemon::Hosted(_))), "{said:?}");
        drop(daemon.await.expect("the daemon's end ran"));
    }

    #[tokio::test]
    async fn a_refused_token_is_told() {
        let (window_end, daemon_end) = tokio::io::duplex(PAIR_BUFFER);
        let daemon = tokio::spawn(async move {
            let mut socket = accept(daemon_end).await;
            let _opening: Opening = recv(&mut socket, &mut Deframer::default())
                .await
                .expect("the opening");
            socket
                .close(Some(tokio_tungstenite::tungstenite::protocol::CloseFrame {
                    code: CloseCode::from(REFUSED),
                    reason: "refused".into(),
                }))
                .await
                .expect("closed");
        });
        let mut socket = client(window_end).await;
        let wrong = Auth::bind(
            DeviceId::default(),
            &Token::new("wrong".to_owned()),
            PROTOCOL,
            Fingerprint::of(b"a certificate"),
        );
        send(&mut socket, &Opening::Device(wrong))
            .await
            .expect("sent");
        let said = recv::<_, FromDaemon>(&mut socket, &mut Deframer::default()).await;
        assert!(matches!(said, Err(Error::Token)), "{said:?}");
        daemon.await.expect("the daemon's end ran");
    }

    #[tokio::test]
    async fn whole_messages_go_through() {
        let (window_end, daemon_end) = tokio::io::duplex(PAIR_BUFFER);
        let daemon = tokio::spawn(async move {
            let mut socket = accept(daemon_end).await;
            let hello: ToDaemon = recv(&mut socket, &mut Deframer::default())
                .await
                .expect("a hello");
            assert!(matches!(hello, ToDaemon::Hello { protocol: PROTOCOL }));
            send(&mut socket, &FromDaemon::Hosted(Vec::new()))
                .await
                .expect("sent");
        });
        let mut socket = client(window_end).await;
        send(&mut socket, &ToDaemon::Hello { protocol: PROTOCOL })
            .await
            .expect("sent");
        let said: FromDaemon = recv(&mut socket, &mut Deframer::default())
            .await
            .expect("an answer");
        assert!(matches!(said, FromDaemon::Hosted(_)));
        daemon.await.expect("the daemon's end ran");
    }
}
