//! The page's line to edualcd: a WebSocket at `/api/line`, its first frame the page's opening
//! (its proof as a device, or a join code).

#[cfg(feature = "web")]
pub use web::{Error, join, open};

#[cfg(feature = "web")]
mod web {
    use edualc_core::ipc::{self, Deframer, FromDaemon, Join, Joined, Opening, ToDaemon};
    use futures_util::stream::{SplitSink, SplitStream};
    use futures_util::{SinkExt, StreamExt};
    use gloo_net::websocket::futures::WebSocket;
    use gloo_net::websocket::{Message, WebSocketError};

    /// Why the page's line failed.
    #[derive(Debug, thiserror::Error)]
    pub enum Error {
        #[error("edualcd refused the join code: it was used or it expired")]
        Refused,
        #[error("the page has no window")]
        NoWindow,
        #[error("the page's address names no host")]
        NoHost,
        #[error("the line didn't open: {0}")]
        Unopened(#[source] gloo_net::Error),
        #[error("the line broke: {0}")]
        Broken(#[from] WebSocketError),
        #[error("the line closed")]
        Closed,
        #[error("edualcd answered in text")]
        Text,
        #[error(transparent)]
        Framed(#[from] ipc::Error),
    }

    /// The page's end of the line, what it sends.
    pub struct Sender(SplitSink<WebSocket, Message>);

    /// The page's end of the line, what it hears.
    pub struct Receiver {
        stream: SplitStream<WebSocket>,
        deframer: Deframer<FromDaemon>,
    }

    /// Joins the page's own server as a new device with `join`, and returns its id and token.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] if edualcd didn't take the code, and as the line fails otherwise.
    pub async fn join(join: Join) -> Result<Joined, Error> {
        let (_sender, mut receiver) = open(&Opening::Join(join)).await?;
        match receiver.stream.next().await {
            Some(Ok(Message::Bytes(bytes))) => Ok(ipc::deframe::<Joined>(&bytes)?),
            Some(Err(WebSocketError::ConnectionClose(close)))
                if close.code == ipc::OPENING_REFUSED =>
            {
                Err(Error::Refused)
            }
            Some(Ok(Message::Text(_))) => Err(Error::Text),
            Some(Err(error)) => Err(error.into()),
            None => Err(Error::Closed),
        }
    }

    /// Opens the line on the page's own server, and says `opening` first.
    ///
    /// # Errors
    ///
    /// Fails if the page has no address, or the line doesn't open or take the opening.
    pub async fn open(opening: &Opening) -> Result<(Sender, Receiver), Error> {
        let location = web_sys::window().ok_or(Error::NoWindow)?.location();
        let host = location.host().map_err(|_unreadable| Error::NoHost)?;
        let secure = location
            .protocol()
            .is_ok_and(|protocol| protocol == "https:");
        let scheme = if secure { "wss" } else { "ws" };
        let url = format!("{scheme}://{host}/api/line?protocol={}", ipc::PROTOCOL);
        let socket = WebSocket::open(&url)
            .map_err(|error| Error::Unopened(gloo_net::Error::JsError(error)))?;
        let (sink, stream) = socket.split();
        let mut sender = Sender(sink);
        sender.0.send(Message::Bytes(ipc::frame(opening)?)).await?;
        Ok((
            sender,
            Receiver {
                stream,
                deframer: Deframer::default(),
            },
        ))
    }

    impl Sender {
        pub async fn send(&mut self, message: &ToDaemon) -> Result<(), Error> {
            Ok(self.0.send(Message::Bytes(ipc::frame(message)?)).await?)
        }
    }

    impl Receiver {
        /// Waits for the next message, passing over text frames.
        pub async fn recv(&mut self) -> Result<FromDaemon, Error> {
            loop {
                if let Some(message) = self.deframer.take() {
                    return Ok(message);
                }
                match self.stream.next().await {
                    Some(Ok(Message::Bytes(bytes))) => self.deframer.push(&bytes)?,
                    Some(Ok(Message::Text(_))) => {}
                    Some(Err(error)) => return Err(error.into()),
                    None => return Err(Error::Closed),
                }
            }
        }
    }
}
