//! A window's line over a raw byte stream (such as Bluetooth RFCOMM): TLS handshake, HMAC token
//! proof in the first COBS frame, and concurrent read/write with chunk-level silence tracking.

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_rustls::LazyConfigAcceptor;

use super::line::Access;
use crate::daemon::Line;
use crate::ipc::{self, Auth, Deframer, FromDaemon, PROTOCOL, ToDaemon};

/// How long a stream has for its TLS handshake.
const HANDSHAKE: Duration = Duration::from_secs(15);
/// How long a stream has to show its HMAC token proof after TLS completes.
const AUTH_WITHIN: Duration = Duration::from_secs(5);
/// Maximum size of the initial auth frame.
const MOST_AUTH: usize = 1024;
/// How often a heartbeat byte is written, and how long a silent stream is kept.
const PING: Duration = Duration::from_secs(15);
const SILENT: Duration = Duration::from_secs(45);
/// Read buffer size for incoming TLS chunks.
const READ_BUFFER: usize = 16 * 1024;

/// Runs the TLS handshake, checks the HMAC token frame, and carries the line until it closes or
/// goes silent.
pub async fn carry_stream<S>(stream: S, tls: rustls::ServerConfig, access: Access)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let handshake = async {
        LazyConfigAcceptor::new(rustls::server::Acceptor::default(), stream)
            .await?
            .into_stream(tls.into())
            .await
    };
    let mut secured = match tokio::time::timeout(HANDSHAKE, handshake).await {
        Ok(Ok(secured)) => secured,
        Ok(Err(error)) => {
            tracing::debug!(%error, "a stream TLS handshake failed");
            return;
        }
        Err(_late) => {
            tracing::debug!("a stream TLS handshake took too long");
            return;
        }
    };
    let mut leftover = Vec::new();
    if !let_in(&mut secured, &access, &mut leftover).await {
        if let Err(error) = secured.shutdown().await {
            tracing::debug!(%error, "closing refused stream");
        }
        return;
    }
    let (line, asks, says) = Line::pair();
    if !access.admit(line).await {
        tracing::debug!("the daemon takes no lines");
        return;
    }
    carry_on(secured, leftover, asks, says).await;
}

/// Reads the first COBS frame within [`AUTH_WITHIN`] and [`MOST_AUTH`], verifying the HMAC proof.
/// Any bytes that arrived after the first `0` terminator are returned in `leftover`.
async fn let_in<S>(stream: &mut S, access: &Access, leftover: &mut Vec<u8>) -> bool
where
    S: AsyncRead + Unpin,
{
    let mut raw = Vec::new();
    let mut buf = [0u8; 256];
    let read_auth = async {
        loop {
            let n = stream.read(&mut buf).await.ok()?;
            if n == 0 {
                return None;
            }
            let chunk = buf.get(..n)?;
            if let Some(end) = chunk.iter().position(|&byte| byte == 0) {
                let (head, tail) = chunk.split_at(end);
                if raw.len() + head.len() > MOST_AUTH {
                    return None;
                }
                raw.extend_from_slice(head);
                if let Some(rest) = tail.get(1..) {
                    leftover.extend_from_slice(rest);
                }
                return Some(());
            }
            if raw.len() + chunk.len() > MOST_AUTH {
                return None;
            }
            raw.extend_from_slice(chunk);
        }
    };
    if tokio::time::timeout(AUTH_WITHIN, read_auth).await != Ok(Some(())) {
        tracing::info!("a stream line let go of: it showed no token in time");
        return false;
    }
    let admitted = ipc::deframe::<Auth>(&raw).is_ok_and(|auth| access.verifies(&auth, PROTOCOL));
    if !admitted {
        tracing::info!("a stream line refused: it didn't show the token");
    }
    admitted
}

/// Carries COBS-framed messages over `stream` until it closes or goes silent. Any chunk read,
/// part of a large message too, counts as hearing from the window.
async fn carry_on<S>(
    stream: S,
    leftover: Vec<u8>,
    asks: mpsc::Sender<ToDaemon>,
    mut says: mpsc::Receiver<FromDaemon>,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let mut deframer = Deframer::<ToDaemon>::default();
    if !leftover.is_empty() {
        if let Err(error) = deframer.push_with_heartbeats(&leftover) {
            tracing::info!(%error, "a stream line sent what can't be read");
            return;
        }
        while let Some(request) = deframer.take() {
            if asks.send(request).await.is_err() {
                return;
            }
        }
    }
    let mut read_buf = vec![0u8; READ_BUFFER];
    let mut ping = tokio::time::interval(PING);
    let mut last_heard = Instant::now();
    loop {
        tokio::select! {
            biased;
            read = reader.read(&mut read_buf) => match read {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    let Some(chunk) = read_buf.get(..n) else {
                        return;
                    };
                    if let Err(error) = deframer.push_with_heartbeats(chunk) {
                        tracing::info!(%error, "a stream line sent what can't be read");
                        return;
                    }
                    while let Some(request) = deframer.take() {
                        if asks.send(request).await.is_err() {
                            return;
                        }
                    }
                    last_heard = Instant::now();
                }
            },
            answer = says.recv() => {
                let Some(answer) = answer else {
                    return;
                };
                match ipc::frame(&answer) {
                    Ok(frame) => {
                        if writer.write_all(&frame).await.is_err()
                            || writer.flush().await.is_err()
                        {
                            return;
                        }
                    }
                    Err(error) => tracing::warn!(%error, "a message too large to send"),
                }
            },
            _ = ping.tick() => {
                if writer.write_all(ipc::HEARTBEAT).await.is_err()
                    || writer.flush().await.is_err()
                {
                    return;
                }
            },
            () = tokio::time::sleep_until(last_heard + SILENT) => {
                if Instant::now() < last_heard + SILENT {
                    continue;
                }
                tracing::info!("a stream line let go of: it said nothing for a while");
                return;
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::pairing::{BluetoothAddress, BluetoothPairing, Fingerprint};
    use crate::ipc::{Token, stream as client_stream};

    fn self_signed() -> (Vec<u8>, Vec<u8>, Fingerprint) {
        let cert = rcgen::generate_simple_self_signed(vec!["edualcd".to_owned()])
            .expect("self-signed cert");
        let der = cert.cert.der().to_vec();
        let key = cert.signing_key.serialize_der();
        let fingerprint = Fingerprint::of(&der);
        (der, key, fingerprint)
    }

    #[tokio::test]
    async fn authenticated_stream_reaches_daemon_and_answers() {
        let (cert, key, fingerprint) = self_signed();
        let token = Token::new("stream-token".to_owned());
        let server_tls = ipc::tls::server(cert, key).expect("server tls");
        let (lines_tx, mut lines_rx) = mpsc::channel(4);
        let access = Access::new(token.clone(), fingerprint, lines_tx);
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);

        let server = tokio::spawn(carry_stream(server_io, server_tls, access));

        let pairing = BluetoothPairing {
            address: BluetoothAddress::new([0x11, 0x22, 0x33, 0x44, 0x55, 0x66]),
            fingerprint,
            token,
        };
        let mut client = client_stream::connect(client_io, &pairing)
            .await
            .expect("connected");
        client_stream::send(&mut client, &ToDaemon::Hello { protocol: PROTOCOL })
            .await
            .expect("hello sent");

        let mut line = lines_rx.recv().await.expect("admitted line");
        let hello = line.requests.recv().await.expect("hello arrived");
        assert!(matches!(hello, ToDaemon::Hello { protocol: PROTOCOL }));

        line.outbox
            .send(FromDaemon::Hosted(Vec::new()))
            .await
            .expect("hosted queued");
        let mut deframer = Deframer::<FromDaemon>::default();
        let mut buf = [0u8; 1024];
        let answer = client_stream::recv(&mut client, &mut deframer, &mut buf)
            .await
            .expect("hosted arrived");
        assert!(matches!(answer, FromDaemon::Hosted(_)));

        drop(client);
        server.await.expect("server ended");
    }

    #[tokio::test]
    async fn wrong_token_is_not_admitted() {
        let (cert, key, fingerprint) = self_signed();
        let server_tls = ipc::tls::server(cert, key).expect("server tls");
        let (lines_tx, mut lines_rx) = mpsc::channel(4);
        let access = Access::new(Token::new("right".to_owned()), fingerprint, lines_tx);
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);

        let server = tokio::spawn(carry_stream(server_io, server_tls, access));

        let pairing = BluetoothPairing {
            address: BluetoothAddress::new([1, 2, 3, 4, 5, 6]),
            fingerprint,
            token: Token::new("wrong".to_owned()),
        };
        let mut client = client_stream::connect(client_io, &pairing)
            .await
            .expect("tls connected");
        let mut deframer = Deframer::<FromDaemon>::default();
        let mut buf = [0u8; 256];
        let closed = client_stream::recv(&mut client, &mut deframer, &mut buf).await;
        assert!(matches!(closed, Err(client_stream::Error::Closed)));
        server.await.expect("server ended");
        assert!(lines_rx.try_recv().is_err());
    }
}
