//! A native window's line over a raw byte stream (such as Bluetooth RFCOMM): TLS with edualcd's
//! certificate pinned, the HMAC token proof in its first COBS frame, and lone `0` keepalive bytes
//! between frames.

use std::io;
use std::time::Duration;

use rustls::pki_types::ServerName;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use super::frame::HEARTBEAT;
use super::pairing::BluetoothPairing;
use super::{Auth, Deframer};

/// How long the TLS handshake and auth send may take once the underlying byte stream is open.
const HANDSHAKE: Duration = Duration::from_secs(15);
/// Read buffer size for streaming COBS chunks off a TLS stream.
pub const READ_BUFFER: usize = 16 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("couldn't reach edualcd at {address}: {source}")]
    Unreachable {
        address: String,
        #[source]
        source: io::Error,
    },
    #[error("edualcd at {0} didn't answer in time")]
    Slow(String),
    #[error(
        "edualcd at {0} shows another certificate than the one paired with: if it was made anew, \
         pair again with the address `edualcd --pair --bluetooth` prints; if not, something \
         stands between"
    )]
    Certificate(String),
    #[error("the line: {0}")]
    Io(#[source] io::Error),
    #[error(transparent)]
    Frame(#[from] super::Error),
    #[error("the other side hung up")]
    Closed,
    #[error("Bluetooth connections aren't supported on this platform yet")]
    Unsupported,
    #[error(
        "{0} doesn't offer edualcd's Bluetooth service: is `edualcd --bluetooth` running there, \
         and are the two machines paired?"
    )]
    NoService(String),
    #[cfg(windows)]
    #[error("couldn't reach edualcd at {address} over Bluetooth: {source}")]
    Bluetooth {
        address: String,
        #[source]
        source: windows::core::Error,
    },
}

/// Returns the name the window's TLS asks for. The pinned certificate is checked by its SHA-256
/// alone, whatever name it carries.
fn server_name() -> ServerName<'static> {
    ServerName::try_from("edualcd").expect("edualcd is a DNS name")
}

/// Wraps an already-connected byte stream in TLS pinned to `pairing.fingerprint`, and sends the
/// HMAC [`Auth`] frame.
///
/// # Errors
///
/// Fails on TLS handshake failure, certificate mismatch, timeout, or I/O error.
pub async fn connect<S>(stream: S, pairing: &BluetoothPairing) -> Result<TlsStream<S>, Error>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let authority = pairing.address.to_string();
    tokio::time::timeout(HANDSHAKE, handshake(stream, pairing, &authority))
        .await
        .map_err(|_late| Error::Slow(authority))?
}

#[expect(
    clippy::disallowed_types,
    reason = "tokio-rustls takes ClientConfig behind an Arc"
)]
fn connector(config: rustls::ClientConfig) -> TlsConnector {
    TlsConnector::from(std::sync::Arc::new(config))
}

async fn handshake<S>(
    stream: S,
    pairing: &BluetoothPairing,
    authority: &str,
) -> Result<TlsStream<S>, Error>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let connector = connector(super::tls::client(pairing.fingerprint));
    let mut tls = connector
        .connect(server_name(), stream)
        .await
        .map_err(|error| refused_certificate(error, authority))?;
    let auth = Auth::bind(&pairing.token, super::PROTOCOL, Some(pairing.fingerprint));
    send(&mut tls, &auth).await?;
    Ok(tls)
}

/// Turns a TLS handshake failure into [`Error::Certificate`] when the pinned cert mismatched.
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

/// Writes one COBS-framed message and flushes the stream.
pub async fn send<W, T>(writer: &mut W, message: &T) -> Result<(), Error>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let frame = super::frame(message)?;
    writer.write_all(&frame).await.map_err(Error::Io)?;
    writer.flush().await.map_err(Error::Io)
}

/// Writes a single `0` keepalive byte and flushes the stream.
pub async fn send_heartbeat<W>(writer: &mut W) -> Result<(), Error>
where
    W: AsyncWrite + Unpin,
{
    writer.write_all(HEARTBEAT).await.map_err(Error::Io)?;
    writer.flush().await.map_err(Error::Io)
}

/// Reads at most one chunk and returns the next completed message, if any. Returning `Ok(None)`
/// means bytes (a partial message or a heartbeat) arrived, so the line is still alive.
pub async fn next<R, T>(
    reader: &mut R,
    deframer: &mut Deframer<T>,
    buffer: &mut [u8],
) -> Result<Option<T>, Error>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    if let Some(message) = deframer.take() {
        return Ok(Some(message));
    }
    let read = reader.read(buffer).await.map_err(Error::Io)?;
    if read == 0 {
        return Err(Error::Closed);
    }
    let chunk = buffer.get(..read).ok_or(Error::Closed)?;
    deframer.push_with_heartbeats(chunk)?;
    Ok(deframer.take())
}

/// Waits for the next whole message, passing over heartbeats and partial reads.
pub async fn recv<R, T>(
    reader: &mut R,
    deframer: &mut Deframer<T>,
    buffer: &mut [u8],
) -> Result<T, Error>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    loop {
        if let Some(message) = next(reader, deframer, buffer).await? {
            return Ok(message);
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio_rustls::TlsAcceptor;

    use super::*;
    use crate::ipc::pairing::{BluetoothAddress, Fingerprint};
    use crate::ipc::{FromDaemon, PROTOCOL, ToDaemon, Token};

    fn self_signed() -> (Vec<u8>, Vec<u8>, Fingerprint) {
        let cert = rcgen::generate_simple_self_signed(vec!["edualcd".to_owned()])
            .expect("self-signed cert");
        let der = cert.cert.der().to_vec();
        let key = cert.signing_key.serialize_der();
        let fingerprint = Fingerprint::of(&der);
        (der, key, fingerprint)
    }

    #[expect(
        clippy::disallowed_types,
        reason = "tokio-rustls takes ServerConfig behind an Arc"
    )]
    fn acceptor(config: rustls::ServerConfig) -> TlsAcceptor {
        TlsAcceptor::from(std::sync::Arc::new(config))
    }

    #[tokio::test]
    async fn tls_stream_authenticates_and_ignores_heartbeats() {
        let (cert, key, fingerprint) = self_signed();
        let token = Token::new("bt-secret-token".to_owned());
        let pairing = BluetoothPairing {
            address: BluetoothAddress::new([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]),
            fingerprint,
            token: token.clone(),
        };
        let server_tls = crate::ipc::tls::server(cert, key).expect("server tls");
        let acceptor = acceptor(server_tls);
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);

        let server = tokio::spawn(async move {
            let mut tls = acceptor.accept(server_io).await.expect("tls accept");
            let mut deframer = Deframer::<Auth>::default();
            let mut buf = [0u8; 1024];
            let auth = recv(&mut tls, &mut deframer, &mut buf)
                .await
                .expect("auth frame");
            assert!(auth.verifies(&token, PROTOCOL, Some(fingerprint)));

            send_heartbeat(&mut tls).await.expect("heartbeat");
            send(&mut tls, &FromDaemon::Hosted(Vec::new()))
                .await
                .expect("hosted");

            let mut req_deframer = Deframer::<ToDaemon>::default();
            let hello = recv(&mut tls, &mut req_deframer, &mut buf)
                .await
                .expect("hello");
            assert!(matches!(hello, ToDaemon::Hello { protocol: PROTOCOL }));
        });

        let mut tls = connect(client_io, &pairing).await.expect("connected");
        let mut deframer = Deframer::<FromDaemon>::default();
        let mut buf = [0u8; 1024];
        let mut got_hosted = false;
        while !got_hosted {
            if let Some(msg) = next(&mut tls, &mut deframer, &mut buf).await.expect("read") {
                assert!(matches!(msg, FromDaemon::Hosted(_)));
                got_hosted = true;
            }
        }
        send(&mut tls, &ToDaemon::Hello { protocol: PROTOCOL })
            .await
            .expect("sent hello");
        server.await.expect("server done");
    }

    #[tokio::test]
    async fn wrong_certificate_is_refused() {
        let (cert, key, _real_fp) = self_signed();
        let pairing = BluetoothPairing {
            address: BluetoothAddress::new([1, 2, 3, 4, 5, 6]),
            fingerprint: Fingerprint::of(b"wrong-certificate"),
            token: Token::new("t".to_owned()),
        };
        let server_tls = crate::ipc::tls::server(cert, key).expect("server tls");
        let acceptor = acceptor(server_tls);
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(async move { acceptor.accept(server_io).await.is_err() });
        let err = connect(client_io, &pairing).await.expect_err("must fail");
        assert!(matches!(err, Error::Certificate(_)), "{err:?}");
        assert!(
            server.await.expect("server ended"),
            "the handshake went through"
        );
    }
}
