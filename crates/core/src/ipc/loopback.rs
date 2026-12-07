//! The line between the windows and the daemon on Windows: TCP on the loopback address, its
//! port and a token in a folder of the user's alone. Each side proves it knows the token before
//! a frame goes either way: the daemon first, so a program that took the port of a daemon gone
//! learns nothing from the window.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::token::hmac_sha256;
use super::{Deframer, Error, PROTOCOL, Token, frame};

const FOLDER: &str = "edualc";
/// Where the daemon listens, and its token: `<port> <token>`.
const ADDRESS: &str = "edualcd.address";
const LOCK: &str = "edualcd.lock";

/// The bytes of a window's challenge, and of the daemon's answer to it.
const CHALLENGE_BYTES: usize = 32;
/// The bytes of the token, written as hex.
const TOKEN_BYTES: usize = 32;
/// How long a peer has to prove itself, on either side.
const HANDSHAKE: Duration = Duration::from_secs(2);
/// How long the window waits for a connection to be taken. Windows takes about 2 s to refuse
/// one to a port nobody listens on any more (a daemon gone, its address left), where a daemon
/// that runs takes it at once, even before it accepts it.
const CONNECT: Duration = Duration::from_millis(500);
/// Separates the daemon's proof from any other HMAC under the token.
const DAEMON_PROOF_DOMAIN: &[u8] = b"edualc.loopback.daemon.v1\0";

/// The private folder: `%LOCALAPPDATA%\edualc\protocol-<PROTOCOL>`, which Windows closes to
/// other users as it does all of `%LOCALAPPDATA%`.
#[derive(Debug)]
pub struct Folder {
    path: PathBuf,
}

impl Folder {
    /// Opens the folder, made if it isn't there. Each protocol has a folder of its own, so a
    /// daemon of an earlier build runs on beside this build's until its sessions end.
    pub fn open() -> Result<Self, Error> {
        let local = dirs::data_local_dir().ok_or(Error::NoRuntimeDir)?;
        let path = local.join(FOLDER).join(format!("protocol-{PROTOCOL}"));
        std::fs::create_dir_all(&path).map_err(|source| Error::Open {
            path: path.clone(),
            source,
        })?;
        Ok(Self { path })
    }

    /// Opens the daemon's log anew.
    pub fn log_file(&self) -> Result<std::fs::File, Error> {
        let path = self.path.join("edualcd.log");
        std::fs::File::create(&path).map_err(|source| Error::Open { path, source })
    }

    /// Reads where the daemon listens and its token, as [`Listener::bind`] wrote them.
    fn address(&self) -> Result<(SocketAddr, Token), Error> {
        let path = self.path.join(ADDRESS);
        let text = std::fs::read_to_string(&path).map_err(|source| Error::Open {
            path: path.clone(),
            source,
        })?;
        let unreadable = || Error::Open {
            path: path.clone(),
            source: std::io::Error::from(std::io::ErrorKind::InvalidData),
        };
        let (port, token) = text.trim_end().split_once(' ').ok_or_else(unreadable)?;
        let port = port.parse::<u16>().map_err(|_not_a_port| unreadable())?;
        Ok((
            SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            Token::new(token.to_owned()),
        ))
    }
}

/// The daemon's end: the lock it holds, the socket it listens on, and the token windows show.
#[derive(Debug)]
pub struct Listener {
    socket: std::net::TcpListener,
    token: Token,
    /// Held as long as the daemon runs; Windows lets go of it when the process ends.
    lock: std::fs::File,
}

/// The socket the daemon takes windows from, with the token they must show.
#[derive(Debug)]
pub struct Listening {
    socket: tokio::net::TcpListener,
    token: Token,
}

impl Listener {
    /// Makes this process the daemon; `None` if another one is.
    pub fn bind(folder: &Folder) -> Result<Option<Self>, Error> {
        let lock_path = folder.path.join(LOCK);
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|source| Error::Open {
                path: lock_path.clone(),
                source,
            })?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
            Err(std::fs::TryLockError::Error(source)) => {
                return Err(Error::Open {
                    path: lock_path,
                    source,
                });
            }
        }
        let socket =
            std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(Error::Socket)?;
        let port = socket.local_addr().map_err(Error::Socket)?.port();
        let token = new_token()?;
        // Holding the lock: whatever address is there is a dead daemon's.
        let address = folder.path.join(ADDRESS);
        crate::replace::replace(
            &address,
            format!("{port} {}\n", token.as_str()).as_bytes(),
            0o600,
        )
        .map_err(|source| Error::Open {
            path: address,
            source,
        })?;
        Ok(Some(Self {
            socket,
            token,
            lock,
        }))
    }

    /// Returns the socket for tokio, and the lock to hold as long as it is listened on.
    pub fn into_tokio(self) -> Result<(Listening, std::fs::File), Error> {
        self.socket.set_nonblocking(true).map_err(Error::Io)?;
        let socket = tokio::net::TcpListener::from_std(self.socket).map_err(Error::Io)?;
        Ok((
            Listening {
                socket,
                token: self.token,
            },
            self.lock,
        ))
    }
}

/// Makes a token of [`TOKEN_BYTES`] random bytes, as hex.
fn new_token() -> Result<Token, Error> {
    let mut bytes = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut bytes).map_err(|error| Error::Io(std::io::Error::other(error)))?;
    Ok(Token::new(
        bytes.iter().map(|byte| format!("{byte:02x}")).collect(),
    ))
}

/// Returns the daemon's proof that it knows `token`, for the window's `challenge`.
fn daemon_proof(token: &Token, challenge: &[u8]) -> [u8; CHALLENGE_BYTES] {
    let message = [DAEMON_PROOF_DOMAIN, challenge].concat();
    hmac_sha256(token.as_str().as_bytes(), &message)
}

/// The window's end of a connection, which sends and blocks to take whole messages.
#[derive(Debug)]
pub struct Channel {
    stream: TcpStream,
}

impl Channel {
    /// Connects to the daemon, if one is listening, and has each prove it knows the token.
    pub fn connect(folder: &Folder) -> Result<Self, Error> {
        let (address, token) = folder.address()?;
        let mut stream = TcpStream::connect_timeout(&address, CONNECT).map_err(Error::Socket)?;
        stream.set_nodelay(true).map_err(Error::Io)?;
        stream
            .set_read_timeout(Some(HANDSHAKE))
            .map_err(Error::Io)?;
        let mut challenge = [0u8; CHALLENGE_BYTES];
        getrandom::fill(&mut challenge).map_err(|error| Error::Io(std::io::Error::other(error)))?;
        stream.write_all(&challenge).map_err(closed_or)?;
        let mut proof = [0u8; CHALLENGE_BYTES];
        stream.read_exact(&mut proof).map_err(closed_or)?;
        let expected = daemon_proof(&token, &challenge);
        if !bool::from(subtle::ConstantTimeEq::ct_eq(&proof[..], &expected[..])) {
            return Err(Error::Stranger);
        }
        stream
            .write_all(token.as_str().as_bytes())
            .map_err(closed_or)?;
        stream.set_read_timeout(None).map_err(Error::Io)?;
        Ok(Self { stream })
    }

    /// Returns a second end of the same connection, so that one thread sends while another
    /// takes.
    pub fn try_clone(&self) -> Result<Self, Error> {
        Ok(Self {
            stream: self.stream.try_clone().map_err(Error::Io)?,
        })
    }

    pub fn send(&mut self, message: &impl Serialize) -> Result<(), Error> {
        let frame = frame(message)?;
        self.stream.write_all(&frame).map_err(closed_or)
    }

    /// Closes the connection both ways, for every end of it.
    ///
    /// # Errors
    ///
    /// Fails as the socket does, as where the daemon hung up already.
    pub fn hang_up(&self) -> Result<(), Error> {
        self.stream
            .shutdown(std::net::Shutdown::Both)
            .map_err(Error::Io)
    }

    /// Waits for the next message.
    pub fn recv<T: DeserializeOwned>(&mut self, deframer: &mut Deframer<T>) -> Result<T, Error> {
        let mut bytes = [0u8; READ];
        loop {
            if let Some(message) = deframer.take() {
                return Ok(message);
            }
            let read = self.stream.read(&mut bytes).map_err(closed_or)?;
            deframer.push(bytes.get(..read).ok_or(Error::Closed)?)?;
        }
    }
}

/// A connection's end in the daemon, waited on with tokio.
#[derive(Debug)]
pub struct AsyncChannel {
    stream: tokio::net::TcpStream,
}

/// The halves of a connection in the daemon: one reads requests, another writes answers.
pub type Reading = tokio::net::tcp::OwnedReadHalf;
pub type Writing = tokio::net::tcp::OwnedWriteHalf;

impl AsyncChannel {
    /// Accepts the next peer of `listening` and checks that it knows the token, within
    /// [`HANDSHAKE`].
    pub async fn accept(listening: &Listening) -> Result<Self, Error> {
        let (mut stream, _) = listening.socket.accept().await.map_err(Error::Io)?;
        stream.set_nodelay(true).map_err(Error::Io)?;
        let handshake = async {
            let mut challenge = [0u8; CHALLENGE_BYTES];
            stream.read_exact(&mut challenge).await.map_err(closed_or)?;
            let proof = daemon_proof(&listening.token, &challenge);
            stream.write_all(&proof).await.map_err(closed_or)?;
            let mut shown = vec![0u8; listening.token.as_str().len()];
            stream.read_exact(&mut shown).await.map_err(closed_or)?;
            let shown = Token::new(String::from_utf8(shown).map_err(|_not_text| Error::Stranger)?);
            if listening.token.admits(&shown) {
                Ok(())
            } else {
                Err(Error::Stranger)
            }
        };
        tokio::time::timeout(HANDSHAKE, handshake)
            .await
            .map_err(|_late| Error::Stranger)??;
        Ok(Self { stream })
    }

    pub fn split(self) -> (Reading, Writing) {
        self.stream.into_split()
    }
}

pub async fn send(writing: &mut Writing, message: &impl Serialize) -> Result<(), Error> {
    let frame = frame(message)?;
    writing.write_all(&frame).await.map_err(closed_or)
}

pub async fn recv<T: DeserializeOwned>(
    reading: &mut Reading,
    deframer: &mut Deframer<T>,
) -> Result<T, Error> {
    let mut bytes = [0u8; READ];
    loop {
        if let Some(message) = deframer.take() {
            return Ok(message);
        }
        let read = reading.read(&mut bytes).await.map_err(closed_or)?;
        deframer.push(bytes.get(..read).ok_or(Error::Closed)?)?;
    }
}

/// What is read from a connection at once.
const READ: usize = 16 * 1024;

fn closed_or(error: std::io::Error) -> Error {
    let hung_up = matches!(
        error.kind(),
        std::io::ErrorKind::UnexpectedEof
            | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
    );
    if hung_up {
        Error::Closed
    } else {
        Error::Io(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A private folder of the test's own, standing in for `%LOCALAPPDATA%\edualc`.
    fn scratch(name: &str) -> Folder {
        let path = std::env::temp_dir().join(format!("edualc-ipc-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).expect("a scratch folder");
        Folder { path }
    }

    #[test]
    fn one_daemon_binds_and_a_second_stands_back() {
        let folder = scratch("lock");
        let first = Listener::bind(&folder)
            .expect("binds")
            .expect("is the daemon");
        assert!(
            Listener::bind(&folder).expect("asks").is_none(),
            "the lock is held"
        );
        drop(first);
        assert!(
            Listener::bind(&folder).expect("asks").is_some(),
            "the lock is let go of with the daemon"
        );
        std::fs::remove_dir_all(&folder.path).expect("the scratch folder goes");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn whole_messages_go_through_once_both_know_the_token() {
        let folder = scratch("talk");
        let (listening, _lock) = Listener::bind(&folder)
            .expect("binds")
            .expect("is the daemon")
            .into_tokio()
            .expect("for tokio");
        let connecting = std::thread::spawn({
            let folder = Folder {
                path: folder.path.clone(),
            };
            move || Channel::connect(&folder)
        });
        let (mut reading, _writing) = AsyncChannel::accept(&listening)
            .await
            .expect("a peer of ours")
            .split();
        let mut client = connecting
            .join()
            .expect("the thread ran")
            .expect("connects");
        client.send(&("hello", 1u32)).expect("sent");
        let mut deframer = Deframer::default();
        let got: (String, u32) = recv(&mut reading, &mut deframer).await.expect("taken");
        assert_eq!(got, ("hello".to_owned(), 1));
        drop(client);
        assert!(matches!(
            recv::<String>(&mut reading, &mut Deframer::default()).await,
            Err(Error::Closed)
        ));
        std::fs::remove_dir_all(&folder.path).expect("the scratch folder goes");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_peer_without_the_token_is_refused_both_ways() {
        let folder = scratch("stranger");
        let (listening, _lock) = Listener::bind(&folder)
            .expect("binds")
            .expect("is the daemon")
            .into_tokio()
            .expect("for tokio");
        let (address, _token) = folder.address().expect("an address");
        // A window that knows the port but not the token.
        let stranger = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(address).expect("connects");
            stream
                .write_all(&[7u8; CHALLENGE_BYTES])
                .expect("challenged");
            let mut proof = [0u8; CHALLENGE_BYTES];
            stream.read_exact(&mut proof).expect("answered");
            stream
                .write_all(&[b'0'; 2 * TOKEN_BYTES])
                .expect("a wrong token");
        });
        assert!(matches!(
            AsyncChannel::accept(&listening).await,
            Err(Error::Stranger)
        ));
        stranger.join().expect("the thread ran");
        // A daemon that took the port but doesn't know the token: the window sends it nothing.
        let impostor = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("binds");
        let port = impostor.local_addr().expect("an address").port();
        std::fs::write(
            folder.path.join(ADDRESS),
            format!("{port} {}\n", "1".repeat(2 * TOKEN_BYTES)),
        )
        .expect("an address");
        let answering = std::thread::spawn(move || {
            let (mut stream, _) = impostor.accept().expect("a window");
            let mut challenge = [0u8; CHALLENGE_BYTES];
            stream.read_exact(&mut challenge).expect("challenged");
            stream
                .write_all(&[0u8; CHALLENGE_BYTES])
                .expect("a wrong proof");
            let mut rest = Vec::new();
            stream.read_to_end(&mut rest).expect("read to its end");
            rest
        });
        assert!(matches!(Channel::connect(&folder), Err(Error::Stranger)));
        assert_eq!(
            answering.join().expect("the thread ran"),
            Vec::<u8>::new(),
            "no token reached the impostor"
        );
        std::fs::remove_dir_all(&folder.path).expect("the scratch folder goes");
    }
}
