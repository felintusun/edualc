//! Pairing with a short code: SPAKE2 (RustCrypto's `spake2`, Ed25519), the window as its side A
//! and edualcd as side B, and the proofs each side makes with the key it gives.
//!
//! The proofs cover the certificate the window saw in its TLS handshake: edualcd takes the
//! window's only if that is its own, so that no one between them, with a certificate of their
//! own, can pass the exchange along.

use curve25519_dalek::edwards::CompressedEdwardsY;
use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::Sha256;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use zeroize::Zeroizing;

use super::PROTOCOL;
use super::code::ShortCode;
use super::device::DeviceName;
use super::pairing::Fingerprint;
use super::token::{
    Joined, Opening, Pair, PairAnswer, PairOutcome, PairProof, PairRefused, PakeMessage,
};

/// SPAKE2's identities of the two sides.
const WINDOW: &[u8] = b"edualc window";
const EDUALCD: &[u8] = b"edualcd";
/// The byte `spake2` puts before side A's message, and side B's.
const SIDE_A: u8 = b'A';
const SIDE_B: u8 = b'B';
/// Domain separators of each side's proof.
const WINDOW_PROOF: &[u8] = b"edualc.pair.window.v1\0";
const EDUALCD_PROOF: &[u8] = b"edualc.pair.edualcd.v1\0";

/// Which side of the exchange this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Window,
    Edualcd,
}

impl Side {
    /// Returns the byte `spake2` puts before the other side's message.
    const fn theirs(self) -> u8 {
        match self {
            Self::Window => SIDE_B,
            Self::Edualcd => SIDE_A,
        }
    }
}

/// One side's exchange, from its own message to the key.
pub struct Exchange {
    side: Side,
    spake: Spake2<Ed25519Group>,
}

/// Leaves the secret state out.
impl std::fmt::Debug for Exchange {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Exchange")
            .field("side", &self.side)
            .finish_non_exhaustive()
    }
}

/// Why an exchange gave no key.
#[derive(Debug, thiserror::Error)]
pub enum PakeError {
    /// We check this ourselves: `spake2` 0.4 takes any point of the curve.
    #[error("the other side's message isn't a point of the prime-order group")]
    NotInGroup,
    #[error("the other side's message doesn't read: {0}")]
    Spake(#[source] spake2::Error),
}

impl Exchange {
    /// Starts the window's side with `code`, and returns the message to send edualcd.
    ///
    /// # Panics
    ///
    /// If `spake2` makes a message of a length other than its own.
    #[must_use]
    pub fn window(code: &ShortCode) -> (Self, PakeMessage) {
        let (spake, message) = Spake2::<Ed25519Group>::start_a(
            &Password::new(code.password().as_bytes()),
            &Identity::new(WINDOW),
            &Identity::new(EDUALCD),
        );
        (
            Self {
                side: Side::Window,
                spake,
            },
            sent(&message, SIDE_A),
        )
    }

    /// Starts edualcd's side with `code`, and returns the message to answer the window with.
    ///
    /// # Panics
    ///
    /// If `spake2` makes a message of a length other than its own.
    #[must_use]
    pub fn edualcd(code: &ShortCode) -> (Self, PakeMessage) {
        let (spake, message) = Spake2::<Ed25519Group>::start_b(
            &Password::new(code.password().as_bytes()),
            &Identity::new(WINDOW),
            &Identity::new(EDUALCD),
        );
        (
            Self {
                side: Side::Edualcd,
                spake,
            },
            sent(&message, SIDE_B),
        )
    }

    /// Takes the other side's message and returns the key both sides now hold: the same only
    /// if both used the same code.
    ///
    /// # Errors
    ///
    /// [`PakeError::NotInGroup`] if the message isn't a point of the prime-order group, other
    /// than its identity, and [`PakeError::Spake`] if `spake2` refuses it.
    pub fn finish(self, theirs: &PakeMessage) -> Result<PairKey, PakeError> {
        let point = CompressedEdwardsY(theirs.0)
            .decompress()
            .ok_or(PakeError::NotInGroup)?;
        // RFC 9382 has the key multiplied by the cofactor; `spake2` 0.4 doesn't, so a point
        // with a small-order part could tell its sender bits of our scalar.
        if !point.is_torsion_free() || point.is_small_order() {
            return Err(PakeError::NotInGroup);
        }
        let mut message = Zeroizing::new(Vec::with_capacity(1 + theirs.0.len()));
        message.push(self.side.theirs());
        message.extend_from_slice(&theirs.0);
        let key = self.spake.finish(&message).map_err(PakeError::Spake)?;
        Ok(PairKey(Zeroizing::new(key)))
    }
}

/// Why a window didn't pair.
#[derive(Debug, thiserror::Error)]
pub enum PairFailed {
    #[error(transparent)]
    Refused(#[from] PairRefused),
    #[error(transparent)]
    Pake(#[from] PakeError),
    #[error("edualcd didn't take the code: it was wrong, and is spent now; ask for a new one")]
    WrongCode,
    #[error("the machine that answered doesn't know the code: it isn't the edualcd that gave it")]
    NotEdualcd,
}

/// A window's pairing with a short code, from the opening it sends to the answer it waits for.
#[derive(Debug)]
pub struct Pairing(Exchange);

impl Pairing {
    /// Starts pairing with `code` as the device `name`, and returns the opening to send first.
    #[must_use]
    pub fn start(code: &ShortCode, name: DeviceName) -> (Self, Opening) {
        let (exchange, message) = Exchange::window(code);
        let pair = Pair {
            protocol: PROTOCOL,
            slot: code.slot(),
            name,
            message,
        };
        (Self(exchange), Opening::Pair(pair))
    }

    /// Takes edualcd's answer, and returns the proof to send it: that this window knows the
    /// code and saw the certificate `seen` in its TLS handshake.
    ///
    /// # Errors
    ///
    /// [`PairFailed::Refused`] if edualcd didn't try the code, [`PairFailed::Pake`] if its
    /// message isn't one.
    pub fn answered(
        self,
        answer: PairAnswer,
        seen: Fingerprint,
    ) -> Result<(Confirming, PairProof), PairFailed> {
        let message = match answer {
            PairAnswer::Go(message) => message,
            PairAnswer::Refused(refused) => return Err(refused.into()),
        };
        let key = self.0.finish(&message)?;
        let proof = key.window_proof(seen);
        Ok((Confirming { key, seen }, proof))
    }
}

/// A window that sent its proof, waiting for edualcd's.
#[derive(Debug)]
pub struct Confirming {
    key: PairKey,
    seen: Fingerprint,
}

impl Confirming {
    /// Takes edualcd's last word, and returns the device this window is now, with the
    /// certificate to pin from then on.
    ///
    /// # Errors
    ///
    /// [`PairFailed::WrongCode`] if edualcd didn't take the window's proof, and
    /// [`PairFailed::NotEdualcd`] if its own proof doesn't hold: whoever answered doesn't know
    /// the code.
    pub fn outcome(self, outcome: PairOutcome) -> Result<(Joined, Fingerprint), PairFailed> {
        match outcome {
            PairOutcome::WrongCode => Err(PairFailed::WrongCode),
            PairOutcome::Refused(refused) => Err(refused.into()),
            PairOutcome::Joined { proof, joined } => {
                if proof == self.key.edualcd_proof(self.seen) {
                    Ok((joined, self.seen))
                } else {
                    Err(PairFailed::NotEdualcd)
                }
            }
        }
    }
}

/// edualcd's side of a pairing, from the window's opening to its proof.
#[derive(Debug)]
pub struct Answering {
    key: PairKey,
    own: Fingerprint,
}

impl Answering {
    /// Starts edualcd's side with the code waiting in the window's slot, the window's message
    /// `theirs` and the fingerprint of edualcd's own certificate, and returns the answer to
    /// send the window.
    ///
    /// # Errors
    ///
    /// As [`Exchange::finish`] refuses the window's message.
    pub fn start(
        code: &ShortCode,
        theirs: &PakeMessage,
        own: Fingerprint,
    ) -> Result<(Self, PairAnswer), PakeError> {
        let (exchange, message) = Exchange::edualcd(code);
        let key = exchange.finish(theirs)?;
        Ok((Self { key, own }, PairAnswer::Go(message)))
    }

    /// Returns edualcd's proof to send with the device that joined, if the window's `proof`
    /// holds: it knows the code and saw edualcd's own certificate.
    #[must_use]
    pub fn check(self, proof: PairProof) -> Option<PairProof> {
        (proof == self.key.window_proof(self.own)).then(|| self.key.edualcd_proof(self.own))
    }
}

/// Returns `spake2`'s message without the byte of its side, which each side knows.
fn sent(message: &[u8], side: u8) -> PakeMessage {
    let (first, point) = message
        .split_first()
        .expect("spake2 0.4 makes no empty message");
    assert_eq!(*first, side, "spake2 0.4 marks each side's message");
    PakeMessage(
        point
            .try_into()
            .expect("spake2 0.4's Ed25519 messages hold 32 bytes after the side's"),
    )
}

/// The key an exchange gave, which the proofs are made with; cleared from memory as it is
/// dropped.
pub struct PairKey(Zeroizing<Vec<u8>>);

impl std::fmt::Debug for PairKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PairKey(..)")
    }
}

impl PairKey {
    /// Returns the window's proof: that it holds this key and saw the certificate `seen`.
    #[must_use]
    pub fn window_proof(&self, seen: Fingerprint) -> PairProof {
        self.proof(WINDOW_PROOF, seen)
    }

    /// Returns edualcd's proof: that it holds this key and its certificate is `own`.
    #[must_use]
    pub fn edualcd_proof(&self, own: Fingerprint) -> PairProof {
        self.proof(EDUALCD_PROOF, own)
    }

    fn proof(&self, domain: &[u8], fingerprint: Fingerprint) -> PairProof {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.0).expect("HMAC takes a key of any length");
        mac.update(domain);
        mac.update(fingerprint.as_bytes());
        PairProof(mac.finalize().into_bytes().into())
    }
}

#[cfg(test)]
mod tests {
    use curve25519_dalek::constants::EIGHT_TORSION;
    use curve25519_dalek::edwards::EdwardsPoint;

    use super::*;

    fn code(text: &str) -> ShortCode {
        text.parse().expect("a code")
    }

    fn certificate() -> Fingerprint {
        Fingerprint::of(b"edualcd's certificate")
    }

    /// Runs an exchange between a window with `window` and edualcd with `edualcd`.
    fn exchange(window: &ShortCode, edualcd: &ShortCode) -> (PairKey, PairKey) {
        let (window, to_edualcd) = Exchange::window(window);
        let (edualcd, to_window) = Exchange::edualcd(edualcd);
        (
            window.finish(&to_window).expect("edualcd's message"),
            edualcd.finish(&to_edualcd).expect("the window's message"),
        )
    }

    #[test]
    fn the_same_code_gives_both_sides_each_others_proofs() {
        let (window, edualcd) = exchange(&code("7-acorn-ember"), &code("7-acorn-ember"));
        assert_eq!(
            window.window_proof(certificate()),
            edualcd.window_proof(certificate())
        );
        assert_eq!(
            window.edualcd_proof(certificate()),
            edualcd.edualcd_proof(certificate())
        );
    }

    #[test]
    fn another_code_gives_proofs_that_dont_hold() {
        for other in ["7-acorn-embassy", "7-amber-ember", "8-acorn-ember"] {
            let (window, edualcd) = exchange(&code(other), &code("7-acorn-ember"));
            assert_ne!(
                window.window_proof(certificate()),
                edualcd.window_proof(certificate()),
                "{other}"
            );
            assert_ne!(
                window.edualcd_proof(certificate()),
                edualcd.edualcd_proof(certificate()),
                "{other}"
            );
        }
    }

    #[test]
    fn a_proof_holds_only_for_the_certificate_it_names() {
        let (window, edualcd) = exchange(&code("7-acorn-ember"), &code("7-acorn-ember"));
        let between = Fingerprint::of(b"a certificate of someone between");
        assert_ne!(
            window.window_proof(between),
            edualcd.window_proof(certificate())
        );
    }

    #[test]
    fn one_sides_proof_isnt_the_others() {
        let (window, _edualcd) = exchange(&code("7-acorn-ember"), &code("7-acorn-ember"));
        assert_ne!(
            window.window_proof(certificate()),
            window.edualcd_proof(certificate())
        );
    }

    #[test]
    fn a_message_outside_the_prime_order_group_is_refused() {
        let (_, to_edualcd) = Exchange::window(&code("7-acorn-ember"));
        let point = CompressedEdwardsY(to_edualcd.0)
            .decompress()
            .expect("a point");
        let torsion = EIGHT_TORSION.get(1).expect("a point of order 8");
        let refused = |point: EdwardsPoint| {
            let (edualcd, _) = Exchange::edualcd(&code("7-acorn-ember"));
            edualcd.finish(&PakeMessage(point.compress().to_bytes()))
        };
        assert!(matches!(
            refused(point + torsion),
            Err(PakeError::NotInGroup)
        ));
        assert!(matches!(refused(*torsion), Err(PakeError::NotInGroup)));
        assert!(matches!(
            refused(EdwardsPoint::default()),
            Err(PakeError::NotInGroup)
        ));
        assert!(refused(point).is_ok());
    }

    fn name() -> DeviceName {
        DeviceName::parse("laptop").expect("a name")
    }

    fn joined() -> Joined {
        Joined {
            device: crate::ipc::DeviceId::default().next(),
            token: crate::ipc::Token::new("token".to_owned()),
        }
    }

    /// Returns what a pairing's opening holds.
    fn paired_with(opening: Opening) -> Pair {
        let Opening::Pair(pair) = opening else {
            panic!("a pairing's opening")
        };
        pair
    }

    #[test]
    fn a_pairing_opens_with_its_codes_slot_and_its_name() {
        let (_window, opening) = Pairing::start(&code("7-acorn-ember"), name());
        let pair = paired_with(opening);
        assert_eq!(pair.slot, code("7-acorn-ember").slot());
        assert_eq!(pair.name, name());
        assert_eq!(pair.protocol, PROTOCOL);
    }

    /// Pairs a window typing `typed`, which sees the certificate `seen`, with edualcd waiting
    /// with `waiting` behind its certificate `own`, and returns what the window comes to.
    fn pair(
        typed: &str,
        seen: Fingerprint,
        waiting: &str,
        own: Fingerprint,
    ) -> Result<(Joined, Fingerprint), PairFailed> {
        let (window, opening) = Pairing::start(&code(typed), name());
        let pair = paired_with(opening);
        let (edualcd, answer) = Answering::start(&code(waiting), &pair.message, own)?;
        let (confirming, proof) = window.answered(answer, seen)?;
        let outcome = match edualcd.check(proof) {
            Some(proof) => PairOutcome::Joined {
                proof,
                joined: joined(),
            },
            None => PairOutcome::WrongCode,
        };
        confirming.outcome(outcome)
    }

    #[test]
    fn a_window_with_the_code_pairs_and_pins_the_certificate_it_saw() {
        let paired = pair(
            "7-acorn-ember",
            certificate(),
            "7-acorn-ember",
            certificate(),
        );
        assert_eq!(paired.ok(), Some((joined(), certificate())));
    }

    #[test]
    fn a_window_with_another_code_is_told_it_was_wrong() {
        let paired = pair(
            "7-acorn-embassy",
            certificate(),
            "7-acorn-ember",
            certificate(),
        );
        assert!(matches!(paired, Err(PairFailed::WrongCode)));
    }

    #[test]
    fn a_window_that_sees_another_certificate_doesnt_pair() {
        // Someone between them shows the window a certificate of their own, and passes the
        // messages on: edualcd doesn't take the window's proof.
        let between = Fingerprint::of(b"a certificate of someone between");
        let paired = pair("7-acorn-ember", between, "7-acorn-ember", certificate());
        assert!(matches!(paired, Err(PairFailed::WrongCode)));
    }

    #[test]
    fn a_window_doesnt_take_a_device_from_who_doesnt_know_the_code() {
        let (window, opening) = Pairing::start(&code("7-acorn-ember"), name());
        let pair = paired_with(opening);
        // It answers with a code of its own, and says the window joined.
        let (impostor, answer) =
            Answering::start(&code("7-zoom-ember"), &pair.message, certificate())
                .expect("the window's message");
        let (confirming, _proof) = window.answered(answer, certificate()).expect("an answer");
        let outcome = PairOutcome::Joined {
            proof: impostor.key.edualcd_proof(certificate()),
            joined: joined(),
        };
        assert!(matches!(
            confirming.outcome(outcome),
            Err(PairFailed::NotEdualcd)
        ));
    }

    #[test]
    fn a_window_refused_says_why() {
        let (window, _opening) = Pairing::start(&code("7-acorn-ember"), name());
        let refused = window.answered(PairAnswer::Refused(PairRefused::Blocked), certificate());
        assert!(matches!(
            refused,
            Err(PairFailed::Refused(PairRefused::Blocked))
        ));
    }

    #[test]
    fn bytes_that_arent_a_point_are_refused() {
        let (edualcd, _) = Exchange::edualcd(&code("7-acorn-ember"));
        // y = 2 is on no point of the curve.
        let bytes = std::array::from_fn(|at| if at == 0 { 2 } else { 0 });
        assert!(CompressedEdwardsY(bytes).decompress().is_none());
        assert!(matches!(
            edualcd.finish(&PakeMessage(bytes)),
            Err(PakeError::NotInGroup)
        ));
    }
}
