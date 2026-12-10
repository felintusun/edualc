//! Sandboxed Kokoro-82M text-to-speech via Candle (pure-Rust Japanese and English phonemizer).

use std::io::{Read as _, Write as _};
use std::path::Path;

use any_tts::models::kokoro::KokoroModel;
use any_tts::traits::TtsModel as _;
use any_tts::{ModelType, SynthesisRequest, TtsConfig};

use crate::confine;

const MAX_LANG_BYTES: usize = 64;
const MAX_VOICE_BYTES: usize = 128;
const MAX_TEXT_BYTES: usize = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("couldn't read text from stdin: {0}")]
    ReadStdin(#[source] std::io::Error),
    #[error("IPC frame exceeded maximum size ({len} > {max} bytes)")]
    FrameTooLarge { len: usize, max: usize },
    #[error("invalid voice name {0:?}")]
    InvalidVoice(String),
    #[error("Kokoro-82M has no native voice for '{0}'")]
    UnsupportedLanguage(String),
    #[error(
        "Kokoro-82M weights not found at {0}; download them in Settings → Speech or pick a local engine"
    )]
    MissingModel(std::path::PathBuf),
    #[error("couldn't confine speech process: {0}")]
    Confine(#[from] confine::Error),
    #[error("Kokoro synthesis failed: {0}")]
    Model(#[from] any_tts::TtsError),
    #[error("couldn't write audio to stdout: {0}")]
    WriteStdout(#[source] std::io::Error),
}

/// Confines to `model_dir`, reads bounded text from stdin, synthesizes WAV audio with Kokoro-82M,
/// and writes the WAV bytes to stdout.
pub(crate) fn run(model_dir: &Path, lang: Option<&str>, voice: Option<&str>) -> Result<(), Error> {
    if !model_dir.is_dir() {
        return Err(Error::MissingModel(model_dir.to_path_buf()));
    }

    confine::confine_to_model_dir(model_dir)?;

    let mut text = String::new();
    std::io::stdin()
        .take(u64::try_from(MAX_TEXT_BYTES).unwrap_or(1024 * 1024))
        .read_to_string(&mut text)
        .map_err(Error::ReadStdin)?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(());
    }

    let safe_voice = match voice.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => Some(validate_voice(v)?),
        None => None,
    };
    let effective_lang = lang.unwrap_or_else(|| detect_language(trimmed));
    if safe_voice.is_none() && default_voice_for_lang(effective_lang).is_none() {
        return Err(Error::UnsupportedLanguage(effective_lang.to_owned()));
    }

    let config =
        TtsConfig::new(ModelType::Kokoro).with_model_path(model_dir.to_string_lossy().into_owned());
    let model = KokoroModel::load(config)?;

    let request = build_request(trimmed, effective_lang, safe_voice);

    let audio = model.synthesize(&request)?;
    let wav = audio.get_wav();
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&wav).map_err(Error::WriteStdout)?;
    stdout.flush().map_err(Error::WriteStdout)?;
    Ok(())
}

/// Sentinel frame length signalling `[u32::MAX][u32 err_len][utf8 error]` on `serve-tts` stdout
/// so recoverable synthesis errors surface to the window without crashing the warm worker.
const ERROR_FRAME_SENTINEL: u32 = u32::MAX;

/// Keeps Kokoro warm inside the sandbox, reading `[u32 lang_len][lang][u32 voice_len][voice]`
/// `[u32 text_len][text]` frames on stdin and streaming 24 kHz mono 16-bit LE PCM chunks per
/// sentence as `[u32 le len][pcm bytes]`, ending each utterance with a zero-length frame (or
/// `[u32::MAX][u32 err_len][utf8 error]` if synthesis produced no audio).
pub(crate) fn serve(model_dir: &Path) -> Result<(), Error> {
    if !model_dir.is_dir() {
        return Err(Error::MissingModel(model_dir.to_path_buf()));
    }

    confine::confine_to_model_dir(model_dir)?;

    let config =
        TtsConfig::new(ModelType::Kokoro).with_model_path(model_dir.to_string_lossy().into_owned());
    let model = KokoroModel::load(config)?;

    let mut stdin = std::io::stdin().lock();
    let mut stdout = std::io::stdout().lock();

    while let Some(lang_bytes) = read_frame(&mut stdin, MAX_LANG_BYTES)? {
        let Some(voice_bytes) = read_frame(&mut stdin, MAX_VOICE_BYTES)? else {
            break;
        };
        let Some(text_bytes) = read_frame(&mut stdin, MAX_TEXT_BYTES)? else {
            break;
        };
        let lang_str = String::from_utf8_lossy(&lang_bytes);
        let voice_str = String::from_utf8_lossy(&voice_bytes);
        let text = String::from_utf8_lossy(&text_bytes);
        let lang = (!lang_str.is_empty()).then_some(lang_str.as_ref());
        let raw_voice = voice_str.trim();
        let voice = if raw_voice.is_empty() {
            None
        } else {
            match validate_voice(raw_voice) {
                Ok(valid) => Some(valid),
                Err(error) => {
                    write_error_frame(&mut stdout, &error.to_string())?;
                    continue;
                }
            }
        };
        let effective_lang = lang.unwrap_or_else(|| detect_language(&text));
        if voice.is_none() && default_voice_for_lang(effective_lang).is_none() {
            let message = format!(
                "Kokoro-82M has no native voice for '{effective_lang}'. Switch to a system or custom TTS engine in Settings → Speech."
            );
            write_error_frame(&mut stdout, &message)?;
            continue;
        }
        let mut produced_audio = false;
        let mut last_error: Option<String> = None;

        for sentence in split_sentences(&text) {
            let request = build_request(&sentence, effective_lang, voice);
            match model.synthesize(&request) {
                Ok(audio) => {
                    let wav = audio.get_wav();
                    let pcm = wav.get(44..).unwrap_or(&[]);
                    if let Ok(len) = u32::try_from(pcm.len())
                        && len > 0
                        && len < ERROR_FRAME_SENTINEL
                    {
                        produced_audio = true;
                        stdout
                            .write_all(&len.to_le_bytes())
                            .map_err(Error::WriteStdout)?;
                        stdout.write_all(pcm).map_err(Error::WriteStdout)?;
                        stdout.flush().map_err(Error::WriteStdout)?;
                    }
                }
                Err(error) => {
                    let detail = error.to_string();
                    last_error = Some(if detail.contains("no speakable tokens") {
                        format!(
                            "No pronounceable tokens for speech language '{effective_lang}'. Switch Speech output language or use Auto-detect."
                        )
                    } else {
                        format!("Speech synthesis failed ({effective_lang}): {detail}")
                    });
                }
            }
        }

        if !produced_audio && let Some(message) = last_error {
            write_error_frame(&mut stdout, &message)?;
        } else {
            stdout
                .write_all(&0u32.to_le_bytes())
                .map_err(Error::WriteStdout)?;
            stdout.flush().map_err(Error::WriteStdout)?;
        }
    }

    Ok(())
}

fn write_error_frame(stdout: &mut impl std::io::Write, message: &str) -> Result<(), Error> {
    let bytes = message.as_bytes();
    let err_len = u32::try_from(bytes.len()).unwrap_or(u32::MAX - 1);
    stdout
        .write_all(&ERROR_FRAME_SENTINEL.to_le_bytes())
        .map_err(Error::WriteStdout)?;
    stdout
        .write_all(&err_len.to_le_bytes())
        .map_err(Error::WriteStdout)?;
    stdout.write_all(bytes).map_err(Error::WriteStdout)?;
    stdout.flush().map_err(Error::WriteStdout)?;
    Ok(())
}

/// Ensures `voice` is a plain identifier (`[A-Za-z0-9_]{1,64}`) so `any-tts` cannot traverse
/// outside `voices/`.
fn validate_voice(voice: &str) -> Result<&str, Error> {
    if !voice.is_empty()
        && voice.len() <= 64
        && voice
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        Ok(voice)
    } else {
        Err(Error::InvalidVoice(voice.to_owned()))
    }
}

fn read_frame(reader: &mut impl std::io::Read, max_bytes: usize) -> Result<Option<Vec<u8>>, Error> {
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(Error::ReadStdin(error)),
    }
    let len = usize::try_from(u32::from_le_bytes(header)).unwrap_or(usize::MAX);
    if len > max_bytes {
        return Err(Error::FrameTooLarge {
            len,
            max: max_bytes,
        });
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).map_err(Error::ReadStdin)?;
    Ok(Some(buf))
}

/// Returns Kokoro-82M's native default voice for `lang`, or `None` for languages Kokoro-82M was
/// not trained on (such as German, Korean, Arabic, or Turkish).
fn default_voice_for_lang(lang: &str) -> Option<&'static str> {
    match lang {
        "en" => Some("af_heart"),
        "ja" => Some("jf_alpha"),
        "pt" => Some("pf_dora"),
        "hi" => Some("hf_alpha"),
        "zh" => Some("zf_xiaobei"),
        "es" => Some("ef_dora"),
        "fr" => Some("ff_siwis"),
        "it" => Some("if_sara"),
        _ => None,
    }
}

fn build_request(text: &str, lang: &str, voice: Option<&str>) -> SynthesisRequest {
    let mut request = SynthesisRequest::new(text).with_language(lang);
    let effective_voice = voice
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or_else(|| default_voice_for_lang(lang))
        .or(Some("af_heart"));
    if let Some(selected) = effective_voice {
        request = request.with_voice(selected);
    }
    request
}

/// Splits `text` into short sentences so the first sentence starts playing immediately.
fn split_sentences(text: &str) -> Vec<String> {
    let mut sentences = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;

    while let Some(&ch) = chars.get(i) {
        if ch == '\n' {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                sentences.push(trimmed.to_owned());
            }
            current.clear();
            i += 1;
            continue;
        }
        current.push(ch);
        let is_cjk_end = matches!(ch, '。' | '！' | '？');
        let is_latin_end = matches!(ch, '.' | '!' | '?')
            && chars.get(i + 1).is_none_or(|next| next.is_whitespace());
        if is_cjk_end || is_latin_end {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                sentences.push(trimmed.to_owned());
            }
            current.clear();
        }
        i += 1;
    }

    let trimmed = current.trim();
    if !trimmed.is_empty() {
        sentences.push(trimmed.to_owned());
    }
    sentences
}

/// Picks Japanese if `text` contains Hiragana/Katakana, Chinese for Han-only CJK, Hindi for
/// Devanagari, otherwise English.
fn detect_language(text: &str) -> &'static str {
    let mut has_han = false;
    for ch in text.chars() {
        match ch as u32 {
            0x3040..=0x30FF => return "ja",
            0x0900..=0x097F => return "hi",
            0x4E00..=0x9FFF | 0x3400..=0x4DBF => has_han = true,
            _ => {}
        }
    }
    if has_han { "zh" } else { "en" }
}
