//! What a line says first to be let in: a paired device's proof made with its token, or a join
//! code. Tokens and codes are `secrecy`'s secrets, compared in constant time.

use hmac::{Hmac, KeyInit as _, Mac as _};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::code::Slot;
use super::device::{DeviceId, DeviceName};
use super::pairing::Fingerprint;

/// Domain separator for line authentication proofs.
const AUTH_DOMAIN: &[u8] = b"edualc.line.auth.v2\0";

/// A device's token, the key of its proof.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(transparent)]
pub struct Token(#[cfg_attr(test, generator(super::generate::secret()))] SecretString);

impl Token {
    #[must_use]
    pub fn new(token: String) -> Self {
        Self(SecretString::from(token))
    }

    /// Returns whether `other` is this token. We compare the SHA-256 of each in constant time,
    /// so that how long this takes tells neither the length nor where they differ.
    #[must_use]
    pub fn admits(&self, other: &Self) -> bool {
        let ours = Sha256::digest(self.expose_secret().as_bytes());
        let theirs = Sha256::digest(other.expose_secret().as_bytes());
        ours.ct_eq(&theirs).into()
    }
}

impl ExposeSecret<str> for Token {
    fn expose_secret(&self) -> &str {
        self.0.expose_secret()
    }
}

/// Written as it is, into the device's own file or its [`Joined`].
impl serde::Serialize for Token {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.expose_secret())
    }
}

/// Equal as `admits` has it: in constant time.
impl PartialEq for Token {
    fn eq(&self, other: &Self) -> bool {
        self.admits(other)
    }
}

impl Eq for Token {}

/// Keyed HMAC-SHA256 tag authenticating a line handshake without putting the raw token on the wire.
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct AuthMac([u8; 32]);

impl PartialEq for AuthMac {
    fn eq(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl Eq for AuthMac {}

impl std::fmt::Debug for AuthMac {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthMac(..)")
    }
}

/// A paired device's proof, which its line says first: an HMAC-SHA256 under the device's token
/// of the protocol, the device's id and the server certificate's fingerprint.
///
/// The proof is the same on every line of the device to the same server and protocol: whoever
/// sees one can show it again, so it is kept as secret as the token.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Auth {
    pub protocol: u32,
    pub device: DeviceId,
    pub mac: AuthMac,
}

impl Auth {
    /// Returns `device`'s proof with `token` for `protocol`, to the server whose certificate is
    /// `fingerprint`.
    #[must_use]
    pub fn bind(device: DeviceId, token: &Token, protocol: u32, fingerprint: Fingerprint) -> Self {
        // Each field has a fixed size, so the transcript reads only one way.
        let mac = AuthMac(hmac_sha256(
            token.expose_secret().as_bytes(),
            &[
                AUTH_DOMAIN,
                &protocol.to_le_bytes(),
                &device.to_le_bytes(),
                fingerprint.as_bytes(),
            ],
        ));
        Self {
            protocol,
            device,
            mac,
        }
    }

    /// Returns whether this proof was made with `token` for `protocol` and `fingerprint`,
    /// comparing in constant time.
    #[must_use]
    pub fn verifies(&self, token: &Token, protocol: u32, fingerprint: Fingerprint) -> bool {
        self.protocol == protocol
            && self.mac == Self::bind(self.device, token, protocol, fingerprint).mac
    }
}

/// A single-use code that lets a new device join edualcd: shown as you pair, it expires within
/// minutes. It is held and compared as a [`Token`] is.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Clone, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct JoinCode(Token);

impl JoinCode {
    #[must_use]
    pub fn new(code: String) -> Self {
        Self(Token::new(code))
    }
}

impl ExposeSecret<str> for JoinCode {
    fn expose_secret(&self) -> &str {
        self.0.expose_secret()
    }
}

/// A new device's request to join with a join code, which its line says first.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Join {
    pub protocol: u32,
    pub code: JoinCode,
    pub name: DeviceName,
}

/// edualcd's answer to a [`Join`] it lets in, after which it hangs up: the device's id and the
/// token it proves itself with from then on.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Joined {
    pub device: DeviceId,
    pub token: Token,
}

/// A new device's request to pair with a short code, which its line says first: the code's
/// slot, which isn't secret, and its SPAKE2 message made with the code's words.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pair {
    pub protocol: u32,
    pub slot: Slot,
    pub name: DeviceName,
    pub message: PakeMessage,
}

/// One side's SPAKE2 message: a point of Ed25519, compressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PakeMessage(pub(crate) [u8; 32]);

/// edualcd's answer to a [`Pair`]: its own SPAKE2 message, or why it doesn't try the code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PairAnswer {
    Go(PakeMessage),
    Refused(PairRefused),
}

/// Why edualcd doesn't try a short code.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, thiserror::Error,
)]
pub enum PairRefused {
    #[error("edualcd has no code with that number waiting: it may have run out")]
    NoCode,
    #[error("edualcd takes no codes for now, after wrong ones in a row")]
    Blocked,
    #[error("edualcd couldn't keep the device that joined: its log says why")]
    NotKept,
}

/// A side's proof that it knows the code and sees edualcd's certificate: an HMAC-SHA256 under
/// the key SPAKE2 gave. The window sends its own after [`PairAnswer::Go`]; edualcd answers
/// with its own only if the window's holds.
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct PairProof(pub(crate) [u8; 32]);

impl PartialEq for PairProof {
    fn eq(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl Eq for PairProof {}

impl std::fmt::Debug for PairProof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PairProof(..)")
    }
}

/// edualcd's last word on a pairing, after which it hangs up.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub enum PairOutcome {
    /// The window's proof held: edualcd's own, and the device it is now.
    Joined { proof: PairProof, joined: Joined },
    /// The window's proof didn't hold: the code was wrong, and is spent.
    WrongCode,
    /// The proof wasn't checked, as the code ran out or pairing was blocked meanwhile; or it
    /// held, but the device wasn't kept.
    Refused(PairRefused),
}

/// What a line says first, and nothing else until edualcd has let it in.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Opening {
    /// A paired device shows its proof.
    Device(Auth),
    /// A new device redeems a join code.
    Join(Join),
    /// A new device pairs with a short code.
    Pair(Pair),
    /// A window of the demo, which holds no secret.
    Demo { protocol: u32 },
}

/// The WebSocket close code edualcd ends a line with whose opening it refused: a proof or a join
/// code it doesn't take (an application's code, in 4000–4999).
pub const OPENING_REFUSED: u16 = 4401;

/// edualcd's answer to a device's proof over a stream (TCP or Bluetooth), which has no close
/// code to refuse with ([`OPENING_REFUSED`]). A refused device is told, so that it pairs again
/// rather than trying the line again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Admission {
    In,
    Refused,
}

impl Opening {
    #[must_use]
    pub fn protocol(&self) -> u32 {
        match self {
            Self::Device(Auth { protocol, .. })
            | Self::Join(Join { protocol, .. })
            | Self::Pair(Pair { protocol, .. })
            | Self::Demo { protocol } => *protocol,
        }
    }
}

/// Returns the HMAC-SHA256 of `parts`, one after the other, under `key`.
fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_token_is_admitted() {
        let token = Token::new("secret".to_owned());
        assert!(token.admits(&Token::new("secret".to_owned())));
        assert!(!token.admits(&Token::new("secreT".to_owned())));
        assert!(!token.admits(&Token::new("secret ".to_owned())));
        assert!(!token.admits(&Token::new(String::new())));
    }

    #[test]
    fn a_joined_device_reads_back_its_token() {
        let joined = Joined {
            device: DeviceId::default().next(),
            token: Token::new("to ken".to_owned()),
        };
        let kept = postcard::to_stdvec(&joined).expect("written");
        assert_eq!(postcard::from_bytes::<Joined>(&kept), Ok(joined));
    }

    #[test]
    fn hmac_sha256_matches_rfc4231_vectors() {
        let hex = |bytes: [u8; 32]| -> String {
            bytes.iter().map(|byte| format!("{byte:02x}")).collect()
        };
        // RFC 4231 Test Case 1.
        assert_eq!(
            hex(hmac_sha256(&[0x0bu8; 20], &[b"Hi There"])),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        // RFC 4231 Test Case 2.
        assert_eq!(
            hex(hmac_sha256(
                b"Jefe",
                &[b"what do ya ", b"want for nothing?"]
            )),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // RFC 4231 Test Case 6 (key longer than block size).
        assert_eq!(
            hex(hmac_sha256(
                &[0xaau8; 131],
                &[b"Test Using Larger Than Block-Size Key - Hash Key First"]
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn auth_binds_token_protocol_device_and_certificate_fingerprint() {
        let token = Token::new("secret".to_owned());
        let other_token = Token::new("secreT".to_owned());
        let fp = Fingerprint::of(b"server-cert-a");
        let other_fp = Fingerprint::of(b"server-cert-b");
        let device = DeviceId::default();

        let bound = Auth::bind(device, &token, 51, fp);
        assert!(bound.verifies(&token, 51, fp));
        assert!(!bound.verifies(&other_token, 51, fp));
        assert!(!bound.verifies(&token, 50, fp));
        assert!(!bound.verifies(&token, 51, other_fp));

        // Another device can't take this device's proof as its own.
        let claimed = Auth {
            device: device.next(),
            ..bound
        };
        assert!(!claimed.verifies(&token, 51, fp));
    }

    #[test]
    fn an_opening_tells_its_protocol() {
        let auth = Auth::bind(
            DeviceId::default(),
            &Token::new("t".to_owned()),
            7,
            Fingerprint::of(b"c"),
        );
        assert_eq!(Opening::Device(auth).protocol(), 7);
        assert_eq!(Opening::Demo { protocol: 8 }.protocol(), 8);
        let join = Join {
            protocol: 9,
            code: JoinCode::new("c".to_owned()),
            name: DeviceName::parse("laptop").expect("a name"),
        };
        assert_eq!(Opening::Join(join).protocol(), 9);
    }
}
