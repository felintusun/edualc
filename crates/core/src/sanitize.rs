//! Reveals invisible Unicode characters that can hide instructions or disguise paths and
//! commands in permission cards, diffs and trust previews.

use std::borrow::Cow;

/// Returns whether `character` is an invisible formatting, bidirectional override or Unicode tag
/// character that can disguise text shown to the user.
pub fn is_hidden(character: char) -> bool {
    matches!(
        character,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// Returns whether `text` contains any hidden character [`is_hidden`] flags.
pub fn has_hidden(text: &str) -> bool {
    text.chars().any(is_hidden)
}

/// Replaces any hidden character in `text` with its code point (`[U+202E]`), leaving ordinary
/// text borrowed without allocation.
pub fn reveal_hidden(text: &str) -> Cow<'_, str> {
    if !has_hidden(text) {
        return Cow::Borrowed(text);
    }
    let mut revealed = String::with_capacity(text.len());
    for character in text.chars() {
        if is_hidden(character) {
            revealed.push_str("[U+");
            let code = u32::from(character);
            let digits = if code > 0xFFFF { 5 } else { 4 };
            for shift in (0..digits).rev() {
                let nibble = (code >> (shift * 4)) & 0xF;
                if let Some(digit) = char::from_digit(nibble, 16) {
                    revealed.push(digit.to_ascii_uppercase());
                }
            }
            revealed.push(']');
        } else {
            revealed.push(character);
        }
    }
    Cow::Owned(revealed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_text_stays_borrowed_and_hidden_chars_show_their_code_points() {
        let plain = "cargo test --locked  日本語  🦀\n\tline";
        assert!(matches!(reveal_hidden(plain), Cow::Borrowed(text) if text == plain));
        assert!(!has_hidden(plain));

        let disguised = "safe\u{202E}txt.exe\u{200B}\u{E0041}";
        assert!(has_hidden(disguised));
        assert_eq!(
            reveal_hidden(disguised).as_ref(),
            "safe[U+202E]txt.exe[U+200B][U+E0041]"
        );
    }
}
