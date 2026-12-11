//! A line's messages as postcard's COBS frames, and the errors a line has.

use std::collections::VecDeque;

use serde::{Serialize, de::DeserializeOwned};

use super::MAX_MESSAGE;

/// What the system says went wrong with the daemon's folder and socket.
#[cfg(unix)]
type SystemError = rustix::io::Errno;
#[cfg(windows)]
type SystemError = std::io::Error;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(
        unix,
        error("XDG_RUNTIME_DIR isn't set: there is no private place for the daemon's socket")
    )]
    #[cfg_attr(
        windows,
        error("LOCALAPPDATA isn't set: there is no private place for the daemon's lock and log")
    )]
    NoRuntimeDir,
    #[cfg(windows)]
    #[error("Windows doesn't say which user this process runs as")]
    NoUser,
    #[cfg(windows)]
    #[error("another program holds the daemon's pipe: {0}")]
    PipeTaken(#[source] std::io::Error),
    #[cfg(unix)]
    #[error("{0} isn't the user's alone (it must be a folder they own, closed to others)")]
    NotPrivate(std::path::PathBuf),
    #[cfg(not(target_arch = "wasm32"))]
    #[error("couldn't open {path}: {source}")]
    Open {
        path: std::path::PathBuf,
        #[source]
        source: SystemError,
    },
    #[cfg(not(target_arch = "wasm32"))]
    #[error("the daemon's socket: {0}")]
    Socket(#[source] SystemError),
    #[cfg(not(target_arch = "wasm32"))]
    #[error("the daemon's socket: {0}")]
    Io(#[source] std::io::Error),
    #[error("a message bigger than {MAX_MESSAGE} bytes")]
    Oversized,
    #[error("a message that doesn't parse: {0}")]
    Unreadable(#[source] postcard::Error),
    #[error("couldn't encode a message: {0}")]
    Encode(#[source] postcard::Error),
    #[error("the other side hung up")]
    Closed,
    #[cfg(unix)]
    #[error("a peer that isn't this user's edualc (uid {uid}, pid {pid})")]
    Stranger { uid: u32, pid: i32 },
    #[cfg(windows)]
    #[error("a peer that isn't this user's edualc (pid {pid})")]
    Stranger { pid: u32 },
}

/// The largest frame: a message COBS-encoded, at most one byte more per 254, and its `0`.
pub const MAX_FRAME: usize = MAX_MESSAGE + MAX_MESSAGE / 254 + 2;

/// A connection's bytes, as they come, made into messages (sans-io: the window's blocking reads
/// and the daemon's tokio reads feed the same one). Frames are postcard's COBS, each ended by a
/// `0`. The frame being read is kept on the heap, and never grows past [`MAX_FRAME`]: a longer
/// frame, or one that doesn't parse, ends the connection (a peer here sending one is broken or
/// hostile; the next frame isn't gone on to, as a lossy serial line would).
pub struct Deframer<Message> {
    /// The bytes of the frame so far, up to its `0`.
    frame: Vec<u8>,
    /// Whole messages a read brought, not yet taken.
    ready: VecDeque<Message>,
}

impl<Message> Default for Deframer<Message> {
    fn default() -> Self {
        Self {
            frame: Vec::new(),
            ready: VecDeque::new(),
        }
    }
}

impl<Message> std::fmt::Debug for Deframer<Message> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Deframer")
            .field("ready", &self.ready.len())
            .finish_non_exhaustive()
    }
}

/// A single zero byte sent between COBS frames as a keepalive on raw byte streams.
pub const HEARTBEAT: &[u8] = &[0];

impl<Message: DeserializeOwned> Deframer<Message> {
    /// Bytes read; an empty read is the other side hanging up.
    pub fn push(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.push_inner(bytes, false)
    }

    /// Like [`Self::push`], ignoring lone `0` keepalive bytes between frames.
    pub fn push_with_heartbeats(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.push_inner(bytes, true)
    }

    fn push_inner(&mut self, bytes: &[u8], ignore_heartbeats: bool) -> Result<(), Error> {
        if bytes.is_empty() {
            return Err(Error::Closed);
        }
        let mut rest = bytes;
        while let Some(end) = rest.iter().position(|&byte| byte == 0) {
            let (last, after) = rest.split_at(end);
            self.add(last)?;
            if !(ignore_heartbeats && self.frame.is_empty()) {
                let message = postcard::from_bytes_cobs::<Message>(&mut self.frame)
                    .map_err(Error::Unreadable)?;
                self.frame.clear();
                self.ready.push_back(message);
            }
            rest = after.get(1..).unwrap_or_default();
        }
        self.add(rest)
    }

    /// Adds to the frame being read, which may not outgrow [`MAX_FRAME`].
    fn add(&mut self, bytes: &[u8]) -> Result<(), Error> {
        if self.frame.len() + bytes.len() > MAX_FRAME {
            return Err(Error::Oversized);
        }
        self.frame.extend_from_slice(bytes);
        Ok(())
    }

    /// Takes the next whole message, if one came.
    pub fn take(&mut self) -> Option<Message> {
        self.ready.pop_front()
    }
}

/// Reads the message in one frame as [`frame`] makes it, with or without its `0`, for a frame
/// that came whole, such as the first of a line.
pub fn deframe<T: DeserializeOwned>(frame: &[u8]) -> Result<T, Error> {
    let mut bytes = frame.strip_suffix(&[0]).unwrap_or(frame).to_vec();
    postcard::from_bytes_cobs::<T>(&mut bytes).map_err(Error::Unreadable)
}

/// Writes a message as a frame: postcard's COBS, ended by a `0`.
pub fn frame(message: &impl Serialize) -> Result<Vec<u8>, Error> {
    let frame = postcard::to_stdvec_cobs(message).map_err(Error::Encode)?;
    if frame.len() > MAX_FRAME {
        return Err(Error::Oversized);
    }
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use bolero::generator::produce;

    use super::*;
    use crate::ipc::{FromDaemon, ToDaemon};

    /// The messages in `bytes` fed in pieces cut at `cuts`, in the order taken.
    fn take_all<Message: DeserializeOwned>(bytes: &[u8], cuts: &[usize]) -> Vec<Message> {
        let mut offsets: Vec<usize> = cuts.iter().map(|cut| cut % (bytes.len() + 1)).collect();
        offsets.sort_unstable();
        offsets.dedup();
        let mut deframer = Deframer::default();
        let mut taken = Vec::new();
        let mut start = 0;
        for end in offsets.into_iter().chain([bytes.len()]) {
            if let Some(piece) = bytes.get(start..end).filter(|piece| !piece.is_empty()) {
                deframer.push(piece).expect("fed");
                taken.extend(std::iter::from_fn(|| deframer.take()));
            }
            start = end;
        }
        taken
    }

    /// Writes `messages` one after another, as a line does.
    fn framed<Message: Serialize>(messages: &[Message]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for message in messages {
            bytes.extend(frame(message).expect("framed"));
        }
        bytes
    }

    #[test]
    fn messages_to_the_daemon_survive_any_split() {
        bolero::check!()
            .with_generator((produce::<Vec<ToDaemon>>(), produce::<Vec<usize>>()))
            .for_each(|(messages, cuts)| {
                let taken = take_all::<ToDaemon>(&framed(messages), cuts);
                assert_eq!(taken.as_slice(), messages.as_slice());
            });
    }

    #[test]
    fn messages_from_the_daemon_survive_any_split() {
        bolero::check!()
            .with_generator((produce::<Vec<FromDaemon>>(), produce::<Vec<usize>>()))
            .for_each(|(messages, cuts)| {
                let taken = take_all::<FromDaemon>(&framed(messages), cuts);
                assert_eq!(taken.as_slice(), messages.as_slice());
            });
    }
}
