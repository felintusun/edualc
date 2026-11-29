//! An ACP session's inbox, made as a Claude Code session's (2.1.322), so other sessions message
//! it as they message each other.

use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};

use sha2::Digest as _;
use subtle::ConstantTimeEq as _;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;
use zeroize::Zeroizing;

use super::Agent;
use crate::external::claude_files::{InboxLine, SessionKey, SessionRecord};
use crate::ids::SessionId;
use crate::process;
use crate::sessions::{ClaudeHome, LiveStatus, MessagingName};

/// The most a peer may post on one connection.
const POSTED_BYTES: u64 = 1024 * 1024;
/// Random bytes in a token, as Claude Code makes them (hex-encoded, 32 characters).
const TOKEN_BYTES: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no runtime folder (XDG_RUNTIME_DIR) for the inbox")]
    NoRuntime,
    #[error("couldn't make the inbox: {0}")]
    Socket(#[source] std::io::Error),
    #[error("couldn't publish the session for others to message: {0}")]
    Publish(#[source] std::io::Error),
    #[error("couldn't make a token: {0}")]
    Random(#[source] getrandom::Error),
    #[error("this process has no start time to tell it by")]
    NoStart,
}

/// A message posted into the inbox, paired with the sender's name if the connecting process's
/// PID matches a running session record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingPost {
    pub content: String,
    pub verified_sender: Option<String>,
}

/// The inbox, open: its socket listens, and its record and key are published until it is
/// dropped.
#[derive(Debug)]
pub struct Inbox {
    listener: UnixListener,
    token: Token,
    published: Published,
    /// Where running sessions' records live, to verify a peer's PID against its record.
    sessions: PathBuf,
    /// What the record says, to say it again under another id.
    record: SessionRecord,
}

/// The token peers authenticate with. Not `Debug`.
struct Token(Zeroizing<String>);

impl std::fmt::Debug for Token {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Token(…)")
    }
}

/// The files that make the inbox known: removed as it closes.
#[derive(Debug)]
struct Published {
    socket: PathBuf,
    record: PathBuf,
    key: PathBuf,
}

impl Drop for Published {
    fn drop(&mut self) {
        for path in [&self.record, &self.key, &self.socket] {
            crate::files::remove(path);
        }
    }
}

impl Inbox {
    /// Opens the inbox of session `id` for `agent`, working in `cwd`, named `name` for others to
    /// message, and publishes its record in `claude`.
    pub fn open(
        claude: &ClaudeHome,
        agent: Agent,
        id: &SessionId,
        cwd: &Path,
        name: &MessagingName,
    ) -> Result<Self, Error> {
        let pid = std::process::id();
        let started = process::stat(pid).ok_or(Error::NoStart)?.started;
        let runtime = dirs::runtime_dir().ok_or(Error::NoRuntime)?;
        let folder = runtime.join("cc-socks");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&folder)
            .map_err(Error::Socket)?;
        let socket = folder.join(format!("{pid}.sock"));
        // A socket left by an earlier process with this pid.
        crate::files::remove(&socket);
        let listener = UnixListener::bind(&socket).map_err(Error::Socket)?;
        let mut random = [0u8; TOKEN_BYTES];
        getrandom::fill(&mut random).map_err(Error::Random)?;
        let token = Token(Zeroizing::new(hex(&random)));
        random.fill(0);

        let sessions = claude.records();
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&sessions)
            .map_err(Error::Publish)?;
        let domain = pid_domain();
        let key_name = format!(
            "{pid}.{}.key",
            hex(&sha2::Sha256::digest(socket.to_string_lossy().as_bytes()))
        );
        let key = SessionKey {
            peer_token: Zeroizing::new(token.0.to_string()),
            proc_start: started.clone(),
            pid_domain: domain.clone(),
        };
        let key_text = Zeroizing::new(
            serde_json::to_string(&key).map_err(|error| Error::Publish(error.into()))?,
        );
        drop(key);
        let now_ms = now_ms();
        let record = SessionRecord {
            pid,
            session_id: id.clone(),
            cwd: cwd.to_owned(),
            proc_start: started,
            messaging_socket_path: socket.clone(),
            started_at: Some(now_ms),
            version: Some(format!(
                "edualc-{} {}",
                agent.program(),
                env!("CARGO_PKG_VERSION")
            )),
            peer_protocol: Some(1),
            peer_features: Vec::new(),
            kind: Some("interactive".to_owned()),
            entrypoint: Some("sdk-cli".to_owned()),
            pid_domain: domain,
            name: Some(name.to_string()),
            name_source: Some("derived".to_owned()),
            name_since: Some(now_ms),
            status: Some("idle".to_owned()),
            updated_at: Some(now_ms),
            status_updated_at: Some(now_ms),
        };
        let published = Published {
            socket,
            record: sessions.join(format!("{pid}.json")),
            key: sessions.join(&key_name),
        };
        crate::files::write_atomically(&sessions, key_name.as_ref(), key_text.as_bytes())
            .map_err(Error::Publish)?;
        let inbox = Self {
            listener,
            token,
            published,
            sessions,
            record,
        };
        inbox.publish()?;
        Ok(inbox)
    }

    /// Renames the session to `id` and `name`, as the agent named its conversation, and writes
    /// its record again.
    pub fn rename(&mut self, id: &SessionId, name: &MessagingName) -> Result<(), Error> {
        let now_ms = now_ms();
        self.record.session_id = id.clone();
        self.record.name = Some(name.to_string());
        self.record.name_since = Some(now_ms);
        self.record.updated_at = Some(now_ms);
        self.publish()
    }

    /// Updates the session's live status in its published record when it changes.
    pub fn set_status(&mut self, status: LiveStatus) -> Result<(), Error> {
        let label = match status {
            LiveStatus::Waiting => "waiting",
            LiveStatus::Busy => "busy",
            LiveStatus::Idle | LiveStatus::Other => "idle",
        };
        if self.record.status.as_deref() == Some(label) {
            return Ok(());
        }
        let now_ms = now_ms();
        self.record.status = Some(label.to_owned());
        self.record.updated_at = Some(now_ms);
        self.record.status_updated_at = Some(now_ms);
        self.publish()
    }

    /// Writes the record where other sessions look for it.
    fn publish(&self) -> Result<(), Error> {
        let text =
            serde_json::to_vec(&self.record).map_err(|error| Error::Publish(error.into()))?;
        let path = &self.published.record;
        let (folder, file) = path
            .parent()
            .zip(path.file_name())
            .ok_or_else(|| Error::Publish(std::io::ErrorKind::InvalidInput.into()))?;
        crate::files::write_atomically(folder, file, &text).map_err(Error::Publish)
    }

    /// Takes the next peer's connection and reads what it posts, in a task of its own: each
    /// message, once the peer authenticated, goes to `posted`.
    pub async fn take(&self, posted: &mpsc::Sender<IncomingPost>) {
        let stream = match self.listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                tracing::warn!(%error, "a peer's connection failed");
                return;
            }
        };
        let token = Token(self.token.0.clone());
        let sessions = self.sessions.clone();
        tokio::spawn(read_posted(stream, token, sessions, posted.clone()));
    }

    pub fn socket(&self) -> &Path {
        &self.published.socket
    }
}

/// Reads what one peer posts: an `auth` line with the token, then messages.
async fn read_posted(
    stream: UnixStream,
    token: Token,
    sessions: PathBuf,
    posted: mpsc::Sender<IncomingPost>,
) {
    let Ok(cred) = stream.peer_cred() else {
        tracing::warn!("a peer connection without OS credentials: dropped");
        return;
    };
    if cred.uid() != rustix::process::geteuid().as_raw() {
        tracing::warn!(
            peer_uid = cred.uid(),
            "a peer from another user connected to the inbox: dropped"
        );
        return;
    }
    let verified_sender = cred
        .pid()
        .and_then(|pid| u32::try_from(pid).ok())
        .and_then(|pid| super::outbox::verified_sender(&sessions, pid));
    let mut lines = BufReader::new(stream.take(POSTED_BYTES)).lines();
    let authenticated = match lines.next_line().await {
        Ok(Some(line)) => match serde_json::from_str::<InboxLine>(&line) {
            Ok(InboxLine::Auth { token: given }) => {
                bool::from(given.as_bytes().ct_eq(token.0.as_bytes()))
            }
            Ok(InboxLine::User { .. } | InboxLine::Other) | Err(_) => false,
        },
        Ok(None) | Err(_) => false,
    };
    if !authenticated {
        tracing::warn!("a peer that didn't authenticate");
        return;
    }
    while let Ok(Some(line)) = lines.next_line().await {
        let message = match serde_json::from_str::<InboxLine>(&line) {
            Ok(InboxLine::User { message }) => message,
            Ok(InboxLine::Auth { .. } | InboxLine::Other) => continue,
            Err(error) => {
                tracing::warn!(%error, "a posted line edualc can't read: dropped");
                continue;
            }
        };
        let Some(text) = message.into_text() else {
            continue;
        };
        if posted
            .send(IncomingPost {
                content: text,
                verified_sender: verified_sender.clone(),
            })
            .await
            .is_err()
        {
            return;
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 0x0f])
        .filter_map(|nibble| char::from_digit(u32::from(nibble), 16))
        .collect()
}

fn now_ms() -> u64 {
    u64::try_from(jiff::Timestamp::now().as_millisecond()).unwrap_or_default()
}

/// Returns which machine and pid namespace the pid is in, as Claude Code writes it:
/// `linux:<boot id>:pid:[<namespace>]`.
fn pid_domain() -> Option<String> {
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let namespace = std::fs::read_link("/proc/self/ns/pid").ok()?;
    Some(format!(
        "linux:{}:{}",
        boot.trim().replace('-', ""),
        namespace.to_string_lossy()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_and_names() {
        assert_eq!(hex(&[0, 15, 255]), "000fff");
        let text = |line: &str| match serde_json::from_str::<InboxLine>(line) {
            Ok(InboxLine::User { message }) => message.into_text(),
            Ok(InboxLine::Auth { .. } | InboxLine::Other) | Err(_) => None,
        };
        assert_eq!(
            text(
                r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]}}"#
            ),
            Some("a\nb".to_owned())
        );
        assert_eq!(
            text(r#"{"type":"user","message":{"role":"user","content":"hi"}}"#),
            Some("hi".to_owned())
        );
    }
}
