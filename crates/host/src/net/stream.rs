//! A window's line over a raw byte stream (such as Bluetooth RFCOMM): TLS handshake, the opening
//! (a device's proof, or a join code) in the first COBS frame, and concurrent read/write with
//! chunk-level silence tracking.

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_rustls::LazyConfigAcceptor;

use super::line::{Access, Admitted, Entry, Pairing};
use crate::daemon::Line;
use crate::ipc::{
    self, Admission, Deframer, FromDaemon, Opening, PROTOCOL, PairAnswer, PairProof, ToDaemon,
};

/// How long a stream has for its TLS handshake.
const HANDSHAKE: Duration = Duration::from_secs(15);
/// How many stream handshakes and openings are under way at once.
const MOST_HANDSHAKES: usize = 16;
/// How long a stream has to say its opening after TLS completes.
const AUTH_WITHIN: Duration = Duration::from_secs(5);
/// Maximum size of the opening's frame.
const MOST_AUTH: usize = 1024;
/// How often a heartbeat byte is written, and how long a silent stream is kept.
const PING: Duration = Duration::from_secs(15);
const SILENT: Duration = Duration::from_secs(45);
/// Read buffer size for incoming TLS chunks.
const READ_BUFFER: usize = 16 * 1024;

/// A stream whose TLS handshake and opening succeeded, ready to be handed to the daemon.
struct OpenedStream<S> {
    secured: tokio_rustls::server::TlsStream<S>,
    leftover: Vec<u8>,
    admitted: Admitted,
}

/// Serves incoming raw byte streams (such as Bluetooth RFCOMM) over TLS, bounding how many
/// unauthenticated handshakes and openings run at once to [`MOST_HANDSHAKES`]. Once admitted,
/// each line runs on a task of its own.
pub async fn serve_streams<I, S>(
    mut incoming: mpsc::Receiver<I>,
    tls: rustls::ServerConfig,
    access: Access,
    mut prepare: impl FnMut(I) -> Option<S>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut shaking: JoinSet<Option<OpenedStream<S>>> = JoinSet::new();
    loop {
        tokio::select! {
            connection = incoming.recv() => match connection {
                Some(raw) if shaking.len() < MOST_HANDSHAKES => {
                    if let Some(stream) = prepare(raw) {
                        shaking.spawn(handshake_and_open(stream, tls.clone(), access.clone()));
                    }
                }
                Some(_raw) => {
                    tracing::warn!("too many stream handshakes: dropped");
                }
                None => return,
            },
            Some(done) = shaking.join_next() => match done {
                Ok(Some(opened)) => {
                    tokio::spawn(carry_opened(opened, access.clone()));
                }
                Ok(None) => {}
                Err(error) => tracing::error!(%error, "a stream handshake's task failed"),
            },
        }
    }
}

/// Runs the TLS handshake and takes the opening; then carries a line let in until it closes,
/// goes silent or its device is forgotten, or tells a device that joined.
#[cfg(test)]
pub async fn carry_stream<S>(stream: S, tls: rustls::ServerConfig, access: Access)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if let Some(opened) = handshake_and_open(stream, tls, access.clone()).await {
        carry_opened(opened, access).await;
    }
}

/// Runs the TLS handshake and handles the opening frame; returns the admitted stream when a
/// paired device is let in, or `None` once pairing, joining, or refusal is finished.
async fn handshake_and_open<S>(
    stream: S,
    tls: rustls::ServerConfig,
    access: Access,
) -> Option<OpenedStream<S>>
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
            return None;
        }
        Err(_late) => {
            tracing::debug!("a stream TLS handshake took too long");
            return None;
        }
    };
    let mut leftover = Vec::new();
    let opened = before_in::<_, Opening>(&mut secured, &mut leftover).await;
    // A device's proof is answered: a refused one pairs again, rather than trying again.
    let proof = matches!(opened, Some(Opening::Device(_)));
    let entry = match opened {
        Some(opening) => {
            access
                .open(opening, PROTOCOL, ipc::TransportKind::Bluetooth)
                .await
        }
        None => Entry::Refused,
    };
    let admitted = match entry {
        Entry::In(admitted) => {
            if proof && let Err(error) = tell(&mut secured, &Admission::In).await {
                tracing::info!(%error, "a device let in was gone before it was told");
                return None;
            }
            admitted
        }
        Entry::Joined(joined) => {
            match ipc::frame(&joined) {
                Ok(frame) => {
                    if let Err(error) = secured.write_all(&frame).await {
                        tracing::info!(%error, "a device that joined was gone before it was told");
                    }
                }
                Err(error) => tracing::warn!(%error, "a device that joined can't be told"),
            }
            hang_up(secured).await;
            return None;
        }
        Entry::Pairing(pairing) => {
            // A window waits for wartend's answer before it says more.
            if leftover.is_empty() {
                pair(&mut secured, pairing).await;
            } else {
                tracing::info!("a pairing device said more than its opening");
            }
            hang_up(secured).await;
            return None;
        }
        Entry::NotPairing(refused) => {
            if let Err(error) = tell(&mut secured, &PairAnswer::Refused(refused)).await {
                tracing::debug!(%error, "a device refused a pairing was gone before it was told");
            }
            hang_up(secured).await;
            return None;
        }
        Entry::Refused => {
            tracing::info!("a stream line refused: neither a device's proof nor a join code");
            if proof && let Err(error) = tell(&mut secured, &Admission::Refused).await {
                tracing::debug!(%error, "a refused device was gone before it was told");
            }
            hang_up(secured).await;
            return None;
        }
    };
    Some(OpenedStream {
        secured,
        leftover,
        admitted,
    })
}

async fn carry_opened<S>(opened: OpenedStream<S>, access: Access)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let OpenedStream {
        secured,
        leftover,
        admitted,
    } = opened;
    let (line, asks, says) = Line::pair_for(admitted.caller());
    if !access.admit(line).await {
        tracing::debug!("the daemon takes no lines");
        return;
    }
    carry_on(secured, leftover, asks, says, admitted).await;
}

/// Why a message wasn't written to a stream line.
#[derive(Debug, thiserror::Error)]
enum Untold {
    #[error(transparent)]
    Frame(#[from] ipc::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Writes one framed message to the line.
async fn tell<S, T>(stream: &mut S, message: &T) -> Result<(), Untold>
where
    S: AsyncWrite + Unpin,
    T: serde::Serialize,
{
    stream.write_all(&ipc::frame(message)?).await?;
    Ok(stream.flush().await?)
}

/// Answers a device that pairs with a short code, checks its proof, and tells it its last
/// word.
async fn pair<S>(stream: &mut S, pairing: Pairing)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if let Err(error) = tell(stream, pairing.answer()).await {
        tracing::info!(%error, "a pairing device was gone before it was answered");
        return;
    }
    let mut leftover = Vec::new();
    // Its claim, dropped, spends the code as a wrong one.
    let Some(proof) = before_in::<_, PairProof>(stream, &mut leftover).await else {
        tracing::info!("a pairing device went away before its proof");
        return;
    };
    let outcome = pairing.finish(proof).await;
    if let Err(error) = tell(stream, &outcome).await {
        tracing::info!(%error, "a pairing device was gone before it was told");
    }
}

/// Closes the TLS stream, which a joining device takes as its code refused, unless it was told
/// it joined first.
async fn hang_up<S>(mut stream: S)
where
    S: AsyncWrite + Unpin,
{
    if let Err(error) = stream.shutdown().await {
        tracing::debug!(%error, "closing a stream line");
    }
}

/// Reads a COBS frame said before the line is let in, as its opening, within [`AUTH_WITHIN`]
/// and [`MOST_AUTH`]. Any bytes that arrived after the frame's `0` terminator are returned in
/// `leftover`.
async fn before_in<S, T>(stream: &mut S, leftover: &mut Vec<u8>) -> Option<T>
where
    S: AsyncRead + Unpin,
    T: serde::de::DeserializeOwned,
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
        tracing::info!("a stream line let go of: it said nothing in time");
        return None;
    }
    ipc::deframe::<T>(&raw).ok()
}

/// Carries COBS-framed messages over `stream` until it closes, goes silent, or `admitted` is
/// cut. Any chunk read, part of a large message too, counts as hearing from the window.
async fn carry_on<S>(
    stream: S,
    leftover: Vec<u8>,
    asks: mpsc::Sender<ToDaemon>,
    mut says: mpsc::Receiver<FromDaemon>,
    mut admitted: Admitted,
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
            () = admitted.cut() => {
                tracing::info!("a forgotten device's stream line cut");
                if let Err(error) = writer.shutdown().await {
                    tracing::debug!(%error, "a cut stream line was gone");
                }
                return;
            },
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
    use crate::ipc::pake::PairFailed;
    use crate::ipc::{
        DeviceName, DevicesRefused, Join, Joined, PairRefused, ShortCode, Token,
        stream as client_stream,
    };
    use crate::net::Devices;
    use crate::net::devices::Scratch;

    const ADDRESS: BluetoothAddress = BluetoothAddress::new([0x11, 0x22, 0x33, 0x44, 0x55, 0x66]);

    /// A wartend's stream side, each stream carried as it comes.
    struct Served {
        tls: rustls::ServerConfig,
        fingerprint: Fingerprint,
        access: Access,
        lines: mpsc::Receiver<Line>,
        devices: Devices,
        _scratch: Scratch,
    }

    impl Served {
        fn new(test: &str) -> Self {
            let cert = rcgen::generate_simple_self_signed(vec!["wartend".to_owned()])
                .expect("self-signed cert");
            let der = cert.cert.der().to_vec();
            let fingerprint = Fingerprint::of(&der);
            let tls =
                ipc::tls::server(&der, &cert.signing_key.serialize_der()).expect("server tls");
            let scratch = Scratch::new(test);
            let devices = Devices::start(scratch.devices(), true);
            let (lines_tx, lines) = mpsc::channel(4);
            let access = Access::new(devices.clone(), fingerprint, lines_tx);
            Self {
                tls,
                fingerprint,
                access,
                lines,
                devices,
                _scratch: scratch,
            }
        }

        /// Returns the client's end of a new stream, carried on the server's.
        fn stream(&self) -> (tokio::io::DuplexStream, tokio::task::JoinHandle<()>) {
            let (client_io, server_io) = tokio::io::duplex(64 * 1024);
            let carried = carry_stream(server_io, self.tls.clone(), self.access.clone());
            (client_io, tokio::spawn(carried))
        }

        async fn join(&self) -> Result<Joined, client_stream::Error> {
            let code = self.devices.invite().await.expect("a join code").code;
            let join = Join {
                protocol: PROTOCOL,
                code,
                name: DeviceName::parse("laptop").expect("a name"),
            };
            let (client_io, server) = self.stream();
            let joined = client_stream::join(client_io, ADDRESS, self.fingerprint, join).await;
            server.await.expect("server ended");
            joined
        }

        fn pairing(&self, joined: Joined) -> BluetoothPairing {
            BluetoothPairing {
                address: ADDRESS,
                fingerprint: self.fingerprint,
                device: joined.device,
                token: joined.token,
            }
        }
    }

    #[tokio::test]
    async fn a_joined_device_reaches_the_daemon_and_is_answered() {
        let mut served = Served::new("stream-window");
        let joined = served.join().await.expect("joined");
        let pairing = served.pairing(joined);
        let (client_io, server) = served.stream();
        let mut client = client_stream::connect(client_io, &pairing)
            .await
            .expect("connected");
        client_stream::send(&mut client, &ToDaemon::Hello { protocol: PROTOCOL })
            .await
            .expect("hello sent");

        let mut line = served.lines.recv().await.expect("admitted line");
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

    /// Returns a code in `right`'s slot with other words.
    fn other_than(right: &ShortCode) -> ShortCode {
        let words = if right.to_string().ends_with("-zoom-zoom") {
            "abacus-abacus"
        } else {
            "zoom-zoom"
        };
        format!("{}-{words}", right.slot())
            .parse()
            .expect("a short code")
    }

    async fn pair(
        served: &Served,
        code: &ShortCode,
    ) -> Result<(Joined, Fingerprint), client_stream::Error> {
        let (client_io, server) = served.stream();
        let paired = client_stream::pair(
            client_io,
            ADDRESS,
            code,
            DeviceName::parse("laptop").expect("a name"),
        )
        .await;
        server.await.expect("server ended");
        paired
    }

    #[tokio::test]
    async fn a_device_pairs_with_the_short_code_and_reaches_the_daemon() {
        let mut served = Served::new("stream-short");
        let short = served.devices.invite().await.expect("codes").short;
        let (joined, pinned) = pair(&served, &short).await.expect("paired");
        assert_eq!(pinned, served.fingerprint);
        let pairing = served.pairing(joined);
        let (client_io, server) = served.stream();
        let mut client = client_stream::connect(client_io, &pairing)
            .await
            .expect("connected");
        client_stream::send(&mut client, &ToDaemon::Hello { protocol: PROTOCOL })
            .await
            .expect("hello sent");
        let mut line = served.lines.recv().await.expect("admitted line");
        let hello = line.requests.recv().await.expect("hello arrived");
        assert!(matches!(hello, ToDaemon::Hello { protocol: PROTOCOL }));
        drop(client);
        server.await.expect("server ended");
    }

    #[tokio::test]
    async fn a_wrong_short_code_is_told_so_and_spent() {
        let served = Served::new("stream-short-wrong");
        let right = served.devices.invite().await.expect("codes").short;
        let wrong = pair(&served, &other_than(&right)).await;
        assert!(
            matches!(
                wrong,
                Err(client_stream::Error::Pairing(PairFailed::WrongCode))
            ),
            "{wrong:?}"
        );
        let spent = pair(&served, &right).await;
        assert!(
            matches!(
                spent,
                Err(client_stream::Error::Pairing(PairFailed::Refused(
                    PairRefused::NoCode
                )))
            ),
            "{spent:?}"
        );
    }

    #[tokio::test]
    async fn pairing_is_refused_after_wrong_codes_in_a_row() {
        let served = Served::new("stream-short-blocked");
        for _ in 0..3 {
            let right = served.devices.invite().await.expect("codes").short;
            pair(&served, &other_than(&right))
                .await
                .expect_err("a wrong code");
        }
        assert!(matches!(
            served.devices.invite().await,
            Err(DevicesRefused::Blocked { .. })
        ));
        let any = "1-acorn-ember".parse().expect("a short code");
        let refused = pair(&served, &any).await;
        assert!(
            matches!(
                refused,
                Err(client_stream::Error::Pairing(PairFailed::Refused(
                    PairRefused::Blocked
                )))
            ),
            "{refused:?}"
        );
    }

    #[tokio::test]
    async fn a_wrong_token_is_refused_and_told_so() {
        let mut served = Served::new("stream-wrong");
        let joined = served.join().await.expect("joined");
        let pairing = served.pairing(Joined {
            device: joined.device,
            token: Token::new("a guess".to_owned()),
        });
        let (client_io, server) = served.stream();
        let refused = client_stream::connect(client_io, &pairing).await;
        assert!(
            matches!(refused, Err(client_stream::Error::Refused)),
            "{refused:?}"
        );
        server.await.expect("server ended");
        assert!(served.lines.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_used_join_code_is_refused() {
        let served = Served::new("stream-used");
        let code = served.devices.invite().await.expect("a join code").code;
        let join = Join {
            protocol: PROTOCOL,
            code,
            name: DeviceName::parse("laptop").expect("a name"),
        };
        let (first, _carried) = served.stream();
        client_stream::join(first, ADDRESS, served.fingerprint, join.clone())
            .await
            .expect("joined");
        let (second, _carried) = served.stream();
        let again = client_stream::join(second, ADDRESS, served.fingerprint, join).await;
        assert!(
            matches!(again, Err(client_stream::Error::CodeRefused)),
            "{again:?}"
        );
    }

    #[tokio::test]
    async fn a_forgotten_devices_stream_is_cut_and_refused_when_it_comes_again() {
        let mut served = Served::new("stream-forgotten");
        let joined = served.join().await.expect("joined");
        let device = joined.device;
        let pairing = served.pairing(joined);
        let (client_io, server) = served.stream();
        let mut client = client_stream::connect(client_io, &pairing)
            .await
            .expect("connected");
        let _line = served.lines.recv().await.expect("admitted line");
        served.devices.forget(device).await.expect("forgotten");
        server.await.expect("the stream is cut");
        let mut deframer = Deframer::<FromDaemon>::default();
        let mut buf = [0u8; 256];
        let closed = client_stream::recv(&mut client, &mut deframer, &mut buf).await;
        assert!(
            matches!(closed, Err(client_stream::Error::Closed)),
            "{closed:?}"
        );
        let (again, _carried) = served.stream();
        let refused = client_stream::connect(again, &pairing).await;
        assert!(
            matches!(refused, Err(client_stream::Error::Refused)),
            "{refused:?}"
        );
    }

    #[tokio::test]
    async fn too_many_stalled_stream_handshakes_are_dropped() {
        let served = Served::new("stream-cap");
        let (tx, rx) = mpsc::channel(MOST_HANDSHAKES + 4);
        let server = tokio::spawn(serve_streams(
            rx,
            served.tls.clone(),
            served.access.clone(),
            Some,
        ));
        let mut held = Vec::new();
        for _ in 0..MOST_HANDSHAKES {
            let (client, server_end) = tokio::io::duplex(256);
            tx.send(server_end).await.expect("queued");
            held.push(client);
        }
        // Let the server take all MOST_HANDSHAKES stalled connections into its JoinSet.
        for _ in 0..=MOST_HANDSHAKES {
            tokio::task::yield_now().await;
        }
        let (mut overflow, server_end) = tokio::io::duplex(256);
        tx.send(server_end).await.expect("queued overflow");
        let mut buf = [0u8; 8];
        let read = tokio::time::timeout(Duration::from_secs(2), overflow.read(&mut buf))
            .await
            .expect("overflow dropped immediately")
            .expect("eof");
        assert_eq!(read, 0);
        drop(tx);
        drop(held);
        server.await.expect("server stopped");
    }
}
