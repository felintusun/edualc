//! What a window needs to reach an edualcd and know it: the address it pairs with, which
//! `edualcd --pair` prints, and what it keeps once it has joined: its certificate's fingerprint,
//! and the device's id and token.

use std::fmt;

use secrecy::ExposeSecret as _;
use sha2::Digest;

use super::device::DeviceId;
use super::token::{Auth, JoinCode, Joined, Opening, Token};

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

/// An edualcd paired with over the network, as a window reaches it: where, and the id and token
/// this device joined with.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pairing {
    /// A name or an address, as the URL had it (an IPv6 address without its brackets).
    pub host: String,
    pub port: u16,
    pub fingerprint: Fingerprint,
    pub device: DeviceId,
    pub token: Token,
}

/// Where an edualcd is reached: over the network, or over Bluetooth.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Endpoint {
    Network {
        /// A name or an address, as the URL had it (an IPv6 address without its brackets).
        host: String,
        port: u16,
    },
    Bluetooth(BluetoothAddress),
}

/// Shown as you type it to pair with a short code: `bt://` and the Bluetooth address, or
/// `host:port`.
impl fmt::Display for Endpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network { host, port } => formatter.write_str(&authority(host, *port)),
            Self::Bluetooth(address) => write!(formatter, "bt://{address}"),
        }
    }
}

impl Endpoint {
    /// Reads where an edualcd is, as you might type it to pair with a short code: `bt://` and a
    /// Bluetooth address, or the address alone; `https://host:port`, or `host:port`. What
    /// follows a `/` or `#` is passed over.
    ///
    /// # Errors
    ///
    /// Fails if it is neither a Bluetooth address nor a host and port.
    pub fn parse(text: &str) -> Result<Self, PairingError> {
        let text = text.trim();
        if let Some(rest) = text.strip_prefix("bt://") {
            let address = rest.split(['/', '#']).next().unwrap_or_default().parse()?;
            return Ok(Self::Bluetooth(address));
        }
        if let Ok(address) = text.parse() {
            return Ok(Self::Bluetooth(address));
        }
        let (host, port, _fragment) = split_address(text.strip_prefix("https://").unwrap_or(text))?;
        Ok(Self::Network { host, port })
    }

    /// Returns the edualcd here as a device that joined it reaches it, with the certificate
    /// `fingerprint`.
    #[must_use]
    pub fn joined(self, fingerprint: Fingerprint, Joined { device, token }: Joined) -> Server {
        match self {
            Self::Network { host, port } => Server::Paired(Pairing {
                host,
                port,
                fingerprint,
                device,
                token,
            }),
            Self::Bluetooth(address) => Server::Bluetooth(BluetoothPairing {
                address,
                fingerprint,
                device,
                token,
            }),
        }
    }
}

/// An address to pair with, as edualcd shows it: where edualcd is, its certificate, and a join
/// code that lets one device join, once, within minutes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invitation {
    pub endpoint: Endpoint,
    pub fingerprint: Fingerprint,
    pub code: JoinCode,
}

impl Invitation {
    /// Returns the address to pair with: `https://host:port/#join=…&fingerprint=…`, which is the
    /// page's too, or `bt://AA:BB:CC:DD:EE:FF/#join=…&fingerprint=…`.
    #[must_use]
    pub fn url(&self) -> String {
        let place = match &self.endpoint {
            Endpoint::Network { host, port } => format!("https://{}", authority(host, *port)),
            Endpoint::Bluetooth(address) => format!("bt://{address}"),
        };
        format!(
            "{place}/#join={}&fingerprint={}",
            encoded(self.code.expose_secret()),
            self.fingerprint
        )
    }

    /// Reads an address to pair with, passing over what else its fragment holds, such as `dir`.
    ///
    /// # Errors
    ///
    /// Fails if it starts with neither `https://` nor `bt://`, names no host and port or no
    /// Bluetooth address, or lacks the join code or the certificate's fingerprint.
    pub fn parse(url: &str) -> Result<Self, PairingError> {
        let url = url.trim();
        let (endpoint, fragment) = if let Some(rest) = url.strip_prefix("https://") {
            let (host, port, fragment) = split_address(rest)?;
            (Endpoint::Network { host, port }, fragment)
        } else if let Some(rest) = url.strip_prefix("bt://") {
            let (before, fragment) = rest.split_once('#').unwrap_or((rest, ""));
            let address = before.split('/').next().unwrap_or_default().parse()?;
            (Endpoint::Bluetooth(address), fragment)
        } else {
            return Err(PairingError::NotHttps);
        };
        let mut code = None;
        let mut fingerprint = None;
        for pair in fragment.split('&') {
            match pair.split_once('=') {
                Some(("join", value)) => code = Some(decoded(value)),
                Some(("fingerprint", value)) => fingerprint = Some(decoded(value).parse()?),
                Some(_) | None => {}
            }
        }
        Ok(Self {
            endpoint,
            fingerprint: fingerprint.ok_or(PairingError::NoFingerprint)?,
            code: code
                .filter(|code| !code.is_empty())
                .map(JoinCode::new)
                .ok_or(PairingError::NoCode)?,
        })
    }

    /// Returns the edualcd as this device reaches it once it has joined.
    #[must_use]
    pub fn joined(self, joined: Joined) -> Server {
        let Self {
            endpoint,
            fingerprint,
            code: _used,
        } = self;
        endpoint.joined(fingerprint, joined)
    }
}

/// What an address a window is given names: an edualcd to pair with, or the demo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Address {
    Invitation(Invitation),
    Demo(Demo),
}

impl Address {
    /// Reads an address as edualcd prints it: `https://…#join=…&fingerprint=…` or
    /// `bt://…#join=…&fingerprint=…` to pair, and the demo's `http://host:port/`.
    ///
    /// # Errors
    ///
    /// Fails as [`Invitation::parse`] does, or if a demo's address names no host and port.
    pub fn parse(url: &str) -> Result<Self, PairingError> {
        match url.trim().strip_prefix("http://") {
            Some(rest) => {
                let (host, port, _fragment) = split_address(rest)?;
                Ok(Self::Demo(Demo { host, port }))
            }
            None => Invitation::parse(url).map(Self::Invitation),
        }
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
    #[error("the address names no host and port")]
    NoAddress,
    #[error("{0:?} isn't a port")]
    NotAPort(String),
    #[error("the address has no join code (#join=…)")]
    NoCode,
    #[error("the address has no fingerprint (…&fingerprint=…)")]
    NoFingerprint,
    #[error(transparent)]
    Fingerprint(#[from] NotAFingerprint),
    #[error(transparent)]
    BluetoothAddress(#[from] NotABluetoothAddress),
}

/// An edualcd paired with over Bluetooth Classic RFCOMM, as a window reaches it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BluetoothPairing {
    pub address: BluetoothAddress,
    pub fingerprint: Fingerprint,
    pub device: DeviceId,
    pub token: Token,
}

impl Pairing {
    /// Returns `host:port`, with an IPv6 address in brackets.
    pub fn authority(&self) -> String {
        authority(&self.host, self.port)
    }

    /// Returns the line's address: the WebSocket's, with the protocol in its query. The proof
    /// isn't in it but in the line's first frame ([`super::Opening`]).
    pub fn line_url(&self) -> String {
        line_url(&self.host, self.port)
    }
}

/// Returns the WebSocket address of the line at `host:port`, over TLS.
#[must_use]
pub fn line_url(host: &str, port: u16) -> String {
    format!(
        "wss://{}/api/line?protocol={}",
        authority(host, port),
        super::PROTOCOL
    )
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

/// Returns `host:port`, with an IPv6 address in brackets.
pub(crate) fn authority(host: &str, port: u16) -> String {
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

    /// Returns what the line says first: the device's proof to a paired edualcd, or the demo's
    /// opening, which shows no secret.
    #[must_use]
    pub fn opening(&self) -> Opening {
        match self {
            Self::Paired(Pairing {
                fingerprint,
                device,
                token,
                ..
            })
            | Self::Bluetooth(BluetoothPairing {
                fingerprint,
                device,
                token,
                ..
            }) => Opening::Device(Auth::bind(*device, token, super::PROTOCOL, *fingerprint)),
            Self::Demo(_) => Opening::Demo {
                protocol: super::PROTOCOL,
            },
        }
    }

    #[must_use]
    pub fn is_demo(&self) -> bool {
        matches!(self, Self::Demo(_))
    }

    /// Returns how it is reached, which tells it apart from another.
    #[must_use]
    pub fn place(&self) -> Place {
        match self {
            Self::Paired(Pairing { host, port, .. }) => Place::Network {
                host: host.clone(),
                port: *port,
            },
            Self::Bluetooth(BluetoothPairing { address, .. }) => Place::Bluetooth(*address),
            Self::Demo(Demo { host, port }) => Place::Demo {
                host: host.clone(),
                port: *port,
            },
        }
    }
}

/// How an edualcd is reached: at an address, by its transport and security kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// Over TLS at `host:port`.
    Network {
        host: String,
        port: u16,
    },
    Bluetooth(BluetoothAddress),
    /// A demo's, in plain at `host:port`.
    Demo {
        host: String,
        port: u16,
    },
}

impl Place {
    /// Returns its short label: the host, or the Bluetooth address.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Network { host, .. } | Self::Demo { host, .. } => host.clone(),
            Self::Bluetooth(address) => address.to_string(),
        }
    }

    /// Returns `host:port` (with an IPv6 address in brackets), or the Bluetooth address.
    #[must_use]
    pub fn authority(&self) -> String {
        match self {
            Self::Network { host, port } | Self::Demo { host, port } => authority(host, *port),
            Self::Bluetooth(address) => address.to_string(),
        }
    }
}

impl Invitation {
    /// Returns where the edualcd that made it is reached.
    #[must_use]
    pub fn place(&self) -> Place {
        match &self.endpoint {
            Endpoint::Network { host, port } => Place::Network {
                host: host.clone(),
                port: *port,
            },
            Endpoint::Bluetooth(address) => Place::Bluetooth(*address),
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
            device: DeviceId::default().next(),
            token: Token::new("to ken/&".to_owned()),
        }
    }

    fn invitation(endpoint: Endpoint) -> Invitation {
        Invitation {
            endpoint,
            fingerprint: Fingerprint::of(b"a certificate"),
            code: JoinCode::new("co de/&".to_owned()),
        }
    }

    fn network(host: &str) -> Endpoint {
        Endpoint::Network {
            host: host.to_owned(),
            port: 7878,
        }
    }

    #[test]
    fn a_printed_address_reads_back() {
        let bluetooth = Endpoint::Bluetooth(BluetoothAddress::new([0xAA, 0xBB, 0xCC, 0, 1, 2]));
        for endpoint in [
            network("box.local"),
            network("127.0.0.1"),
            network("::1"),
            bluetooth,
        ] {
            let invitation = invitation(endpoint);
            assert_eq!(Invitation::parse(&invitation.url()), Ok(invitation.clone()));
            assert_eq!(
                Address::parse(&invitation.url()),
                Ok(Address::Invitation(invitation))
            );
        }
        assert!(
            invitation(network("::1"))
                .url()
                .starts_with("https://[::1]:7878/#join=")
        );
    }

    #[test]
    fn a_joined_device_keeps_where_it_joined_and_its_token() {
        let token = Token::new("device token".to_owned());
        let device = DeviceId::default().next();
        let server = invitation(network("box")).joined(Joined {
            device,
            token: token.clone(),
        });
        assert_eq!(
            server,
            Server::Paired(Pairing {
                host: "box".to_owned(),
                port: 7878,
                fingerprint: Fingerprint::of(b"a certificate"),
                device,
                token: token.clone(),
            })
        );
        let Opening::Device(auth) = server.opening() else {
            panic!("a paired edualcd is shown the device's proof");
        };
        assert_eq!(auth.device, device);
        assert!(auth.verifies(
            &token,
            super::super::PROTOCOL,
            Fingerprint::of(b"a certificate")
        ));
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
        let url = format!("https://h:1/#dir=%2Ftmp&join=c&fingerprint={shown}");
        assert_eq!(
            Invitation::parse(&url).map(|invitation| invitation.fingerprint),
            Ok(fingerprint)
        );
    }

    #[test]
    fn incomplete_addresses_are_refused() {
        let fingerprint = Fingerprint::of(b"x");
        let refused = |url: &str| Invitation::parse(url).map(|_| ());
        assert_eq!(refused("http://h:1/#join=c"), Err(PairingError::NotHttps));
        assert_eq!(
            refused(&format!("https://h/#join=c&fingerprint={fingerprint}")),
            Err(PairingError::NoAddress)
        );
        assert_eq!(
            refused(&format!("https://h:1/#fingerprint={fingerprint}")),
            Err(PairingError::NoCode)
        );
        assert_eq!(
            refused(&format!("https://h:1/#token=t&fingerprint={fingerprint}")),
            Err(PairingError::NoCode)
        );
        assert_eq!(
            refused("https://h:1/#join=c"),
            Err(PairingError::NoFingerprint)
        );
        assert!(matches!(
            refused("https://h:1/#join=c&fingerprint=abc"),
            Err(PairingError::Fingerprint(_))
        ));
        assert!(matches!(
            refused(&format!("bt://AA:BB/#join=c&fingerprint={fingerprint}")),
            Err(PairingError::BluetoothAddress(_))
        ));
    }

    #[test]
    fn neither_code_nor_token_is_in_an_address_a_line_goes_to() {
        let line = pairing("box").line_url();
        assert!(!line.contains("join"));
        assert!(!line.contains("token"));
        assert!(!line.contains("to%20ken"));
    }

    #[test]
    fn a_demo_is_reached_by_its_plain_address() {
        let demo = Demo {
            host: "10.0.2.2".to_owned(),
            port: 7878,
        };
        assert_eq!(
            Address::parse("http://10.0.2.2:7878/"),
            Ok(Address::Demo(demo.clone()))
        );
        let demo = Server::Demo(demo);
        assert!(
            demo.line_url()
                .is_some_and(|url| url.starts_with("ws://10.0.2.2:7878/api/line?"))
        );
        assert_eq!(
            demo.opening(),
            Opening::Demo {
                protocol: super::super::PROTOCOL
            }
        );
        let paired = Server::Paired(pairing("box"));
        assert!(
            paired
                .line_url()
                .is_some_and(|url| url.starts_with("wss://box:7878/"))
        );
        let bluetooth = Server::Bluetooth(BluetoothPairing {
            address: BluetoothAddress::new([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]),
            fingerprint: Fingerprint::of(b"bt cert"),
            device: DeviceId::default(),
            token: Token::new("bt tok".to_owned()),
        });
        assert_eq!(bluetooth.line_url(), None);
        for server in [demo, paired, bluetooth] {
            let kept = serde_json::to_string(&server).expect("written");
            assert_eq!(serde_json::from_str::<Server>(&kept).ok(), Some(server));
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
    fn a_plus_in_a_fragment_stays_one() {
        assert_eq!(decoded("c++%20x"), "c++ x");
        assert_eq!(decoded(&encoded("a+b c")), "a+b c");
    }
}
