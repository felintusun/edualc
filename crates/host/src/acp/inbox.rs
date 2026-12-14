//! An ACP session's inbox, made as a Claude Code session's (2.1.322; on Windows 2.1.329), so
//! other sessions message it as they message each other: a Unix socket, or on Windows a named
//! pipe.

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use sha2::Digest as _;
use subtle::ConstantTimeEq as _;
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, BufReader};
#[cfg(unix)]
use tokio::net::UnixListener;
#[cfg(windows)]
use tokio::net::windows::named_pipe::NamedPipeServer;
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
/// Random bytes in a Windows inbox's name, as Claude Code 2.1.329 names its own:
/// `\\.\pipe\LOCAL\cc-msg-<32 hex>`.
#[cfg(windows)]
const PIPE_NAME_BYTES: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[cfg(unix)]
    #[error("no runtime folder (XDG_RUNTIME_DIR) for the inbox")]
    NoRuntime,
    #[cfg(unix)]
    #[error("couldn't make the inbox: {0}")]
    Socket(#[source] std::io::Error),
    #[cfg(windows)]
    #[error("couldn't make the inbox: {0}")]
    Pipe(#[source] crate::ipc::Error),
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
    listener: Listener,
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

/// The files that make the inbox known: removed as it closes. A Unix socket is a file too; a
/// named pipe goes with its last handle.
#[derive(Debug)]
struct Published {
    socket: PathBuf,
    record: PathBuf,
    key: PathBuf,
}

impl Drop for Published {
    fn drop(&mut self) {
        for path in [&self.record, &self.key] {
            crate::files::remove(path);
        }
        #[cfg(unix)]
        crate::files::remove(&self.socket);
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
        let (socket, listener) = Listener::open(pid)?;
        let mut random = [0u8; TOKEN_BYTES];
        getrandom::fill(&mut random).map_err(Error::Random)?;
        let token = Token(Zeroizing::new(hex(&random)));
        random.fill(0);

        let sessions = claude.records();
        private_folder(&sessions).map_err(Error::Publish)?;
        let domain = process::pid_domain();
        let key_name = format!("{pid}.{}.key", hex(&sha2::Sha256::digest(key_of(&socket))));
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

    /// Takes the next peer's connection, if it is a process of yours, and reads what it posts,
    /// in a task of its own: each message, once the peer authenticated, goes to `posted`.
    /// Cancelled while it waits, it loses no peer.
    pub async fn take(&self, posted: &mpsc::Sender<IncomingPost>) {
        let (stream, pid) = match self.listener.accept().await {
            Ok(taken) => taken,
            Err(error) => {
                tracing::warn!(%error, "a peer's connection was dropped");
                return;
            }
        };
        let verified_sender =
            pid.and_then(|pid| super::outbox::verified_sender(&self.sessions, pid));
        let token = Token(self.token.0.clone());
        tokio::spawn(read_posted(stream, token, verified_sender, posted.clone()));
    }

    pub fn socket(&self) -> &Path {
        &self.published.socket
    }
}

/// Makes `folder`, and its parents, for this user alone where the system says so.
fn private_folder(folder: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    // On Windows the folder is in your profile, or where `CLAUDE_CONFIG_DIR` puts it, and
    // takes its rights from there.
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(folder)
}

/// Returns what the key file's name hashes: the socket's path, as Claude Code 2.1.322 hashes
/// it; on Windows in lower case, as 2.1.329 hashes a pipe's.
fn key_of(socket: &Path) -> Vec<u8> {
    let path = socket.to_string_lossy();
    #[cfg(windows)]
    let path = path.to_lowercase();
    path.as_bytes().to_vec()
}

/// The inbox's socket, listening.
#[cfg(unix)]
#[derive(Debug)]
struct Listener(UnixListener);

#[cfg(unix)]
impl Listener {
    /// Opens the inbox of process `pid` where Claude Code opens one, and returns where it is.
    fn open(pid: u32) -> Result<(PathBuf, Self), Error> {
        let folder = open_private_inbox_folder()?;
        let socket = folder.join(format!("{pid}.sock"));
        // A socket left by an earlier process with this pid.
        crate::files::remove(&socket);
        let listener = UnixListener::bind(&socket).map_err(Error::Socket)?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
            .map_err(Error::Socket)?;
        Ok((socket, Self(listener)))
    }

    /// Takes the next peer, if it runs as this user, with its pid where the system tells it.
    async fn accept(&self) -> std::io::Result<(tokio::net::UnixStream, Option<u32>)> {
        let (stream, _) = self.0.accept().await?;
        let cred = stream.peer_cred()?;
        if cred.uid() != rustix::process::geteuid().as_raw() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("a peer from user {} connected to the inbox", cred.uid()),
            ));
        }
        let pid = cred.pid().and_then(|pid| u32::try_from(pid).ok());
        Ok((stream, pid))
    }
}

/// Opens the inbox folder as one owned by this user and closed to others, refusing links.
/// On macOS, where `/tmp/cc-socks` is in shared `/tmp`, falls back to `/tmp/cc-socks-<uid>`
/// if another user already holds `/tmp/cc-socks`.
#[cfg(unix)]
fn open_private_inbox_folder() -> Result<PathBuf, Error> {
    let primary = super::outbox::inbox_folder().ok_or(Error::NoRuntime)?;
    match ensure_owned_folder(&primary) {
        Ok(()) => Ok(primary),
        Err(error) if cfg!(target_os = "macos") => {
            let uid = rustix::process::getuid().as_raw();
            let fallback = PathBuf::from(format!("/tmp/cc-socks-{uid}"));
            tracing::warn!(
                %error,
                primary = %primary.display(),
                fallback = %fallback.display(),
                "primary inbox folder isn't ours; falling back to per-user folder"
            );
            ensure_owned_folder(&fallback).map_err(Error::Socket)?;
            Ok(fallback)
        }
        Err(error) => Err(Error::Socket(error)),
    }
}

/// Ensures `folder` exists as a real directory (never a symlink) owned by this user with mode
/// `0o700`.
#[cfg(unix)]
fn ensure_owned_folder(folder: &Path) -> std::io::Result<()> {
    use rustix::fs::{Mode, OFlags};

    if let Some(parent) = folder.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match rustix::fs::mkdir(folder, Mode::RWXU) {
        Ok(()) | Err(rustix::io::Errno::EXIST) => {}
        Err(error) => return Err(std::io::Error::from(error)),
    }
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::RDONLY;
    let fd = rustix::fs::open(folder, flags, Mode::empty()).map_err(std::io::Error::from)?;
    let stat = rustix::fs::fstat(&fd).map_err(std::io::Error::from)?;
    if stat.st_uid != rustix::process::getuid().as_raw() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "{} is owned by uid {}, not this user",
                folder.display(),
                stat.st_uid
            ),
        ));
    }
    if Mode::from_raw_mode(stat.st_mode).intersects(Mode::RWXG | Mode::RWXO) {
        rustix::fs::fchmod(&fd, Mode::RWXU).map_err(std::io::Error::from)?;
    }
    Ok(())
}

/// The inbox's pipe.
#[cfg(windows)]
#[derive(Debug)]
struct Listener(super::local::PrivatePipe);

#[cfg(windows)]
impl Listener {
    /// Opens an inbox named as Claude Code 2.1.329 names its own, that only you may open, and
    /// returns where it is.
    fn open(_pid: u32) -> Result<(PathBuf, Self), Error> {
        let mut random = [0u8; PIPE_NAME_BYTES];
        getrandom::fill(&mut random).map_err(Error::Random)?;
        let pipe = format!(r"\\.\pipe\LOCAL\cc-msg-{}", hex(&random));
        let listener = super::local::PrivatePipe::open(pipe.clone()).map_err(Error::Pipe)?;
        Ok((PathBuf::from(pipe), Self(listener)))
    }

    /// Takes the next peer, if it runs as this user, with its pid.
    async fn accept(&self) -> std::io::Result<(NamedPipeServer, Option<u32>)> {
        let (connected, pid) = self.0.accept().await?;
        Ok((connected, Some(pid)))
    }
}

/// Reads what one peer posts: an `auth` line with the token, then messages.
async fn read_posted(
    stream: impl AsyncRead + Unpin,
    token: Token,
    verified_sender: Option<String>,
    posted: mpsc::Sender<IncomingPost>,
) {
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

    /// The names are Claude Code 2.1.329's on Windows, read off a running session of it: the
    /// inbox `\\.\pipe\LOCAL\cc-msg-<32 hex>`, the key `<pid>.<SHA-256 of the pipe's name in
    /// lower case>.key` with `procStartFt` the record's `procStart`.
    #[cfg(windows)]
    #[tokio::test(flavor = "current_thread")]
    async fn a_message_posted_by_name_reaches_the_inbox_from_a_verified_sender() {
        use super::super::outbox::{self, Job, Outcome, PermissionClass, Places, SendArguments};

        let scratch = std::env::temp_dir().join(format!("edualc-inbox-{}", std::process::id()));
        let claude = ClaudeHome::moved_to(scratch.clone());
        let session = |id: &str| SessionId::try_from(id.to_owned()).expect("an id");
        let cwd = Path::new(r"C:\work\project");
        let id = session("99999999-2222-4333-8444-555555555555");
        let name = MessagingName::of(&id, cwd);
        let inbox = Inbox::open(&claude, Agent::Opencode, &id, cwd, &name).expect("an inbox");

        let pipe = inbox.socket().to_string_lossy().into_owned();
        let hex = pipe
            .strip_prefix(r"\\.\pipe\LOCAL\cc-msg-")
            .expect("a pipe named as Claude Code names one");
        assert!(
            hex.len() == 32 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "{pipe}"
        );
        let pid = std::process::id();
        let digest = sha2::Sha256::digest(pipe.to_lowercase().as_bytes());
        let key = claude
            .records()
            .join(format!("{pid}.{}.key", hex_of(&digest)));
        let key: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&key).expect("the key")).expect("JSON");
        let record: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(claude.records().join(format!("{pid}.json")))
                .expect("the record"),
        )
        .expect("JSON");
        assert!(key.get("procStartFt").is_some());
        assert_eq!(key.get("procStartFt"), record.get("procStart"));
        assert_eq!(
            record.get("pidDomain").and_then(serde_json::Value::as_str),
            process::pid_domain().as_deref()
        );

        let sender = MessagingName::of(&session("11111111-2222-4333-8444-555555555555"), cwd);
        let places = Places::of_user(&claude);
        let job = Job::Send(SendArguments {
            to: name.to_string(),
            message: "hello".to_owned(),
            class: PermissionClass::Prompting,
        });
        let sending =
            tokio::task::spawn_blocking(move || outbox::carry_out(&places, &sender, &job));
        let (posted, mut posts) = mpsc::channel(1);
        inbox.take(&posted).await;
        let post = posts.recv().await.expect("a post");
        assert!(matches!(
            sending.await.expect("posted"),
            Outcome::Sent(to) if to == name.as_str()
        ));
        assert!(post.content.contains("\nhello\n"), "{}", post.content);
        // This process posted, and its record is the inbox's own.
        assert_eq!(post.verified_sender.as_deref(), Some(name.as_str()));

        drop(inbox);
        assert!(!claude.records().join(format!("{pid}.json")).exists());
        std::fs::remove_dir_all(&scratch).expect("the scratch folder goes");
    }

    #[cfg(windows)]
    fn hex_of(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[cfg(unix)]
    #[test]
    fn ensure_owned_folder_refuses_symlinks_and_tightens_permissions() {
        let dir = std::env::temp_dir().join(format!("edualc-inbox-priv-{}", std::process::id()));
        if dir.exists() {
            std::fs::remove_dir_all(&dir).expect("old scratch removed");
        }
        let real = dir.join("real");
        std::fs::create_dir_all(&real).expect("real dir");
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755))
            .expect("loose mode");
        ensure_owned_folder(&real).expect("owned dir tightened");
        let mode = std::fs::metadata(&real).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o700);

        let link = dir.join("link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        assert!(
            ensure_owned_folder(&link).is_err(),
            "symlink must be refused"
        );

        std::fs::remove_dir_all(&dir).expect("cleaned");
    }
}
