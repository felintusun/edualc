//! The page's line to edualcd: a WebSocket at `/api/line`, its first frame the page's opening
//! (its proof as a device, or a join code).

#[cfg(feature = "web")]
pub use web::{join, open};

#[cfg(feature = "web")]
mod web {
    use edualc_core::ipc::{self, Deframer, FromDaemon, Join, Joined, Opening, ToDaemon};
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

    /// Joins the page's own server as a new device with `join`, and returns its id and token.
    pub async fn join(join: Join) -> Result<Joined, String> {
        let (_sender, mut receiver) = open(&Opening::Join(join)).await?;
        match receiver.stream.next().await {
            Some(Ok(Message::Bytes(bytes))) => {
                ipc::deframe::<Joined>(&bytes).map_err(|error| error.to_string())
            }
            Some(Ok(Message::Text(_))) | Some(Err(_)) | None => {
                Err("edualcd refused the join code: it was used or it expired".to_owned())
            }
        }
    }

    /// Opens the line on the page's own server, and says `opening` first.
    pub async fn open(opening: &Opening) -> Result<(Sender, Receiver), String> {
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
        let opening = ipc::frame(opening).map_err(|error| error.to_string())?;
        sender
            .0
            .send(Message::Bytes(opening))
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
