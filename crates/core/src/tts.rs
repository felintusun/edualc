//! Speech engines found on PATH, and cleaning Markdown prose for speech.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Whether a message is being prepared for speech or actively being spoken.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SpeechState {
    #[default]
    Idle,
    Preparing,
    Speaking,
}

/// Language hint for speech output and speech input.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeechLanguage {
    /// Follow the engine's or system's default language (auto-detect).
    #[default]
    Auto,
    /// English (`en` / `en-US`).
    English,
    /// Japanese (`ja` / `ja-JP`).
    Japanese,
    /// German (`de` / `de-DE`).
    German,
    /// French (`fr` / `fr-FR`).
    French,
    /// Spanish (`es` / `es-ES`).
    Spanish,
    /// Italian (`it` / `it-IT`).
    Italian,
    /// Portuguese (`pt` / `pt-BR`).
    Portuguese,
    /// Chinese (`zh` / `zh-CN`).
    Chinese,
    /// Korean (`ko` / `ko-KR`).
    Korean,
    /// Hindi (`hi` / `hi-IN`).
    Hindi,
    /// Arabic (`ar` / `ar-SA`).
    Arabic,
    /// Turkish (`tr` / `tr-TR`).
    Turkish,
}

impl SpeechLanguage {
    /// All languages offered in the Settings language picker, in display order.
    pub const ALL: &'static [Self] = &[
        Self::Auto,
        Self::English,
        Self::Japanese,
        Self::German,
        Self::French,
        Self::Spanish,
        Self::Italian,
        Self::Portuguese,
        Self::Chinese,
        Self::Korean,
        Self::Hindi,
        Self::Arabic,
        Self::Turkish,
    ];

    /// Languages natively spoken by the built-in Kokoro-82M model, in display order.
    pub const KOKORO_SUPPORTED: &'static [Self] = &[
        Self::Auto,
        Self::English,
        Self::Japanese,
        Self::French,
        Self::Spanish,
        Self::Italian,
        Self::Portuguese,
        Self::Chinese,
        Self::Hindi,
    ];

    /// Returns the languages offered in Settings → Speech output for `engine`.
    pub fn for_tts_engine(engine: Option<TtsEngine>) -> &'static [Self] {
        match engine {
            Some(TtsEngine::Candle) => Self::KOKORO_SUPPORTED,
            _ => Self::ALL,
        }
    }

    /// Returns the display label shown in the Settings language picker.
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto-detect",
            Self::English => "English",
            Self::Japanese => "Japanese (日本語)",
            Self::German => "German (Deutsch)",
            Self::French => "French (Français)",
            Self::Spanish => "Spanish (Español)",
            Self::Italian => "Italian (Italiano)",
            Self::Portuguese => "Portuguese (Português)",
            Self::Chinese => "Chinese (中文)",
            Self::Korean => "Korean (한국어)",
            Self::Hindi => "Hindi (हिन्दी)",
            Self::Arabic => "Arabic (العربية)",
            Self::Turkish => "Turkish (Türkçe)",
        }
    }

    /// Returns the index of this language in [`Self::ALL`].
    pub fn picker_index(self) -> usize {
        Self::ALL.iter().position(|&lang| lang == self).unwrap_or(0)
    }

    /// Returns the ISO 639-1 language code (`ja`, `en`, `de`, ...), or `None` for automatic.
    pub fn iso_code(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::English => Some("en"),
            Self::Japanese => Some("ja"),
            Self::German => Some("de"),
            Self::French => Some("fr"),
            Self::Spanish => Some("es"),
            Self::Italian => Some("it"),
            Self::Portuguese => Some("pt"),
            Self::Chinese => Some("zh"),
            Self::Korean => Some("ko"),
            Self::Hindi => Some("hi"),
            Self::Arabic => Some("ar"),
            Self::Turkish => Some("tr"),
        }
    }

    /// Parses an ISO 639-1 language code (`ja`, `en`, `de`, ...) into a [`SpeechLanguage`].
    pub fn from_iso_code(code: &str) -> Option<Self> {
        match code {
            "en" => Some(Self::English),
            "ja" => Some(Self::Japanese),
            "de" => Some(Self::German),
            "fr" => Some(Self::French),
            "es" => Some(Self::Spanish),
            "it" => Some(Self::Italian),
            "pt" => Some(Self::Portuguese),
            "zh" => Some(Self::Chinese),
            "ko" => Some(Self::Korean),
            "hi" => Some(Self::Hindi),
            "ar" => Some(Self::Arabic),
            "tr" => Some(Self::Turkish),
            _ => None,
        }
    }

    /// Returns a system-level instruction asking a model to reply in this language regardless of
    /// input language, keeping code, identifiers, file paths, and command output untouched.
    pub fn reply_instruction(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::English => Some(
                "Always reply in English, regardless of the user's input language. Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Japanese => Some(
                "Always reply in Japanese (日本語), regardless of the user's input language. Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::German => Some(
                "Always reply in German (Deutsch), regardless of the user's input language. Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::French => Some(
                "Always reply in French (Français), regardless of the user's input language. Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Spanish => Some(
                "Always reply in Spanish (Español), regardless of the user's input language. Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Italian => Some(
                "Always reply in Italian (Italiano), regardless of the user's input language. Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Portuguese => Some(
                "Always reply in Portuguese (Português), regardless of the user's input language. Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Chinese => Some(
                "Always reply in Chinese (中文), regardless of the user's input language. Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Korean => Some(
                "Always reply in Korean (한국어), regardless of the user's input language. Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Hindi => Some(
                "Always reply in Hindi (हिन्दी), regardless of the user's input language. Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Arabic => Some(
                "Always reply in Arabic (العربية), regardless of the user's input language. Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Turkish => Some(
                "Always reply in Turkish (Türkçe), regardless of the user's input language. Keep code, identifiers, file paths, and command output in their original form.",
            ),
        }
    }

    /// Returns a mid-session instruction that explicitly supersedes an earlier reply language
    /// choice when the user switches languages inside an open session.
    pub fn reply_switch_instruction(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::English => Some(
                "The user changed the reply language setting to English. From this turn onward, supersede any earlier reply language instruction and reply in English. Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Japanese => Some(
                "The user changed the reply language setting to Japanese (日本語). From this turn onward, supersede any earlier reply language instruction and reply in Japanese (日本語). Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::German => Some(
                "The user changed the reply language setting to German (Deutsch). From this turn onward, supersede any earlier reply language instruction and reply in German (Deutsch). Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::French => Some(
                "The user changed the reply language setting to French (Français). From this turn onward, supersede any earlier reply language instruction and reply in French (Français). Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Spanish => Some(
                "The user changed the reply language setting to Spanish (Español). From this turn onward, supersede any earlier reply language instruction and reply in Spanish (Español). Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Italian => Some(
                "The user changed the reply language setting to Italian (Italiano). From this turn onward, supersede any earlier reply language instruction and reply in Italian (Italiano). Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Portuguese => Some(
                "The user changed the reply language setting to Portuguese (Português). From this turn onward, supersede any earlier reply language instruction and reply in Portuguese (Português). Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Chinese => Some(
                "The user changed the reply language setting to Chinese (中文). From this turn onward, supersede any earlier reply language instruction and reply in Chinese (中文). Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Korean => Some(
                "The user changed the reply language setting to Korean (한국어). From this turn onward, supersede any earlier reply language instruction and reply in Korean (한국어). Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Hindi => Some(
                "The user changed the reply language setting to Hindi (हिन्दी). From this turn onward, supersede any earlier reply language instruction and reply in Hindi (हिन्दी). Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Arabic => Some(
                "The user changed the reply language setting to Arabic (العربية). From this turn onward, supersede any earlier reply language instruction and reply in Arabic (العربية). Keep code, identifiers, file paths, and command output in their original form.",
            ),
            Self::Turkish => Some(
                "The user changed the reply language setting to Turkish (Türkçe). From this turn onward, supersede any earlier reply language instruction and reply in Turkish (Türkçe). Keep code, identifiers, file paths, and command output in their original form.",
            ),
        }
    }

    /// Returns the BCP-47 locale tag (`ja-JP`, `en-US`, ...), or `None` for automatic.
    pub fn bcp47(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::English => Some("en-US"),
            Self::Japanese => Some("ja-JP"),
            Self::German => Some("de-DE"),
            Self::French => Some("fr-FR"),
            Self::Spanish => Some("es-ES"),
            Self::Italian => Some("it-IT"),
            Self::Portuguese => Some("pt-BR"),
            Self::Chinese => Some("zh-CN"),
            Self::Korean => Some("ko-KR"),
            Self::Hindi => Some("hi-IN"),
            Self::Arabic => Some("ar-SA"),
            Self::Turkish => Some("tr-TR"),
        }
    }

    /// Returns macOS `say`'s default built-in voice for this language, if any.
    pub fn macos_default_voice(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::English => Some("Samantha"),
            Self::Japanese => Some("Kyoko"),
            Self::German => Some("Anna"),
            Self::French => Some("Thomas"),
            Self::Spanish => Some("Monica"),
            Self::Italian => Some("Alice"),
            Self::Portuguese => Some("Luciana"),
            Self::Chinese => Some("Tingting"),
            Self::Korean => Some("Yuna"),
            Self::Hindi => Some("Lekha"),
            Self::Arabic => Some("Maged"),
            Self::Turkish => Some("Yelda"),
        }
    }
}

/// A local text-to-speech engine that reads an assistant's message aloud.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TtsEngine {
    /// Built-in sandboxed Candle Kokoro-82M helper (`edualc-speech`), pure Rust (no espeak).
    Candle,
    /// Speech Dispatcher (`spd-say`) on Linux.
    SpdSay,
    /// eSpeak NG (`espeak-ng`).
    EspeakNg,
    /// Classic eSpeak (`espeak`).
    Espeak,
    /// macOS built-in `say`.
    Say,
    /// Windows built-in `System.Speech` via PowerShell.
    WindowsSpeech,
    /// A user-configured command in Settings that reads spoken text from standard input.
    Custom,
}

/// An engine found on PATH, with the launcher that runs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub engine: TtsEngine,
    pub program: PathBuf,
}

impl TtsEngine {
    /// The built-in engines looked for on PATH, in order of preference for this platform.
    #[cfg(target_os = "macos")]
    pub const KNOWN: &'static [Self] = &[Self::Candle, Self::Say, Self::EspeakNg, Self::Espeak];

    /// The built-in engines looked for on PATH, in order of preference for this platform.
    #[cfg(windows)]
    pub const KNOWN: &'static [Self] = &[
        Self::Candle,
        Self::WindowsSpeech,
        Self::EspeakNg,
        Self::Espeak,
    ];

    /// The built-in engines looked for on PATH, in order of preference for this platform.
    #[cfg(not(any(target_os = "macos", windows)))]
    pub const KNOWN: &'static [Self] = &[Self::Candle, Self::SpdSay, Self::EspeakNg, Self::Espeak];

    /// Returns the name shown in Settings and Doctor.
    pub fn name(self) -> &'static str {
        match self {
            Self::Candle => "Built-in Candle Kokoro (sandboxed)",
            Self::SpdSay => "Speech Dispatcher (spd-say)",
            Self::EspeakNg => "eSpeak NG",
            Self::Espeak => "eSpeak",
            Self::Say => "macOS Say",
            Self::WindowsSpeech => "Windows Speech",
            Self::Custom => "Custom command",
        }
    }

    /// Returns the launcher names checked on PATH for this engine.
    #[cfg(not(target_arch = "wasm32"))]
    fn launchers(self) -> &'static [&'static str] {
        match self {
            Self::Candle => &["edualc-speech"],
            Self::SpdSay => &["spd-say"],
            Self::EspeakNg => &["espeak-ng"],
            Self::Espeak => &["espeak"],
            Self::Say => &["say"],
            Self::WindowsSpeech => &["powershell", "pwsh"],
            Self::Custom => &[],
        }
    }

    /// Returns the launcher program for this engine found in `path`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn program_on(self, path: &std::ffi::OsStr) -> Option<PathBuf> {
        if self == Self::Candle {
            return find_speech_helper(path);
        }
        self.launchers()
            .iter()
            .find_map(|&name| crate::on_path::find_in(path, std::ffi::OsStr::new(name)))
    }

    /// Returns the built-in engines found in `path`, in [`Self::KNOWN`]'s order.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn found_on(path: &std::ffi::OsStr) -> Vec<Found> {
        Self::KNOWN
            .iter()
            .filter_map(|&engine| {
                engine
                    .program_on(path)
                    .map(|program| Found { engine, program })
            })
            .collect()
    }

    /// Returns the built-in engines found on the process's `PATH`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn found_on_path() -> Vec<Found> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        Self::found_on(&path)
    }
}

/// Finds `edualc-speech` beside this executable (preferring a sibling release build during
/// development) or on `path`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn find_speech_helper(path: &std::ffi::OsStr) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "edualc-speech.exe"
    } else {
        "edualc-speech"
    };
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        // When running `target/debug/edualc`, prefer `target/release/edualc-speech` if built.
        if dir.file_name() == Some(std::ffi::OsStr::new("debug"))
            && let Some(target_dir) = dir.parent()
        {
            let release = target_dir.join("release").join(exe_name);
            if release.is_file() {
                return Some(release);
            }
        }
        let sibling = dir.join(exe_name);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    crate::on_path::find_in(path, std::ffi::OsStr::new("edualc-speech"))
}

/// Strips fenced code blocks and Markdown syntax from `markdown`, returning prose suitable for
/// speech.
pub fn spoken_text(markdown: &str) -> String {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut fence: Option<(char, usize)> = None;

    for raw_line in markdown.lines() {
        let trimmed = raw_line.trim();
        if let Some((fence_char, fence_len)) = fence {
            if is_closing_fence(trimmed, fence_char, fence_len) {
                fence = None;
            }
            continue;
        }
        if let Some(opened) = opening_fence(trimmed) {
            flush_paragraph(&mut paragraphs, &mut current);
            fence = Some(opened);
            continue;
        }
        if trimmed.is_empty() || is_thematic_break(trimmed) {
            flush_paragraph(&mut paragraphs, &mut current);
            continue;
        }

        let stripped = strip_block_prefix(trimmed);
        let cleaned = strip_inline(stripped);
        let collapsed = collapse_spaces(&cleaned);
        if collapsed.is_empty() {
            continue;
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(&collapsed);
    }

    flush_paragraph(&mut paragraphs, &mut current);
    paragraphs.join("\n\n")
}

fn flush_paragraph(paragraphs: &mut Vec<String>, current: &mut String) {
    if !current.is_empty() {
        paragraphs.push(std::mem::take(current));
    }
}

fn opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&ch| ch == first).count();
    if count >= 3 {
        Some((first, count))
    } else {
        None
    }
}

fn is_closing_fence(trimmed: &str, fence_char: char, fence_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&ch| ch == fence_char).count();
    count >= fence_len && trimmed.chars().skip(count).all(char::is_whitespace)
}

fn is_thematic_break(trimmed: &str) -> bool {
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            continue;
        }
        if matches!(ch, '-' | '*' | '_') {
            match marker {
                None => {
                    marker = Some(ch);
                    count = 1;
                }
                Some(prev) if prev == ch => count += 1,
                Some(_) => return false,
            }
        } else {
            return false;
        }
    }
    count >= 3
}

/// Strips leading Markdown block markers (headings, blockquotes, list bullets, ordered numbers).
fn strip_block_prefix(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix('>') {
            line = rest;
            continue;
        }
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if hashes > 0 && hashes <= 6 {
            let after = trimmed.get(hashes..).unwrap_or("");
            if after.is_empty() || after.starts_with(' ') || after.starts_with('\t') {
                line = after.trim_start().trim_end_matches('#').trim_end();
                continue;
            }
        }
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
        {
            // Also strip task-list checkboxes like `[x] ` or `[ ] `.
            let rest = rest
                .strip_prefix("[x] ")
                .or_else(|| rest.strip_prefix("[X] "))
                .or_else(|| rest.strip_prefix("[ ] "))
                .unwrap_or(rest);
            line = rest;
            continue;
        }
        let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            let after = trimmed.get(digits..).unwrap_or("");
            if let Some(rest) = after
                .strip_prefix(". ")
                .or_else(|| after.strip_prefix(") "))
            {
                line = rest;
                continue;
            }
        }
        return trimmed;
    }
}

/// Strips inline Markdown syntax: images, links, inline code ticks, emphasis, and strikethrough.
fn strip_inline(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < len {
        let Some(&ch) = chars.get(i) else {
            break;
        };

        // Escaped punctuation: `\*` -> `*`.
        if ch == '\\'
            && let Some(&next) = chars.get(i + 1)
            && next.is_ascii_punctuation()
        {
            out.push(next);
            i += 2;
            continue;
        }

        // Inline code: `` `code` `` -> `code`.
        if ch == '`' {
            let tick_count = count_char(&chars, i, '`');
            if let Some(close) = find_closing_ticks(&chars, i + tick_count, tick_count) {
                let inner: String = chars
                    .get(i + tick_count..close)
                    .unwrap_or(&[])
                    .iter()
                    .collect();
                out.push_str(inner.trim());
                i = close + tick_count;
                continue;
            }
        }

        // Image `![alt](url)` or link `[label](url)`.
        if (ch == '!' && chars.get(i + 1) == Some(&'[')) || ch == '[' {
            let label_start = if ch == '!' { i + 2 } else { i + 1 };
            if let Some((label_end, next_i)) = parse_link(&chars, label_start) {
                let label: String = chars
                    .get(label_start..label_end)
                    .unwrap_or(&[])
                    .iter()
                    .collect();
                out.push_str(&strip_inline(&label));
                i = next_i;
                continue;
            }
        }

        // Strikethrough `~~`.
        if ch == '~' && chars.get(i + 1) == Some(&'~') {
            i += 2;
            continue;
        }

        // Strong / emphasis `*` or `_`. Keep `_` inside words (`snake_case`).
        if ch == '*' {
            i += 1;
            continue;
        }
        if ch == '_' {
            let prev_word = i
                .checked_sub(1)
                .and_then(|p| chars.get(p))
                .is_some_and(|c| c.is_alphanumeric());
            let next_word = chars.get(i + 1).is_some_and(|c| c.is_alphanumeric());
            if prev_word && next_word {
                out.push('_');
            }
            i += 1;
            continue;
        }

        out.push(ch);
        i += 1;
    }

    out
}

fn count_char(chars: &[char], start: usize, target: char) -> usize {
    chars
        .get(start..)
        .unwrap_or(&[])
        .iter()
        .take_while(|&&c| c == target)
        .count()
}

fn find_closing_ticks(chars: &[char], mut i: usize, tick_count: usize) -> Option<usize> {
    while i < chars.len() {
        if chars.get(i) == Some(&'`') {
            let run = count_char(chars, i, '`');
            if run == tick_count {
                return Some(i);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

/// Parses `[label](url)` starting right after `[`, returning `(label_end, index_after_close_paren)`.
fn parse_link(chars: &[char], label_start: usize) -> Option<(usize, usize)> {
    let mut i = label_start;
    let mut bracket_depth = 1usize;
    while i < chars.len() {
        match chars.get(i)? {
            '[' => bracket_depth += 1,
            ']' => {
                bracket_depth -= 1;
                if bracket_depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if bracket_depth != 0 {
        return None;
    }
    let label_end = i;
    if chars.get(label_end + 1) != Some(&'(') {
        return None;
    }
    let mut j = label_end + 2;
    let mut paren_depth = 1usize;
    while j < chars.len() {
        match chars.get(j)? {
            '(' => paren_depth += 1,
            ')' => {
                paren_depth -= 1;
                if paren_depth == 0 {
                    return Some((label_end, j + 1));
                }
            }
            _ => {}
        }
        j += 1;
    }
    None
}

fn collapse_spaces(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_space = true;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_fenced_code_blocks_and_keeps_prose() {
        let md = "Here is the fix:\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\nIt compiles now.";
        assert_eq!(spoken_text(md), "Here is the fix:\n\nIt compiles now.");
    }

    #[test]
    fn code_only_message_becomes_empty() {
        let md = "```sh\ncargo test\n```";
        assert_eq!(spoken_text(md), "");
    }

    #[test]
    fn strips_markdown_headings_lists_links_and_emphasis() {
        let md = "## Summary\n\n- Check [the docs](https://example.com) for **details**.\n- Keep `snake_case` and `foo_bar` intact.\n> A *quoted* _note_ with ~~old~~ text.";
        assert_eq!(
            spoken_text(md),
            "Summary\n\nCheck the docs for details. Keep snake_case and foo_bar intact. A quoted note with old text."
        );
    }

    #[test]
    fn keeps_underscores_inside_identifiers() {
        let md = "Call `my_func_name` or my_other_var directly.";
        assert_eq!(
            spoken_text(md),
            "Call my_func_name or my_other_var directly."
        );
    }

    #[test]
    fn strips_images_to_alt_text() {
        let md = "See ![architecture diagram](https://example.com/a.png) and ![](empty.png).";
        assert_eq!(spoken_text(md), "See architecture diagram and .");
    }

    #[test]
    fn handles_unclosed_code_fence() {
        let md = "Before\n```python\nprint(1)";
        assert_eq!(spoken_text(md), "Before");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn finds_tts_engines_on_path() {
        let folder = std::env::temp_dir().join(format!("edualc-tts-found-{}", std::process::id()));
        if folder.exists() {
            std::fs::remove_dir_all(&folder).expect("stale temp folder");
        }
        std::fs::create_dir_all(&folder).expect("temp folder");

        #[cfg(target_os = "macos")]
        let (file, expected) = ("say", TtsEngine::Say);
        #[cfg(windows)]
        let (file, expected) = ("espeak-ng.exe", TtsEngine::EspeakNg);
        #[cfg(not(any(target_os = "macos", windows)))]
        let (file, expected) = ("espeak-ng", TtsEngine::EspeakNg);

        let bin = folder.join(file);
        std::fs::write(&bin, b"").expect("launcher");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
                .expect("executable");
        }
        let path = std::env::join_paths([&folder]).expect("PATH");
        let found = TtsEngine::found_on(&path);
        assert_eq!(
            found,
            vec![Found {
                engine: expected,
                program: bin,
            }]
        );
        std::fs::remove_dir_all(&folder).expect("cleaned up");
    }
}
