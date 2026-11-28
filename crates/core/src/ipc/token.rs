//! The token a line shows to be let in: cleared from memory as it goes, never shown by `Debug`
//! or `Display`, and compared in constant time.

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use super::pairing::Fingerprint;

/// Domain separator for WebSocket line authentication proofs.
const AUTH_DOMAIN: &[u8] = b"edualc.line.auth.v1\0";
/// SHA-256 block size in bytes (RFC 2104).
const HMAC_BLOCK: usize = 64;

/// A token.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Token(Zeroizing<String>);

impl Token {
    #[must_use]
    pub fn new(token: String) -> Self {
        Self(Zeroizing::new(token))
    }

    /// Returns the token as text, to put in an address or a file.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns whether `other` is this token. We compare the SHA-256 of each in constant time,
    /// so that how long this takes tells neither the length nor where they differ.
    #[must_use]
    pub fn admits(&self, other: &Self) -> bool {
        let ours = Sha256::digest(self.0.as_bytes());
        let theirs = Sha256::digest(other.0.as_bytes());
        ours.ct_eq(&theirs).into()
    }
}

/// Equal as `admits` has it: in constant time.
impl PartialEq for Token {
    fn eq(&self, other: &Self) -> bool {
        self.admits(other)
    }
}

impl Eq for Token {}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(..)")
    }
}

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

/// What a line says first, and nothing else until edualcd has let it in: the protocol version and
/// an HMAC-SHA256 proof binding the token to the negotiated protocol and server certificate
/// fingerprint, in a frame of its own so neither the token nor proof appears in any address.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Auth {
    pub protocol: u32,
    pub mac: AuthMac,
}

impl Auth {
    /// Builds an authenticated handshake frame binding `token` to `protocol` and `fingerprint`.
    #[must_use]
    pub fn bind(token: &Token, protocol: u32, fingerprint: Option<Fingerprint>) -> Self {
        let mac = AuthMac(hmac_sha256(
            token.as_str().as_bytes(),
            &auth_transcript(protocol, fingerprint),
        ));
        Self { protocol, mac }
    }

    /// Builds an unauthenticated handshake frame for a plain demo server, still bound to `protocol`.
    #[must_use]
    pub fn demo(protocol: u32) -> Self {
        Self::bind(&Token::new(String::new()), protocol, None)
    }

    /// Returns whether this frame matches `token`, `expected_protocol`, and `expected_fingerprint`
    /// in constant time.
    #[must_use]
    pub fn verifies(
        &self,
        token: &Token,
        expected_protocol: u32,
        expected_fingerprint: Option<Fingerprint>,
    ) -> bool {
        if self.protocol != expected_protocol {
            return false;
        }
        let expected = Self::bind(token, expected_protocol, expected_fingerprint);
        self.mac == expected.mac
    }
}

/// Canonical transcript covered by [`AuthMac`].
fn auth_transcript(protocol: u32, fingerprint: Option<Fingerprint>) -> Vec<u8> {
    let mut message = Vec::with_capacity(AUTH_DOMAIN.len() + 4 + 1 + 32);
    message.extend_from_slice(AUTH_DOMAIN);
    message.extend_from_slice(&protocol.to_le_bytes());
    match fingerprint {
        None => message.push(0u8),
        Some(fp) => {
            message.push(1u8);
            message.extend_from_slice(fp.as_bytes());
        }
    }
    message
}

/// Computes RFC 2104 HMAC-SHA256, zeroizing the derived key pads on drop.
fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut key_block = Zeroizing::new([0u8; HMAC_BLOCK]);
    if key.len() > HMAC_BLOCK {
        let digest = Sha256::digest(key);
        for (slot, &byte) in key_block.iter_mut().zip(digest.iter()) {
            *slot = byte;
        }
    } else {
        for (slot, &byte) in key_block.iter_mut().zip(key.iter()) {
            *slot = byte;
        }
    }

    let mut inner_pad = Zeroizing::new([0x36u8; HMAC_BLOCK]);
    let mut outer_pad = Zeroizing::new([0x5cu8; HMAC_BLOCK]);
    for ((inner, outer), &key_byte) in inner_pad
        .iter_mut()
        .zip(outer_pad.iter_mut())
        .zip(key_block.iter())
    {
        *inner ^= key_byte;
        *outer ^= key_byte;
    }

    let mut inner_hasher = Sha256::new();
    inner_hasher.update(inner_pad.as_slice());
    inner_hasher.update(message);
    let inner_digest = inner_hasher.finalize();

    let mut outer_hasher = Sha256::new();
    outer_hasher.update(outer_pad.as_slice());
    outer_hasher.update(inner_digest);
    outer_hasher.finalize().into()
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
    fn a_token_is_never_shown() {
        let token = Token::new("to ken".to_owned());
        assert!(!format!("{token:?}").contains("to ken"));
        let auth = Auth::bind(&token, 51, None);
        assert!(!format!("{auth:?}").contains("to ken"));
    }

    #[test]
    fn hmac_sha256_matches_rfc4231_vectors() {
        let hex = |bytes: [u8; 32]| -> String {
            bytes.iter().map(|byte| format!("{byte:02x}")).collect()
        };
        // RFC 4231 Test Case 1.
        assert_eq!(
            hex(hmac_sha256(&[0x0bu8; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        // RFC 4231 Test Case 2.
        assert_eq!(
            hex(hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // RFC 4231 Test Case 6 (key longer than block size).
        assert_eq!(
            hex(hmac_sha256(
                &[0xaau8; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn auth_binds_token_protocol_and_certificate_fingerprint() {
        let token = Token::new("secret".to_owned());
        let other_token = Token::new("secreT".to_owned());
        let fp = Fingerprint::of(b"server-cert-a");
        let other_fp = Fingerprint::of(b"server-cert-b");

        let bound = Auth::bind(&token, 51, Some(fp));
        assert!(bound.verifies(&token, 51, Some(fp)));
        assert!(!bound.verifies(&other_token, 51, Some(fp)));
        assert!(!bound.verifies(&token, 50, Some(fp)));
        assert!(!bound.verifies(&token, 51, Some(other_fp)));
        assert!(!bound.verifies(&token, 51, None));

        let unbound = Auth::bind(&token, 51, None);
        assert!(!unbound.verifies(&token, 51, Some(fp)));
    }
}
