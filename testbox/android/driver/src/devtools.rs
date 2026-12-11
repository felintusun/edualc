//! The app's page, through its WebView's devtools socket (a debug build's WebView offers one:
//! wry's `setWebContentsDebuggingEnabled`), forwarded by adb to a port here.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpStream;
use std::time::Duration;

use crate::external::devtools::{Call, Method, Params, Reply, Target};
use tungstenite::{Message, WebSocket};

/// Longer than any page script waits: past it, the page hangs.
const ANSWERING: Duration = Duration::from_secs(180);

/// Why the page wasn't driven.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the app's WebView shows no page to drive")]
    NoPage,
    #[error("the devtools line failed: {0}")]
    Line(#[from] std::io::Error),
    #[error("the devtools socket failed: {0}")]
    Socket(#[from] tungstenite::Error),
    #[error("the devtools socket said what doesn't read: {0}")]
    Unreadable(#[from] serde_json::Error),
    #[error("the devtools socket refused the script: {0}")]
    Refused(String),
    #[error("the page's script failed: {0}")]
    Thrown(String),
    #[error("the page's script answered other than with text: {0}")]
    NotText(String),
}

/// The page, with the devtools line to it.
pub struct Page {
    socket: WebSocket<TcpStream>,
    last: u64,
}

impl Page {
    /// Opens the page the WebView forwarded to `port` shows. The WebView opens its socket as
    /// it is made, so it answers once `am start -W` has seen the app's first frame.
    ///
    /// # Errors
    ///
    /// Fails if the socket doesn't answer, shows no page, or its handshake fails.
    pub fn open(port: u16) -> Result<Self, Error> {
        let path = page_path(port)?;
        let stream = TcpStream::connect(("127.0.0.1", port))?;
        stream.set_read_timeout(Some(ANSWERING))?;
        let (socket, _response) =
            tungstenite::client(format!("ws://127.0.0.1:{port}{path}"), stream).map_err(
                |error| match error {
                    tungstenite::HandshakeError::Failure(error) => Error::Socket(error),
                    tungstenite::HandshakeError::Interrupted(_) => {
                        Error::Line(std::io::ErrorKind::WouldBlock.into())
                    }
                },
            )?;
        Ok(Self { socket, last: 0 })
    }

    /// Runs `body` as an async function in the page, with `waitFor` (see [`WAIT_FOR`]) at hand,
    /// and returns the text it resolves to.
    ///
    /// # Errors
    ///
    /// Fails if the line fails, or the script throws or resolves to other than text.
    pub fn run(&mut self, body: &str) -> Result<String, Error> {
        self.last += 1;
        let expression = format!("(async () => {{\n{WAIT_FOR}\n{body}\n}})()");
        let call = Call {
            id: self.last,
            method: Method::Evaluate,
            params: Params {
                expression: &expression,
                await_promise: true,
                return_by_value: true,
            },
        };
        self.socket
            .send(Message::text(serde_json::to_string(&call)?))?;
        loop {
            let Message::Text(text) = self.socket.read()? else {
                continue;
            };
            let reply: Reply = serde_json::from_str(&text)?;
            if reply.id != Some(self.last) {
                continue;
            }
            if let Some(refusal) = reply.error {
                return Err(Error::Refused(refusal.message));
            }
            let Some(evaluated) = reply.result else {
                return Err(Error::Refused("an answer without a result".to_owned()));
            };
            if let Some(thrown) = evaluated.exception_details {
                return Err(Error::Thrown(
                    thrown
                        .exception
                        .and_then(|exception| exception.description)
                        .unwrap_or(thrown.text),
                ));
            }
            return match evaluated.result.value {
                Some(serde_json::Value::String(text)) => Ok(text),
                other => Err(Error::NotText(format!("{other:?}"))),
            };
        }
    }
}

/// Asks the WebView which pages it shows, and returns the devtools path of the first.
fn page_path(port: u16) -> Result<String, Error> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(ANSWERING))?;
    // HTTP/1.1: the WebView answers an HTTP/1.0 request with nothing.
    stream.write_all(
        format!("GET /json/list HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    )?;
    // The answer is as long as its head says: the WebView keeps the connection open after it.
    let mut answer = BufReader::new(stream);
    let mut length = None;
    loop {
        let mut line = String::new();
        if answer.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let mut body = vec![0; length.ok_or(Error::NoPage)?];
    answer.read_exact(&mut body)?;
    let targets: Vec<Target> = serde_json::from_slice(&body)?;
    targets
        .into_iter()
        .filter(|target| target.kind == "page")
        .find_map(|target| {
            let url = target.web_socket_debugger_url?;
            let at = url.find("/devtools/")?;
            url.get(at..).map(str::to_owned)
        })
        .ok_or(Error::NoPage)
}

/// A page function: resolves with what `test` returns once it is truthy, looking again on every
/// change to the page; rejects with the page's text after `ms`.
const WAIT_FOR: &str = "const waitFor = (test, ms) => new Promise((resolve, reject) => {
    const now = test();
    if (now) return resolve(now);
    const observer = new MutationObserver(() => {
        const found = test();
        if (found) { observer.disconnect(); clearTimeout(timer); resolve(found); }
    });
    const timer = setTimeout(() => {
        observer.disconnect();
        reject(new Error('nothing wanted showed in ' + ms + ' ms: '
            + document.body.innerText.slice(0, 600)));
    }, ms);
    observer.observe(document,
        { subtree: true, childList: true, characterData: true, attributes: true });
});";
