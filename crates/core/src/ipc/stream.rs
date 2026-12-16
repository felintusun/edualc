//! A native window's line over a raw byte stream (such as Bluetooth RFCOMM): TLS with wartend's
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
use super::pairing::{BluetoothAddress, BluetoothPairing, Fingerprint};
use super::pake::{PairFailed, Pairing};
use super::{Admission, Auth, Deframer, DeviceName, Join, Joined, Opening, ShortCode};

/// How long the TLS handshake and auth send may take once the underlying byte stream is open.
const HANDSHAKE: Duration = Duration::from_secs(15);
/// Read buffer size for streaming COBS chunks off a TLS stream.
pub const READ_BUFFER: usize = 16 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("couldn't reach wartend at {address}: {source}")]
    Unreachable {
        address: String,
        #[source]
        source: io::Error,
    },
    #[error("wartend at {0} didn't answer in time")]
    Slow(String),
    #[error(
        "wartend at {0} shows another certificate than the one paired with: if it was made anew, \
         pair again with the address `wartend --pair` prints; if not, something stands between"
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
    #[error("wartend refused the join code: it was used or it expired; pair with a new one")]
    CodeRefused,
    #[error(transparent)]
    Pairing(#[from] PairFailed),
    #[error(
        "wartend doesn't know this device any more: pair again with the address `wartend \
         --pair` prints"
    )]
    Refused,
    #[error(
        "{0} doesn't offer wartend's Bluetooth service: is `wartend --bluetooth` running there, \
         and are the two machines paired?"
    )]
    NoService(String),
    #[cfg(windows)]
    #[error("couldn't reach wartend at {address} over Bluetooth: {source}")]
    Bluetooth {
        address: String,
        #[source]
        source: windows::core::Error,
    },
    #[cfg(windows)]
    #[error("couldn't look for wartend over Bluetooth: {0}")]
    BluetoothDiscover(#[source] windows::core::Error),
    #[cfg(target_os = "linux")]
    #[error("couldn't reach wartend at {address} over Bluetooth: {source}")]
    Bluez {
        address: String,
        #[source]
        source: zbus::Error,
    },
    #[cfg(target_os = "linux")]
    #[error("couldn't look for wartend over Bluetooth (is bluetoothd running?): {0}")]
    BluezDiscover(#[source] zbus::Error),
}

/// Returns the name the window's TLS asks for. The pinned certificate is checked by its SHA-256
/// alone, whatever name it carries.
fn server_name() -> ServerName<'static> {
    ServerName::try_from("wartend").expect("wartend is a DNS name")
}

/// Wraps an already-connected byte stream in TLS pinned to `pairing.fingerprint`, shows the
/// device's proof, and returns the line once wartend let it in.
///
/// # Errors
///
/// [`Error::Refused`] if wartend doesn't take the device's proof; fails as well on TLS handshake
/// failure, certificate mismatch, timeout, or I/O error.
pub async fn connect<S>(stream: S, pairing: &BluetoothPairing) -> Result<TlsStream<S>, Error>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let authority = pairing.address.to_string();
    let opening = Opening::Device(Auth::bind(
        pairing.device,
        &pairing.token,
        super::PROTOCOL,
        pairing.fingerprint,
    ));
    let opened = async {
        let mut tls = handshake(stream, pairing.fingerprint, &opening, &authority).await?;
        match admission(&mut tls).await? {
            Admission::In => Ok(tls),
            Admission::Refused => Err(Error::Refused),
        }
    };
    tokio::time::timeout(HANDSHAKE, opened)
        .await
        .map_err(|_late| Error::Slow(authority))?
}

/// Reads the frame wartend answers a device's proof with, a byte at a time, so that nothing
/// after it is taken from the line: what wartend says next may follow at once. Heartbeats
/// before it are passed over.
async fn admission<S>(stream: &mut S) -> Result<Admission, Error>
where
    S: AsyncRead + Unpin,
{
    // The frame of either answer is a few bytes.
    const LONGEST: usize = 16;
    let mut frame = Vec::new();
    loop {
        let byte = stream.read_u8().await.map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                Error::Closed
            } else {
                Error::Io(error)
            }
        })?;
        match byte {
            0 if frame.is_empty() => {}
            0 => return Ok(super::deframe(&frame)?),
            _ if frame.len() >= LONGEST => return Err(super::Error::Oversized.into()),
            _ => frame.push(byte),
        }
    }
}

/// Joins wartend as a new device over an already-connected byte stream to `address`, in TLS
/// pinned to `fingerprint`: shows it `join` and returns the device's id and token.
///
/// # Errors
///
/// [`Error::CodeRefused`] if wartend hung up rather than take the code, and as [`connect`]
/// fails otherwise.
pub async fn join<S>(
    stream: S,
    address: BluetoothAddress,
    fingerprint: Fingerprint,
    join: Join,
) -> Result<Joined, Error>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let authority = address.to_string();
    let joined = async {
        let mut tls = handshake(stream, fingerprint, &Opening::Join(join), &authority).await?;
        let mut buffer = vec![0; READ_BUFFER];
        match recv(&mut tls, &mut Deframer::default(), &mut buffer).await {
            Err(Error::Closed) => Err(Error::CodeRefused),
            answered => answered,
        }
    };
    tokio::time::timeout(HANDSHAKE, joined)
        .await
        .map_err(|_late| Error::Slow(authority))?
}

/// Pairs with wartend as a new device over an already-connected byte stream to `address`, with
/// the short code `code`, by the name `name`: returns the device's id and token, and the
/// certificate to pin from then on.
///
/// # Errors
///
/// [`Error::Pairing`] if wartend didn't take the code or doesn't know it, and as [`connect`]
/// fails otherwise.
pub async fn pair<S>(
    stream: S,
    address: BluetoothAddress,
    code: &ShortCode,
    name: DeviceName,
) -> Result<(Joined, Fingerprint), Error>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let authority = address.to_string();
    let paired = async {
        let connector = connector(super::tls::pairing_client());
        let mut tls = connector
            .connect(server_name(), stream)
            .await
            .map_err(|error| refused_certificate(error, &authority))?;
        let seen = super::tls::seen(tls.get_ref().1)
            .ok_or_else(|| Error::Certificate(authority.clone()))?;
        let (pairing, opening) = Pairing::start(code, name);
        send(&mut tls, &opening).await?;
        let mut buffer = vec![0; READ_BUFFER];
        let answer = recv(&mut tls, &mut Deframer::default(), &mut buffer).await?;
        let (confirming, proof) = pairing.answered(answer, seen)?;
        send(&mut tls, &proof).await?;
        let outcome = recv(&mut tls, &mut Deframer::default(), &mut buffer).await?;
        Ok(confirming.outcome(outcome)?)
    };
    tokio::time::timeout(HANDSHAKE, paired)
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

/// Wraps `stream` in TLS trusting the certificate whose SHA-256 is `pinned` alone, and says
/// `opening` first.
async fn handshake<S>(
    stream: S,
    pinned: Fingerprint,
    opening: &Opening,
    authority: &str,
) -> Result<TlsStream<S>, Error>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let connector = connector(super::tls::client(pinned));
    let mut tls = connector
        .connect(server_name(), stream)
        .await
        .map_err(|error| refused_certificate(error, authority))?;
    send(&mut tls, opening).await?;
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
    use crate::ipc::{DeviceId, DeviceName, FromDaemon, JoinCode, PROTOCOL, ToDaemon, Token};

    fn self_signed() -> (Vec<u8>, Vec<u8>, Fingerprint) {
        let cert = rcgen::generate_simple_self_signed(vec!["wartend".to_owned()])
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
        let device = DeviceId::default().next();
        let pairing = BluetoothPairing {
            address: BluetoothAddress::new([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]),
            fingerprint,
            device,
            token: token.clone(),
        };
        let server_tls = crate::ipc::tls::server(&cert, &key).expect("server tls");
        let acceptor = acceptor(server_tls);
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);

        let server = tokio::spawn(async move {
            let mut tls = acceptor.accept(server_io).await.expect("tls accept");
            let mut deframer = Deframer::<Opening>::default();
            let mut buf = [0u8; 1024];
            let opening = recv(&mut tls, &mut deframer, &mut buf)
                .await
                .expect("opening frame");
            let Opening::Device(auth) = opening else {
                panic!("the device didn't show its proof: {opening:?}");
            };
            assert_eq!(auth.device, device);
            assert!(auth.verifies(&token, PROTOCOL, fingerprint));
            send(&mut tls, &Admission::In).await.expect("let in");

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
            device: DeviceId::default(),
            token: Token::new("t".to_owned()),
        };
        let server_tls = crate::ipc::tls::server(&cert, &key).expect("server tls");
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

    fn joining() -> Join {
        Join {
            protocol: PROTOCOL,
            code: JoinCode::new("a join code".to_owned()),
            name: DeviceName::parse("phone").expect("a device name"),
        }
    }

    #[tokio::test]
    async fn a_join_code_is_traded_for_the_device_and_its_token() {
        let (cert, key, fingerprint) = self_signed();
        let acceptor = acceptor(crate::ipc::tls::server(&cert, &key).expect("server tls"));
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let joined = Joined {
            device: DeviceId::default().next(),
            token: Token::new("the device's own token".to_owned()),
        };
        let answer = joined.clone();
        let server = tokio::spawn(async move {
            let mut tls = acceptor.accept(server_io).await.expect("tls accept");
            let mut buffer = [0u8; 1024];
            let opening: Opening = recv(&mut tls, &mut Deframer::default(), &mut buffer)
                .await
                .expect("opening frame");
            send(&mut tls, &answer).await.expect("joined");
            opening
        });

        let address = BluetoothAddress::new([1, 2, 3, 4, 5, 6]);
        let got = join(client_io, address, fingerprint, joining())
            .await
            .expect("joined");
        assert_eq!(got, joined);
        assert_eq!(
            server.await.expect("server ended"),
            Opening::Join(joining())
        );
    }

    #[tokio::test]
    async fn a_refused_code_is_told_apart_from_a_lost_line() {
        let (cert, key, fingerprint) = self_signed();
        let acceptor = acceptor(crate::ipc::tls::server(&cert, &key).expect("server tls"));
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(async move {
            let mut tls = acceptor.accept(server_io).await.expect("tls accept");
            let mut buffer = [0u8; 1024];
            let _opening: Opening = recv(&mut tls, &mut Deframer::default(), &mut buffer)
                .await
                .expect("opening frame");
            tls.shutdown().await.expect("hung up");
        });

        let address = BluetoothAddress::new([1, 2, 3, 4, 5, 6]);
        let err = join(client_io, address, fingerprint, joining())
            .await
            .expect_err("the code was refused");
        assert!(matches!(err, Error::CodeRefused), "{err:?}");
        server.await.expect("server ended");
    }

    #[tokio::test]
    async fn a_refused_device_is_told_apart_from_a_lost_line() {
        let (cert, key, fingerprint) = self_signed();
        let acceptor = acceptor(crate::ipc::tls::server(&cert, &key).expect("server tls"));
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(async move {
            let mut tls = acceptor.accept(server_io).await.expect("tls accept");
            let mut buffer = [0u8; 1024];
            let _opening: Opening = recv(&mut tls, &mut Deframer::default(), &mut buffer)
                .await
                .expect("opening frame");
            send(&mut tls, &Admission::Refused).await.expect("refused");
            tls.shutdown().await.expect("hung up");
        });

        let pairing = BluetoothPairing {
            address: BluetoothAddress::new([1, 2, 3, 4, 5, 6]),
            fingerprint,
            device: DeviceId::default().next(),
            token: Token::new("forgotten".to_owned()),
        };
        let err = connect(client_io, &pairing)
            .await
            .expect_err("the device was refused");
        assert!(matches!(err, Error::Refused), "{err:?}");
        server.await.expect("server ended");
    }
}
