//! Sandboxed Kokoro-82M text-to-speech via Candle (pure-Rust Japanese and English phonemizer).

use std::io::{Read as _, Write as _};
use std::path::Path;

use any_tts::models::kokoro::KokoroModel;
use any_tts::traits::TtsModel as _;
use any_tts::{ModelType, SynthesisRequest, TtsConfig};

use crate::confine;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("couldn't read text from stdin: {0}")]
    ReadStdin(#[source] std::io::Error),
    #[error("Kokoro model folder not found at {0}; run `edualc-speech download` first")]
    MissingModel(std::path::PathBuf),
    #[error("couldn't confine speech process: {0}")]
    Confine(#[from] confine::Error),
    #[error("Kokoro synthesis failed: {0}")]
    Model(#[from] any_tts::TtsError),
    #[error("couldn't write audio to stdout: {0}")]
    WriteStdout(#[source] std::io::Error),
}

/// Reads text from stdin, confines to `model_dir`, synthesizes WAV audio with Kokoro-82M, and
/// writes the WAV bytes to stdout.
pub(crate) fn run(model_dir: &Path, lang: Option<&str>, voice: Option<&str>) -> Result<(), Error> {
    if !model_dir.is_dir() {
        return Err(Error::MissingModel(model_dir.to_path_buf()));
    }

    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(Error::ReadStdin)?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(());
    }

    confine::confine_to_model_dir(model_dir)?;

    let config =
        TtsConfig::new(ModelType::Kokoro).with_model_path(model_dir.to_string_lossy().into_owned());
    let model = KokoroModel::load(config)?;

    let effective_lang = lang.unwrap_or_else(|| detect_language(trimmed));
    let request = build_request(trimmed, effective_lang, voice);

    let audio = model.synthesize(&request)?;
    let wav = audio.get_wav();
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&wav).map_err(Error::WriteStdout)?;
    stdout.flush().map_err(Error::WriteStdout)?;
    Ok(())
}

/// Keeps Kokoro-82M warm inside the sandbox, streaming 24 kHz mono 16-bit PCM sentence by
/// sentence as `[u32 le len][pcm bytes]`, ending each utterance with a zero-length frame.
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

    while let Some(lang_bytes) = read_frame(&mut stdin)? {
        let Some(voice_bytes) = read_frame(&mut stdin)? else {
            break;
        };
        let Some(text_bytes) = read_frame(&mut stdin)? else {
            break;
        };
        let lang_str = String::from_utf8_lossy(&lang_bytes);
        let voice_str = String::from_utf8_lossy(&voice_bytes);
        let text = String::from_utf8_lossy(&text_bytes);
        let lang = (!lang_str.is_empty()).then_some(lang_str.as_ref());
        let voice = (!voice_str.is_empty()).then_some(voice_str.as_ref());
        let effective_lang = lang.unwrap_or_else(|| detect_language(&text));
        for sentence in split_sentences(&text) {
            let request = build_request(&sentence, effective_lang, voice);
            let audio = model.synthesize(&request)?;
            let wav = audio.get_wav();
            let pcm = wav.get(44..).unwrap_or(&[]);
            if let Ok(len) = u32::try_from(pcm.len())
                && len > 0
            {
                stdout
                    .write_all(&len.to_le_bytes())
                    .map_err(Error::WriteStdout)?;
                stdout.write_all(pcm).map_err(Error::WriteStdout)?;
                stdout.flush().map_err(Error::WriteStdout)?;
            }
        }
        stdout
            .write_all(&0u32.to_le_bytes())
            .map_err(Error::WriteStdout)?;
        stdout.flush().map_err(Error::WriteStdout)?;
    }

    Ok(())
}

fn read_frame(reader: &mut impl std::io::Read) -> Result<Option<Vec<u8>>, Error> {
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(Error::ReadStdin(error)),
    }
    let len = usize::try_from(u32::from_le_bytes(header)).unwrap_or(0);
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).map_err(Error::ReadStdin)?;
    Ok(Some(buf))
}

fn build_request(text: &str, lang: &str, voice: Option<&str>) -> SynthesisRequest {
    let mut request = SynthesisRequest::new(text).with_language(lang);
    let effective_voice = voice
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or(match lang {
            "ja" => Some("jf_alpha"),
            _ => Some("af_heart"),
        });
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

/// Picks Japanese if `text` contains Hiragana, Katakana, or CJK ideographs; otherwise English.
fn detect_language(text: &str) -> &'static str {
    let has_ja = text.chars().any(|ch| {
        matches!(
            ch as u32,
            0x3040..=0x309F | 0x30A0..=0x30FF | 0x4E00..=0x9FFF | 0x3400..=0x4DBF
        )
    });
    if has_ja { "ja" } else { "en" }
}
