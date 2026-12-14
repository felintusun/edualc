//! edualcd's network line end to end, as far as the daemon's side of it.

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{self, Message};

use super::*;
use crate::ipc::pairing::{Pairing, Server};
use crate::ipc::{Auth, DeviceName, Join, Token, ws};
use crate::net::devices::Scratch;

type Client = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

/// An edualcd's network side, listening.
struct Served {
    port: u16,
    fingerprint: Fingerprint,
    lines: mpsc::Receiver<Line>,
    devices: Devices,
    _scratch: Scratch,
}

async fn served(test: &str) -> Served {
    let made =
        rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).expect("a certificate");
    let certificate = made.cert.der().to_vec();
    let fingerprint = Fingerprint::of(&certificate);
    let tls =
        ipc::tls::server(&certificate, &made.signing_key.serialize_der()).expect("TLS serves");
    let scratch = Scratch::new(test);
    let devices = Devices::start(scratch.devices(), true);
    let (lines, taken) = mpsc::channel(8);
    let app = router(Access::new(devices.clone(), fingerprint, lines));
    let port = {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        probe.local_addr().expect("its address").port()
    };
    let listen = SocketAddr::from(([127, 0, 0, 1], port));
    tokio::spawn(crate::net::serve(listen, tls, app));
    // Listening before it is reached.
    for _ in 0..100 {
        if TcpStream::connect(listen).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Served {
        port,
        fingerprint,
        lines: taken,
        devices,
        _scratch: scratch,
    }
}

impl Served {
    /// Makes a join code and joins with it, as a new device does.
    async fn join(&self) -> Result<Joined, ws::Error> {
        let code = self.devices.invite().await.expect("a join code").code;
        self.join_with(code).await
    }

    async fn join_with(&self, code: crate::ipc::JoinCode) -> Result<Joined, ws::Error> {
        let join = Join {
            protocol: PROTOCOL,
            code,
            name: DeviceName::parse("phone").expect("a name"),
        };
        ws::join("localhost", self.port, self.fingerprint, join).await
    }

    fn proof(&self, joined: &Joined) -> Message {
        opening(&Opening::Device(Auth::bind(
            joined.device,
            &joined.token,
            PROTOCOL,
            self.fingerprint,
        )))
    }
}

async fn connect(served: &Served, protocol: u32) -> Result<Client, tungstenite::Error> {
    let tcp = TcpStream::connect(("127.0.0.1", served.port))
        .await
        .expect("connects");
    let tls = ipc::tls::client(served.fingerprint);
    let url = format!(
        "wss://localhost:{}/api/line?protocol={protocol}",
        served.port
    );
    tokio_tungstenite::client_async_tls_with_config(
        url,
        tcp,
        None,
        Some(tokio_tungstenite::Connector::Rustls(tls.into())),
    )
    .await
    .map(|(client, _response)| client)
}

fn opening(message: &impl serde::Serialize) -> Message {
    Message::Binary(ipc::frame(message).expect("a frame").into())
}

async fn next(client: &mut Client) -> Option<Message> {
    loop {
        match tokio::time::timeout(Duration::from_secs(8), client.next()).await {
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => {}
            Ok(Some(Ok(message))) => return Some(message),
            Ok(Some(Err(_)) | None) | Err(_) => return None,
        }
    }
}

/// Returns whether the line was closed as refused, which a window takes as a sign to pair
/// again.
async fn closed_as_refused(client: &mut Client) -> bool {
    matches!(
        next(client).await,
        Some(Message::Close(Some(frame))) if frame.code == REFUSED.into()
    )
}

/// Returns the line of a device's window, let in, after its hello.
async fn window(served: &mut Served, joined: &Joined) -> (Client, Line) {
    let mut client = connect(served, PROTOCOL).await.expect("the line opens");
    client.send(served.proof(joined)).await.expect("sent");
    client
        .send(opening(&ToDaemon::Hello { protocol: PROTOCOL }))
        .await
        .expect("sent");
    let mut line = tokio::time::timeout(Duration::from_secs(5), served.lines.recv())
        .await
        .expect("in time")
        .expect("a line");
    assert!(matches!(
        line.requests.recv().await,
        Some(ToDaemon::Hello { protocol }) if protocol == PROTOCOL
    ));
    (client, line)
}

#[tokio::test]
async fn a_joined_devices_line_is_a_window_of_the_daemon() {
    let mut served = served("window").await;
    let joined = served.join().await.expect("joined");
    let (mut client, line) = window(&mut served, &joined).await;
    line.outbox
        .send(FromDaemon::Hosted(Vec::new()))
        .await
        .expect("sent");
    let Some(Message::Binary(frame)) = next(&mut client).await else {
        panic!("what the daemon says reaches the window");
    };
    let mut deframer = Deframer::<FromDaemon>::default();
    deframer.push(&frame).expect("a frame");
    assert!(matches!(deframer.take(), Some(FromDaemon::Hosted(hosted)) if hosted.is_empty()));
}

#[tokio::test]
async fn a_join_code_joins_one_device_once() {
    let mut served = served("once").await;
    let code = served.devices.invite().await.expect("a join code").code;
    let joined = served.join_with(code.clone()).await.expect("joined");
    let again = served.join_with(code).await;
    assert!(matches!(again, Err(ws::Error::CodeRefused)), "{again:?}");
    assert!(served.lines.try_recv().is_err(), "joining makes no line");
    let listed = served.devices.list().await.expect("the devices");
    assert_eq!(
        listed.iter().map(|device| device.id).collect::<Vec<_>>(),
        vec![joined.device]
    );
}

#[tokio::test]
async fn a_forgotten_devices_line_is_cut_as_refused() {
    let mut served = served("forgotten").await;
    let joined = served.join().await.expect("joined");
    let (mut client, _line) = window(&mut served, &joined).await;
    served
        .devices
        .forget(joined.device)
        .await
        .expect("forgotten");
    assert!(closed_as_refused(&mut client).await);

    let mut again = connect(&served, PROTOCOL).await.expect("the line opens");
    again.send(served.proof(&joined)).await.expect("sent");
    assert!(closed_as_refused(&mut again).await);
    assert!(served.lines.try_recv().is_err(), "no line for it");
}

#[tokio::test]
async fn a_wrong_token_is_refused_and_no_line_is_made() {
    let mut served = served("wrong").await;
    let joined = served.join().await.expect("joined");
    let guessed = Joined {
        device: joined.device,
        token: Token::new("a guess".to_owned()),
    };
    let mut client = connect(&served, PROTOCOL).await.expect("the line opens");
    client.send(served.proof(&guessed)).await.expect("sent");
    assert!(closed_as_refused(&mut client).await);
    assert!(served.lines.try_recv().is_err(), "no line for it");
}

#[tokio::test]
async fn a_proof_for_another_protocol_or_certificate_is_refused() {
    let mut served = served("drift").await;
    let joined = served.join().await.expect("joined");

    // The address asks for PROTOCOL, but the proof is made for PROTOCOL - 1.
    let mut drifted_protocol = connect(&served, PROTOCOL).await.expect("the line opens");
    let older = Auth::bind(
        joined.device,
        &joined.token,
        PROTOCOL - 1,
        served.fingerprint,
    );
    drifted_protocol
        .send(opening(&Opening::Device(older)))
        .await
        .expect("sent");
    assert!(closed_as_refused(&mut drifted_protocol).await);

    // The right token and protocol, for another certificate than this server's.
    let mut other_certificate = connect(&served, PROTOCOL).await.expect("the line opens");
    let elsewhere = Auth::bind(
        joined.device,
        &joined.token,
        PROTOCOL,
        Fingerprint::of(b"different certificate"),
    );
    other_certificate
        .send(opening(&Opening::Device(elsewhere)))
        .await
        .expect("sent");
    assert!(closed_as_refused(&mut other_certificate).await);

    assert!(served.lines.try_recv().is_err(), "no line for any");
}

#[tokio::test]
async fn a_demo_opening_isnt_let_in_where_devices_join() {
    let mut served = served("demo").await;
    let mut client = connect(&served, PROTOCOL).await.expect("the line opens");
    client
        .send(opening(&Opening::Demo { protocol: PROTOCOL }))
        .await
        .expect("sent");
    assert!(closed_as_refused(&mut client).await);
    assert!(served.lines.try_recv().is_err(), "no line for it");
}

#[tokio::test]
async fn what_isnt_an_opening_in_a_frame_of_its_own_is_refused() {
    let mut served = served("not-opening").await;
    // A message first, as if the line were let in already.
    let mut first = connect(&served, PROTOCOL).await.expect("the line opens");
    first
        .send(opening(&ToDaemon::Hello { protocol: PROTOCOL }))
        .await
        .expect("sent");
    assert!(closed_as_refused(&mut first).await);
    // A frame far larger than an opening.
    let mut large = connect(&served, PROTOCOL).await.expect("the line opens");
    large
        .send(Message::Binary(vec![1u8; 4096].into()))
        .await
        .expect("sent");
    assert!(closed_as_refused(&mut large).await);
    // Text.
    let mut text = connect(&served, PROTOCOL).await.expect("the line opens");
    text.send(Message::Text("secret".into()))
        .await
        .expect("sent");
    assert!(closed_as_refused(&mut text).await);
    assert!(served.lines.try_recv().is_err(), "no line for any");
}

#[tokio::test]
async fn a_line_that_says_nothing_in_time_is_closed() {
    let mut served = served("silent").await;
    let mut silent = connect(&served, PROTOCOL).await.expect("the line opens");
    // Not as a wrong token is: a window told that pairs again, and a slow network is no reason.
    match next(&mut silent).await {
        Some(Message::Close(Some(frame))) => assert_ne!(frame.code, REFUSED.into()),
        Some(Message::Close(None)) | None => {}
        Some(other) => panic!("closed, not {other:?}"),
    }
    assert!(served.lines.try_recv().is_err(), "no line for it");
}

#[tokio::test]
async fn a_line_of_another_protocol_is_refused_before_it_opens() {
    let served = served("protocol").await;
    match connect(&served, PROTOCOL + 1).await {
        Err(tungstenite::Error::Http(response)) => assert_eq!(response.status(), 409),
        Ok(_) => panic!("opened"),
        Err(other) => panic!("refused as another version, not {other}"),
    }
}

#[tokio::test]
async fn another_certificate_than_the_one_paired_with_is_refused() {
    let served = served("certificate").await;
    let joined = served.join().await.expect("joined");
    let server = Server::Paired(Pairing {
        host: "localhost".to_owned(),
        port: served.port,
        fingerprint: Fingerprint::of(b"another certificate"),
        device: joined.device,
        token: joined.token,
    });
    let address = SocketAddr::from(([127, 0, 0, 1], served.port));
    let reached = ws::connect(&server, &[address]).await;
    assert!(
        matches!(reached, Err(ws::Error::Certificate(_))),
        "{:?}",
        reached.map(|_line| ())
    );
}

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

#[test]
fn origin_header_must_match_host_and_port() {
    assert!(origin_matches_host(
        "https://localhost:7878",
        "localhost:7878"
    ));
    assert!(origin_matches_host(
        "https://Desktop.Local:7878",
        "desktop.local:7878"
    ));
    assert!(origin_matches_host("https://example.com", "example.com"));
    assert!(origin_matches_host(
        "https://example.com",
        "example.com:443"
    ));
    assert!(origin_matches_host("https://[::1]:7878", "[::1]:7878"));

    assert!(!origin_matches_host("null", "localhost:7878"));
    assert!(!origin_matches_host(
        "https://evil.example",
        "localhost:7878"
    ));
    assert!(!origin_matches_host(
        "https://localhost:9999",
        "localhost:7878"
    ));
    assert!(!origin_matches_host(
        "https://localhost:7878/path",
        "localhost:7878"
    ));
    assert!(!origin_matches_host(
        "javascript://localhost:7878",
        "localhost:7878"
    ));
}

#[tokio::test]
async fn cross_origin_websocket_is_forbidden_and_responses_carry_csp() {
    let served = served("origin").await;
    let url = format!(
        "wss://localhost:{}/api/line?protocol={PROTOCOL}",
        served.port
    );
    let request_with = |origin: &str| {
        let mut request = tungstenite::client::IntoClientRequest::into_client_request(url.clone())
            .expect("request");
        request.headers_mut().insert(
            axum::http::header::ORIGIN,
            axum::http::HeaderValue::from_str(origin).expect("header"),
        );
        request
    };
    let dial = |origin: &str| {
        let request = request_with(origin);
        async move {
            let tcp = TcpStream::connect(("127.0.0.1", served.port))
                .await
                .expect("connects");
            let tls = ipc::tls::client(served.fingerprint);
            tokio_tungstenite::client_async_tls_with_config(
                request,
                tcp,
                None,
                Some(tokio_tungstenite::Connector::Rustls(tls.into())),
            )
            .await
        }
    };

    let refused = dial("https://evil.example").await;
    match refused {
        Err(tungstenite::Error::Http(response)) => {
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert!(
                response
                    .headers()
                    .get(axum::http::header::CONTENT_SECURITY_POLICY)
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|csp| csp.contains("frame-ancestors 'none'"))
            );
            assert_eq!(
                response
                    .headers()
                    .get(axum::http::header::X_CONTENT_TYPE_OPTIONS)
                    .and_then(|value| value.to_str().ok()),
                Some("nosniff")
            );
        }
        other => panic!("expected 403 HTTP response, got {other:?}"),
    }

    let same_origin = dial(&format!("https://localhost:{}", served.port)).await;
    assert!(same_origin.is_ok(), "same-origin WebSocket upgrades");
}
