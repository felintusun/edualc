//! The adapter's ends on Unix: its tool's socket in a folder of its own, and the signals that
//! end it.

use std::os::unix::fs::DirBuilderExt as _;
use std::path::PathBuf;

use tokio::net::UnixListener;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::signal::unix::{Signal, SignalKind, signal};

use super::super::{Agent, Error};

/// Where the adapter reads one of the tool's calls, and answers it.
pub(in crate::acp) type ToolRead = OwnedReadHalf;
pub(in crate::acp) type ToolWrite = OwnedWriteHalf;

/// The session's folder in the runtime folder, for the messaging tool's socket, removed when
/// dropped.
#[derive(Debug)]
pub(in crate::acp) struct Own {
    folder: PathBuf,
}

impl Own {
    pub(in crate::acp) fn make(agent: Agent) -> Result<Self, Error> {
        let runtime = crate::ipc::runtime_dir().ok_or(Error::NoRuntime)?;
        let folder = runtime.join(format!("edualc-{agent}-{}", std::process::id()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&folder)
            .map_err(Error::Folder)?;
        Ok(Self { folder })
    }

    /// Returns where the tool reaches the adapter.
    pub(in crate::acp) fn tool(&self) -> PathBuf {
        self.folder.join("tool")
    }
}

impl Drop for Own {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.folder) {
            tracing::debug!(%error, "the session's folder stays");
        }
    }
}

/// Where the tool's calls come in.
#[derive(Debug)]
pub(in crate::acp) struct ToolListener(UnixListener);

impl ToolListener {
    pub(in crate::acp) fn bind(own: &Own) -> Result<Self, Error> {
        UnixListener::bind(own.tool())
            .map(Self)
            .map_err(Error::Folder)
    }

    /// Waits for the tool's next call.
    pub(in crate::acp) async fn accept(&self) -> std::io::Result<(ToolRead, ToolWrite)> {
        let (stream, _) = self.0.accept().await?;
        Ok(stream.into_split())
    }
}

/// The signals that end the adapter: the daemon's end, a terminal's.
#[derive(Debug)]
pub(in crate::acp) struct Ending {
    terminate: Signal,
    interrupt: Signal,
    hangup: Signal,
}

impl Ending {
    pub(in crate::acp) fn listen() -> std::io::Result<Self> {
        Ok(Self {
            terminate: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
            hangup: signal(SignalKind::hangup())?,
        })
    }

    pub(in crate::acp) async fn told(&mut self) {
        tokio::select! {
            _ = self.terminate.recv() => {}
            _ = self.interrupt.recv() => {}
            _ = self.hangup.recv() => {}
        }
    }
}

/// Nothing holds the agent's processes on Unix: the agent ends as its input closes, or is killed.
#[derive(Debug)]
pub(in crate::acp) struct Contained;

impl Contained {
    pub(in crate::acp) fn agents() -> std::io::Result<Self> {
        Ok(Self)
    }

    pub(in crate::acp) fn release(self) -> std::io::Result<()> {
        Ok(())
    }
}
