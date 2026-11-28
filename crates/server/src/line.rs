//! The page's line to edualcd: a WebSocket at `/api/line`, its first frame the token.

#[cfg(feature = "web")]
pub use web::open;

#[cfg(feature = "web")]
mod web {
    use edualc_core::ipc::pairing::Fingerprint;
    use edualc_core::ipc::{self, Auth, Deframer, FromDaemon, ToDaemon, Token};
    use futures_util::stream::{SplitSink, SplitStream};
    use futures_util::{SinkExt, StreamExt};
    use gloo_net::websocket::Message;
    use gloo_net::websocket::futures::WebSocket;

    /// The page's end of the line, what it sends.
    pub struct Sender(SplitSink<WebSocket, Message>);

    /// The page's end of the line, what it hears.
    pub struct Receiver {
        stream: SplitStream<WebSocket>,
        deframer: Deframer<FromDaemon>,
    }

    /// Opens the line on the page's own server, and proves its token bound to protocol and
    /// certificate fingerprint.
    pub async fn open(
        token: &str,
        fingerprint: Option<Fingerprint>,
    ) -> Result<(Sender, Receiver), String> {
        let location = web_sys::window().ok_or("no window")?.location();
        let host = location
            .host()
            .map_err(|error| format!("no address: {error:?}"))?;
        let secure = location
            .protocol()
            .is_ok_and(|protocol| protocol == "https:");
        let scheme = if secure { "wss" } else { "ws" };
        let url = format!("{scheme}://{host}/api/line?protocol={}", ipc::PROTOCOL);
        let socket = WebSocket::open(&url).map_err(|error| error.to_string())?;
        let (sink, stream) = socket.split();
        let mut sender = Sender(sink);
        let auth = ipc::frame(&Auth::bind(
            &Token::new(token.to_owned()),
            ipc::PROTOCOL,
            fingerprint,
        ))
        .map_err(|error| error.to_string())?;
        sender
            .0
            .send(Message::Bytes(auth))
            .await
            .map_err(|error| error.to_string())?;
        Ok((
            sender,
            Receiver {
                stream,
                deframer: Deframer::default(),
            },
        ))
    }

    impl Sender {
        pub async fn send(&mut self, message: &ToDaemon) -> Result<(), String> {
            let frame = ipc::frame(message).map_err(|error| error.to_string())?;
            self.0
                .send(Message::Bytes(frame))
                .await
                .map_err(|error| error.to_string())
        }
    }

    impl Receiver {
        /// Waits for the next message, passing over text frames.
        pub async fn recv(&mut self) -> Result<FromDaemon, String> {
            loop {
                if let Some(message) = self.deframer.take() {
                    return Ok(message);
                }
                match self.stream.next().await {
                    Some(Ok(Message::Bytes(bytes))) => self
                        .deframer
                        .push(&bytes)
                        .map_err(|error| error.to_string())?,
                    Some(Ok(Message::Text(_))) => {}
                    Some(Err(error)) => return Err(error.to_string()),
                    None => return Err("the line closed".to_owned()),
                }
            }
        }
    }
}
