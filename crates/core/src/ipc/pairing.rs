//! What a window needs to reach an edualcd and know it: its address, its certificate's
//! fingerprint and its token, as `edualcd --pair` prints them.

use std::fmt;

use sha2::Digest;

use super::token::Token;

/// The Bluetooth RFCOMM Service Class UUID advertised by `edualcd --bluetooth` via SDP.
pub const RFCOMM_UUID: uuid::Uuid =
    uuid::Uuid::from_u128(0xe7a1_c000_4b2d_4f1a_9c8e_0e5d_1a1c_0001);

/// A 48-bit Bluetooth device address (`AA:BB:CC:DD:EE:FF`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BluetoothAddress([u8; 6]);

impl BluetoothAddress {
    /// Creates an address from its six bytes in display order (`AA:BB:CC:DD:EE:FF`).
    #[must_use]
    pub const fn new(bytes: [u8; 6]) -> Self {
        Self(bytes)
    }

    /// Returns the six address bytes in display order.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 6] {
        &self.0
    }

    /// Returns the 48-bit address packed into the low six bytes of a `u64` (big-endian), as
    /// Windows' `BluetoothDevice::FromBluetoothAddressAsync` takes it.
    #[must_use]
    pub const fn to_u64(self) -> u64 {
        let [a, b, c, d, e, f] = self.0;
        u64::from_be_bytes([0, 0, a, b, c, d, e, f])
    }
}

impl fmt::Display for BluetoothAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c, d, e, g] = self.0;
        write!(f, "{a:02X}:{b:02X}:{c:02X}:{d:02X}:{e:02X}:{g:02X}")
    }
}

impl fmt::Debug for BluetoothAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BluetoothAddress({self})")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} isn't a Bluetooth address (six hex byte pairs, as AA:BB:CC:DD:EE:FF)")]
pub struct NotABluetoothAddress(String);

impl std::str::FromStr for BluetoothAddress {
    type Err = NotABluetoothAddress;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let wrong = || NotABluetoothAddress(text.to_owned());
        let sep = if text.contains(':') {
            ':'
        } else if text.contains('-') {
            '-'
        } else {
            return Err(wrong());
        };
        let mut bytes = [0u8; 6];
        let mut parts = text.split(sep);
        for slot in &mut bytes {
            let part = parts.next().ok_or_else(wrong)?;
            if part.len() != 2 {
                return Err(wrong());
            }
            *slot = u8::from_str_radix(part, 16).map_err(|_not_hex| wrong())?;
        }
        if parts.next().is_some() {
            return Err(wrong());
        }
        Ok(Self(bytes))
    }
}

impl TryFrom<String> for BluetoothAddress {
    type Error = NotABluetoothAddress;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<BluetoothAddress> for String {
    fn from(address: BluetoothAddress) -> Self {
        address.to_string()
    }
}

/// The SHA-256 of a certificate (DER), as a browser shows it too.
#[derive(Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    pub fn of(certificate: &[u8]) -> Self {
        Self(sha2::Sha256::digest(certificate).into())
    }

    /// Returns the raw SHA-256 bytes of the certificate.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fingerprint({self})")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} isn't a certificate's SHA-256 (64 hex digits)")]
pub struct NotAFingerprint(String);

impl std::str::FromStr for Fingerprint {
    type Err = NotAFingerprint;

    /// Reads 64 hex digits in either case, with or without colons between the bytes as
    /// browsers show them.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let wrong = || NotAFingerprint(text.to_owned());
        let digits: Vec<u8> = text.bytes().filter(|&byte| byte != b':').collect();
        let mut bytes = [0u8; 32];
        if digits.len() != bytes.len() * 2 {
            return Err(wrong());
        }
        let (pairs, _none_left) = digits.as_chunks::<2>();
        for (byte, pair) in bytes.iter_mut().zip(pairs) {
            let pair = std::str::from_utf8(pair).map_err(|_not_text| wrong())?;
            *byte = u8::from_str_radix(pair, 16).map_err(|_not_hex| wrong())?;
        }
        Ok(Self(bytes))
    }
}

impl TryFrom<String> for Fingerprint {
    type Error = NotAFingerprint;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<Fingerprint> for String {
    fn from(fingerprint: Fingerprint) -> Self {
        fingerprint.to_string()
    }
}

/// An edualcd, as a window reaches it.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pairing {
    /// A name or an address, as the URL had it (an IPv6 address without its brackets).
    pub host: String,
    pub port: u16,
    pub fingerprint: Fingerprint,
    pub token: Token,
}

/// The token is left out: it lets whoever holds it run Claude Code as the user.
impl fmt::Debug for Pairing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pairing")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

/// Why an address doesn't pair.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PairingError {
    #[error(
        "an edualcd's address starts with https:// or bt:// (edualcd prints it as it starts), a \
         demo's with http://"
    )]
    NotHttps,
    #[error("a Bluetooth edualcd's address starts with bt://")]
    NotBluetooth,
    #[error("the address names no host and port")]
    NoAddress,
    #[error("{0:?} isn't a port")]
    NotAPort(String),
    #[error("the address has no token (#token=…)")]
    NoToken,
    #[error("the address has no fingerprint (…&fingerprint=…)")]
    NoFingerprint,
    #[error(transparent)]
    Fingerprint(#[from] NotAFingerprint),
    #[error(transparent)]
    BluetoothAddress(#[from] NotABluetoothAddress),
}

/// An edualcd reached over Bluetooth Classic RFCOMM.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BluetoothPairing {
    pub address: BluetoothAddress,
    pub fingerprint: Fingerprint,
    pub token: Token,
}

/// The token is left out: it lets whoever holds it run agents as the user.
impl fmt::Debug for BluetoothPairing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BluetoothPairing")
            .field("address", &self.address)
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

impl BluetoothPairing {
    /// Returns the address `edualcd --pair --bluetooth` prints.
    #[must_use]
    pub fn url(&self) -> String {
        format!(
            "bt://{}/#token={}&fingerprint={}",
            self.address,
            encoded(self.token.as_str()),
            self.fingerprint
        )
    }

    /// Reads a Bluetooth pairing address (`bt://AA:BB:CC:DD:EE:FF/#token=…&fingerprint=…`).
    ///
    /// # Errors
    ///
    /// Fails if the scheme isn't `bt://`, the Bluetooth address is malformed, or the token or
    /// certificate fingerprint is missing or invalid.
    pub fn parse(url: &str) -> Result<Self, PairingError> {
        let rest = url
            .trim()
            .strip_prefix("bt://")
            .ok_or(PairingError::NotBluetooth)?;
        let (before, fragment) = match rest.split_once('#') {
            Some((before, fragment)) => (before, fragment),
            None => (rest, ""),
        };
        let raw_address = before.split('/').next().unwrap_or_default();
        let address: BluetoothAddress = raw_address.parse()?;
        let (token, fingerprint) = parse_credentials(fragment)?;
        Ok(Self {
            address,
            token,
            fingerprint,
        })
    }
}

/// Reads `token` and `fingerprint` from a pairing URL's fragment.
fn parse_credentials(fragment: &str) -> Result<(Token, Fingerprint), PairingError> {
    let mut token = None;
    let mut fingerprint = None;
    for pair in fragment.split('&') {
        match pair.split_once('=') {
            Some(("token", value)) => token = Some(decoded(value)),
            Some(("fingerprint", value)) => fingerprint = Some(decoded(value).parse()?),
            Some(_) | None => {}
        }
    }
    Ok((
        token
            .filter(|token| !token.is_empty())
            .map(Token::new)
            .ok_or(PairingError::NoToken)?,
        fingerprint.ok_or(PairingError::NoFingerprint)?,
    ))
}

impl Pairing {
    /// Returns the address edualcd prints: the page's, which a window pairs with too.
    pub fn url(&self) -> String {
        format!(
            "https://{}/#token={}&fingerprint={}",
            self.authority(),
            encoded(self.token.as_str()),
            self.fingerprint
        )
    }

    /// Returns `host:port`, with an IPv6 address in brackets.
    pub fn authority(&self) -> String {
        authority(&self.host, self.port)
    }

    /// Returns the line's address: the WebSocket's, with the protocol in its query. The token
    /// isn't in it but in the line's first frame (`Auth`).
    pub fn line_url(&self) -> String {
        format!(
            "wss://{}/api/line?protocol={}",
            self.authority(),
            super::PROTOCOL
        )
    }

    /// Reads an address as edualcd prints it, passing over what else its fragment holds, such
    /// as `dir`.
    pub fn parse(url: &str) -> Result<Self, PairingError> {
        let rest = url
            .trim()
            .strip_prefix("https://")
            .ok_or(PairingError::NotHttps)?;
        let (host, port, fragment) = split_address(rest)?;
        let (token, fingerprint) = parse_credentials(fragment)?;
        Ok(Self {
            host,
            port,
            token,
            fingerprint,
        })
    }
}

/// Splits what follows an address's scheme (`host:port/…#…`) into host, port and fragment.
fn split_address(rest: &str) -> Result<(String, u16, &str), PairingError> {
    let (authority, fragment) = match rest.split_once('#') {
        Some((before, fragment)) => (before, fragment),
        None => (rest, ""),
    };
    let authority = authority.split('/').next().unwrap_or_default();
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let (host, after) = bracketed.split_once(']').ok_or(PairingError::NoAddress)?;
        (
            host,
            after.strip_prefix(':').ok_or(PairingError::NoAddress)?,
        )
    } else {
        authority.rsplit_once(':').ok_or(PairingError::NoAddress)?
    };
    if host.is_empty() {
        return Err(PairingError::NoAddress);
    }
    let port = port
        .parse()
        .map_err(|_not_a_number| PairingError::NotAPort(port.to_owned()))?;
    Ok((host.to_owned(), port, fragment))
}

fn authority(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// The demo (`edualcd --demo`), as a window reaches it: Claude Code played by a script, over
/// plain HTTP, which lets anyone in. It runs nothing and holds nothing, so neither end has
/// anything to keep secret; what is typed to it is the script's to read, and whoever stands
/// between's.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Demo {
    pub host: String,
    pub port: u16,
}

/// An edualcd a window reaches: one paired with over HTTPS or Bluetooth, or a demo.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum Server {
    Paired(Pairing),
    Bluetooth(BluetoothPairing),
    Demo(Demo),
}

impl Server {
    /// Reads an address as edualcd prints it: `https://…#token=…&fingerprint=…` or
    /// `bt://…#token=…&fingerprint=…` pairs, and the demo's `http://host:port/` reaches the demo.
    pub fn parse(url: &str) -> Result<Self, PairingError> {
        let trimmed = url.trim();
        if let Some(rest) = trimmed.strip_prefix("http://") {
            let (host, port, _fragment) = split_address(rest)?;
            Ok(Self::Demo(Demo { host, port }))
        } else if trimmed.starts_with("bt://") {
            BluetoothPairing::parse(trimmed).map(Self::Bluetooth)
        } else {
            Pairing::parse(trimmed).map(Self::Paired)
        }
    }

    /// Returns the host and port when reached over TCP/IP; `None` for Bluetooth.
    #[must_use]
    pub fn network(&self) -> Option<(&str, u16)> {
        match self {
            Self::Paired(Pairing { host, port, .. }) | Self::Demo(Demo { host, port }) => {
                Some((host, *port))
            }
            Self::Bluetooth(_) => None,
        }
    }

    /// Returns the default short label for this server: its host name for TCP/IP, or its
    /// Bluetooth address.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Paired(Pairing { host, .. }) | Self::Demo(Demo { host, .. }) => host.clone(),
            Self::Bluetooth(BluetoothPairing { address, .. }) => address.to_string(),
        }
    }

    /// Returns `host:port` (with an IPv6 address in brackets), or the Bluetooth address.
    #[must_use]
    pub fn authority(&self) -> String {
        match self {
            Self::Paired(Pairing { host, port, .. }) | Self::Demo(Demo { host, port }) => {
                authority(host, *port)
            }
            Self::Bluetooth(BluetoothPairing { address, .. }) => address.to_string(),
        }
    }

    /// Returns the window's WebSocket line URL for TCP/IP servers; `None` for Bluetooth.
    #[must_use]
    pub fn line_url(&self) -> Option<String> {
        match self {
            Self::Paired(pairing) => Some(pairing.line_url()),
            Self::Demo(Demo { host, port }) => Some(format!(
                "ws://{}/api/line?protocol={}",
                authority(host, *port),
                super::PROTOCOL
            )),
            Self::Bluetooth(_) => None,
        }
    }

    /// Returns the token the line shows: a paired edualcd's, or an empty one for the demo,
    /// which lets anyone in.
    #[must_use]
    pub fn token(&self) -> Token {
        match self {
            Self::Paired(pairing) => pairing.token.clone(),
            Self::Bluetooth(pairing) => pairing.token.clone(),
            Self::Demo(_) => Token::new(String::new()),
        }
    }

    #[must_use]
    pub fn is_demo(&self) -> bool {
        matches!(self, Self::Demo(_))
    }

    /// Returns whether `other` is reached the same way: at the same address, and with the same
    /// transport and security kind.
    #[must_use]
    pub fn same_place(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Paired(a), Self::Paired(b)) => a.authority() == b.authority(),
            (Self::Bluetooth(a), Self::Bluetooth(b)) => a.address == b.address,
            (Self::Demo(a), Self::Demo(b)) => {
                authority(&a.host, a.port) == authority(&b.host, b.port)
            }
            (Self::Paired(_) | Self::Bluetooth(_) | Self::Demo(_), _) => false,
        }
    }
}

/// Percent-encodes `text` for a URL's query or fragment: all but letters, digits and `-._~`.
pub fn encoded(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else if write!(out, "%{byte:02X}").is_err() {
            tracing::debug!("a String refused a write");
        }
    }
    out
}

/// Undoes the `%`-escapes in a value of a URL's fragment. A `+` stays one: in a fragment it is
/// no space (a folder may be named `c++`), and [`encoded`] escapes a `+` of its own.
pub fn decoded(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let escaped = (byte == b'%')
            .then(|| bytes.get(at + 1..at + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escaped {
            Some(decoded) => {
                out.push(decoded);
                at += 3;
            }
            None => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairing(host: &str) -> Pairing {
        Pairing {
            host: host.to_owned(),
            port: 7878,
            fingerprint: Fingerprint::of(b"a certificate"),
            token: Token::new("to ken/&".to_owned()),
        }
    }

    #[test]
    fn a_printed_address_pairs_back() {
        for host in ["box.local", "127.0.0.1", "::1"] {
            let pairing = pairing(host);
            let back = Pairing::parse(&pairing.url()).expect("the address pairs");
            assert_eq!(back.url(), pairing.url(), "{host}");
        }
        assert!(pairing("::1").url().starts_with("https://[::1]:7878/#"));
    }

    #[test]
    fn fingerprints_read_as_browsers_show_them() {
        let fingerprint = Fingerprint::of(b"a certificate");
        let shown = fingerprint
            .to_string()
            .to_uppercase()
            .as_bytes()
            .chunks(2)
            .map(|pair| String::from_utf8_lossy(pair).into_owned())
            .collect::<Vec<_>>()
            .join(":");
        assert_eq!(shown.parse(), Ok(fingerprint));
        let url = format!("https://h:1/#dir=%2Ftmp&token=t&fingerprint={shown}");
        assert_eq!(
            Pairing::parse(&url).map(|pairing| pairing.fingerprint),
            Ok(fingerprint)
        );
    }

    #[test]
    fn incomplete_addresses_are_refused() {
        let fingerprint = Fingerprint::of(b"x");
        let refused = |url: &str| Pairing::parse(url).map(|_| ());
        assert_eq!(refused("http://h:1/#token=t"), Err(PairingError::NotHttps));
        assert_eq!(
            refused(&format!("https://h/#token=t&fingerprint={fingerprint}")),
            Err(PairingError::NoAddress)
        );
        assert_eq!(
            refused(&format!("https://h:1/#fingerprint={fingerprint}")),
            Err(PairingError::NoToken)
        );
        assert_eq!(
            refused("https://h:1/#token=t"),
            Err(PairingError::NoFingerprint)
        );
        assert!(matches!(
            refused("https://h:1/#token=t&fingerprint=abc"),
            Err(PairingError::Fingerprint(_))
        ));
    }

    #[test]
    fn the_token_is_in_no_address_a_line_goes_to() {
        let pairing = pairing("box");
        assert!(pairing.url().contains("token="));
        assert!(!pairing.line_url().contains("token"));
        assert!(!pairing.line_url().contains("to%20ken"));
    }

    #[test]
    fn a_demo_is_reached_by_its_plain_address() {
        let demo = Server::parse("http://10.0.2.2:7878/").expect("the demo's address");
        assert_eq!(
            demo,
            Server::Demo(Demo {
                host: "10.0.2.2".to_owned(),
                port: 7878
            })
        );
        assert!(
            demo.line_url()
                .is_some_and(|url| url.starts_with("ws://10.0.2.2:7878/api/line?"))
        );
        assert_eq!(Server::parse(&url_of(&demo)), Ok(demo.clone()));
        let paired = Server::Paired(pairing("box"));
        assert_eq!(Server::parse(&url_of(&paired)), Ok(paired.clone()));
        assert!(
            paired
                .line_url()
                .is_some_and(|url| url.starts_with("wss://box:7878/"))
        );
        let bluetooth = Server::Bluetooth(BluetoothPairing {
            address: BluetoothAddress::new([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]),
            fingerprint: Fingerprint::of(b"bt cert"),
            token: Token::new("bt tok".to_owned()),
        });
        assert_eq!(Server::parse(&url_of(&bluetooth)), Ok(bluetooth.clone()));
        assert_eq!(bluetooth.line_url(), None);
        for server in [demo, paired, bluetooth] {
            let kept = serde_json::to_string(&server).expect("written");
            assert_eq!(serde_json::from_str::<Server>(&kept).ok(), Some(server));
        }
    }

    /// The address `server` pairs by, as edualcd prints it.
    fn url_of(server: &Server) -> String {
        match server {
            Server::Paired(pairing) => pairing.url(),
            Server::Bluetooth(pairing) => pairing.url(),
            Server::Demo(demo) => format!("http://{}/", authority(&demo.host, demo.port)),
        }
    }

    #[test]
    fn bluetooth_address_parses_and_packs() {
        let addr: BluetoothAddress = "aa:bb:cc:dd:ee:ff".parse().expect("valid MAC");
        assert_eq!(addr.to_string(), "AA:BB:CC:DD:EE:FF");
        assert_eq!(addr.to_u64(), 0x0000_AABB_CCDD_EEFF);
        assert_eq!("AA-BB-CC-DD-EE-FF".parse(), Ok(addr));
        assert!("not-a-mac".parse::<BluetoothAddress>().is_err());
        assert!("AA:BB:CC:DD:EE".parse::<BluetoothAddress>().is_err());
        assert!("AA:BB:CC:DD:EE:FF:00".parse::<BluetoothAddress>().is_err());
    }

    #[test]
    fn bluetooth_token_stays_out_of_debug() {
        let bt = BluetoothPairing {
            address: BluetoothAddress::new([1, 2, 3, 4, 5, 6]),
            fingerprint: Fingerprint::of(b"bt"),
            token: Token::new("secret-bt".to_owned()),
        };
        assert!(!format!("{bt:?}").contains("secret-bt"));
    }

    #[test]
    fn a_plus_in_a_fragment_stays_one() {
        assert_eq!(decoded("c++%20x"), "c++ x");
        assert_eq!(decoded(&encoded("a+b c")), "a+b c");
    }

    #[test]
    fn the_token_stays_out_of_the_log() {
        assert!(!format!("{:?}", pairing("h")).contains("to ken"));
        assert!(!format!("{:?}", Server::Paired(pairing("h"))).contains("to ken"));
    }
}
