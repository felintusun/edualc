//! The short code a device pairs with: the number of a code edualcd keeps waiting, and two words
//! from the EFF's large word list, as `7-acorn-ember`.

use std::fmt;

use subtle::ConstantTimeEq as _;
use zeroize::Zeroize as _;

/// The EFF's large word list (CC BY 3.0 US, credited in THIRD_PARTY_LICENSES.md), without its
/// four words with a hyphen, which would read as two: one word a line, sorted, `a` to `z` only.
const WORDS: &str = include_str!("eff_large_words.txt");
/// How many words [`WORDS`] holds.
const WORD_COUNT: u16 = 7772;

/// A word of the list, by its place in it.
#[derive(Clone, Copy)]
struct Word(u16);

impl Word {
    fn parse(text: &str) -> Option<Self> {
        let at = WORDS.lines().position(|word| word == text)?;
        u16::try_from(at).ok().map(Self)
    }

    fn as_str(self) -> &'static str {
        WORDS
            .lines()
            .nth(usize::from(self.0))
            .expect("a word is made only from its place in the list")
    }
}

/// The number of a code edualcd keeps waiting, which tells it which code a device tries. It is
/// no secret; the words are.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(try_from = "u8", into = "u8")]
pub struct Slot(#[cfg_attr(test, generator(1..=Slot::HIGHEST))] u8);

impl Slot {
    /// The highest slot a code can be in.
    pub const HIGHEST: u8 = 99;

    /// Returns slot `number`, if it is one: from 1 to [`Slot::HIGHEST`].
    #[must_use]
    pub const fn new(number: u8) -> Option<Self> {
        if number >= 1 && number <= Self::HIGHEST {
            Some(Self(number))
        } else {
            None
        }
    }

    #[must_use]
    pub const fn number(self) -> u8 {
        self.0
    }
}

impl fmt::Display for Slot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

/// Why a number isn't a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a code's number is from 1 to {}", Slot::HIGHEST)]
pub struct NotASlot;

impl TryFrom<u8> for Slot {
    type Error = NotASlot;

    fn try_from(number: u8) -> Result<Self, NotASlot> {
        Self::new(number).ok_or(NotASlot)
    }
}

impl From<Slot> for u8 {
    fn from(slot: Slot) -> Self {
        slot.0
    }
}

/// A code a device pairs with: its slot and two words, written `7-acorn-ember`. Single use,
/// and good for minutes; its words are cleared from memory as it is dropped.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String", deny_unknown_fields)]
pub struct ShortCode {
    slot: Slot,
    words: [Word; 2],
}

/// Equal as compared in constant time: the words are the secret.
impl PartialEq for ShortCode {
    fn eq(&self, other: &Self) -> bool {
        let ours = self.words.map(|word| word.0);
        let theirs = other.words.map(|word| word.0);
        self.slot == other.slot && bool::from(ours.as_slice().ct_eq(theirs.as_slice()))
    }
}

impl Eq for ShortCode {}

impl ShortCode {
    /// Returns a code in `slot` with two words drawn from the system's random numbers.
    ///
    /// # Errors
    ///
    /// As the system gives no random numbers.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn random(slot: Slot) -> Result<Self, getrandom::Error> {
        Ok(Self {
            slot,
            words: [random_word()?, random_word()?],
        })
    }

    #[must_use]
    pub const fn slot(&self) -> Slot {
        self.slot
    }

    /// Returns the code as both sides of a pairing put it into SPAKE2: written out, in lower
    /// case, whatever way it was typed.
    #[must_use]
    pub fn password(&self) -> zeroize::Zeroizing<String> {
        zeroize::Zeroizing::new(self.to_string())
    }
}

/// Returns a word of the list drawn from the system's random numbers, each as likely as any.
#[cfg(not(target_arch = "wasm32"))]
fn random_word() -> Result<Word, getrandom::Error> {
    // The largest multiple of the list's length that fits in a u16: a draw at or above it is
    // drawn again, so that no word comes up more often.
    const FAIR: u16 = WORD_COUNT * (u16::MAX / WORD_COUNT);
    loop {
        let mut bytes = zeroize::Zeroizing::new([0u8; 2]);
        getrandom::fill(bytes.as_mut())?;
        let drawn = u16::from_le_bytes(*bytes);
        if drawn < FAIR {
            return Ok(Word(drawn % WORD_COUNT));
        }
    }
}

impl Drop for ShortCode {
    fn drop(&mut self) {
        for word in &mut self.words {
            word.0.zeroize();
        }
    }
}

impl fmt::Display for ShortCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [first, second] = self.words;
        write!(
            formatter,
            "{}-{}-{}",
            self.slot,
            first.as_str(),
            second.as_str()
        )
    }
}

/// Shows the slot alone: the words are the secret.
impl fmt::Debug for ShortCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ShortCode")
            .field("slot", &self.slot)
            .finish_non_exhaustive()
    }
}

/// Why text isn't a short code.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NotAShortCode {
    #[error("a code is a number and two words, as 7-acorn-ember")]
    Shape,
    #[error(transparent)]
    Slot(#[from] NotASlot),
    #[error("“{0}” isn't one of the words codes are made of")]
    Word(String),
}

/// Reads a code as you might type it: with `-` or spaces between its parts, in any case.
impl std::str::FromStr for ShortCode {
    type Err = NotAShortCode;

    fn from_str(text: &str) -> Result<Self, NotAShortCode> {
        let lower = zeroize::Zeroizing::new(text.to_lowercase());
        let mut parts = lower
            .split(|letter: char| letter == '-' || letter.is_whitespace())
            .filter(|part| !part.is_empty());
        let (Some(number), Some(first), Some(second), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(NotAShortCode::Shape);
        };
        let slot = number
            .parse::<u8>()
            .map_err(|_not_a_number| NotASlot)?
            .try_into()?;
        let word =
            |text: &str| Word::parse(text).ok_or_else(|| NotAShortCode::Word(text.to_owned()));
        Ok(Self {
            slot,
            words: [word(first)?, word(second)?],
        })
    }
}

impl TryFrom<String> for ShortCode {
    type Error = NotAShortCode;

    fn try_from(text: String) -> Result<Self, NotAShortCode> {
        let text = zeroize::Zeroizing::new(text);
        text.parse()
    }
}

impl From<ShortCode> for String {
    fn from(code: ShortCode) -> Self {
        code.to_string()
    }
}

#[cfg(test)]
pub(crate) fn generator() -> impl bolero::generator::ValueGenerator<Output = ShortCode> {
    use bolero::generator::{ValueGenerator as _, produce};
    produce::<(Slot, u16, u16)>().map_gen(|(slot, first, second)| ShortCode {
        slot,
        words: [Word(first % WORD_COUNT), Word(second % WORD_COUNT)],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(text: &str) -> ShortCode {
        text.parse().expect("a code")
    }

    #[test]
    fn the_list_is_the_effs_without_its_hyphenated_words() {
        let words: Vec<&str> = WORDS.lines().collect();
        assert_eq!(words.len(), usize::from(WORD_COUNT));
        assert!(words.windows(2).all(|pair| pair.first() < pair.last()));
        assert!(
            words
                .iter()
                .all(|word| !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_lowercase()))
        );
        assert_eq!(words.first(), Some(&"abacus"));
        assert_eq!(words.last(), Some(&"zoom"));
    }

    #[test]
    fn a_code_reads_back_as_it_is_written() {
        let written = code("7-acorn-ember");
        assert_eq!(written.slot(), Slot::new(7).expect("a slot"));
        assert_eq!(written.to_string(), "7-acorn-ember");
        assert_eq!(code(&written.to_string()), written);
    }

    #[test]
    fn a_code_reads_however_it_is_typed() {
        let written = code("7-acorn-ember");
        for typed in [
            "7 acorn ember",
            " 7-Acorn-EMBER ",
            "7 - acorn  ember",
            "07-acorn-ember",
        ] {
            assert_eq!(code(typed), written, "{typed:?}");
        }
    }

    #[test]
    fn what_isnt_a_code_says_why() {
        let refused = |text: &str| text.parse::<ShortCode>().err();
        assert_eq!(refused("acorn-ember"), Some(NotAShortCode::Shape));
        assert_eq!(refused("7-acorn"), Some(NotAShortCode::Shape));
        assert_eq!(refused("7-acorn-ember-zoom"), Some(NotAShortCode::Shape));
        assert_eq!(refused(""), Some(NotAShortCode::Shape));
        assert_eq!(
            refused("0-acorn-ember"),
            Some(NotAShortCode::Slot(NotASlot))
        );
        assert_eq!(
            refused("100-acorn-ember"),
            Some(NotAShortCode::Slot(NotASlot))
        );
        assert_eq!(
            refused("x-acorn-ember"),
            Some(NotAShortCode::Slot(NotASlot))
        );
        assert_eq!(
            refused("7-acron-ember"),
            Some(NotAShortCode::Word("acron".to_owned()))
        );
        assert_eq!(
            refused("7-castle-ember"),
            Some(NotAShortCode::Word("castle".to_owned()))
        );
        assert_eq!(refused("7-acorn-t-shirt"), Some(NotAShortCode::Shape));
    }

    #[test]
    fn a_codes_words_stay_out_of_its_debug() {
        let shown = format!("{:?}", code("7-acorn-ember"));
        assert!(
            !shown.contains("acorn") && !shown.contains("ember"),
            "{shown}"
        );
    }

    #[test]
    fn every_code_round_trips() {
        bolero::check!()
            .with_generator(generator())
            .for_each(|code: &ShortCode| {
                let kept = postcard::to_stdvec(code).expect("written");
                assert_eq!(postcard::from_bytes::<ShortCode>(&kept).as_ref(), Ok(code));
            });
    }

    #[test]
    fn random_codes_take_their_slot_and_differ() {
        let slot = Slot::new(3).expect("a slot");
        let codes: Vec<ShortCode> = (0..16)
            .map(|_| ShortCode::random(slot).expect("random numbers"))
            .collect();
        assert!(codes.iter().all(|code| code.slot() == slot));
        // 16 codes from 60 million: two the same would mean the words aren't drawn.
        assert!(
            codes
                .iter()
                .enumerate()
                .all(|(at, code)| { codes.iter().skip(at + 1).all(|other| other != code) })
        );
    }
}
