//! Sandboxed Whisper speech-to-text via Candle (supports Japanese, English, and auto-detect).

use std::io::Write as _;
use std::path::{Path, PathBuf};

use candle_core::{Device, IndexOp as _, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::whisper::{self, Config, audio};
use tokenizers::Tokenizer;

use crate::confine;

const MAX_TOKENS: usize = 224;
const MAX_LANG_BYTES: usize = 64;
const MAX_PROMPT_BYTES: usize = 8 * 1024;
const MAX_WAV_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub(crate) enum WavProblem {
    #[error("missing RIFF/WAVE header")]
    MissingHeader,
    #[error("truncated chunk header")]
    TruncatedChunk,
    #[error("truncated fmt chunk")]
    TruncatedFmt,
    #[error("only uncompressed PCM WAV (format tag 1) is supported")]
    UnsupportedFormat,
    #[error("only 16-bit PCM WAV is supported")]
    UnsupportedBitDepth,
    #[error("only 16 kHz and 48 kHz recordings are supported, not {0} Hz")]
    UnsupportedRate(u32),
    #[error("the fmt chunk names no channels")]
    NoChannels,
    #[error("missing fmt chunk")]
    MissingFmt,
    #[error("missing data chunk")]
    MissingData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SampleRate {
    Khz16,
    Khz48,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WavFormat {
    channels: u16,
    rate: SampleRate,
}

impl WavFormat {
    /// Reads a `fmt ` chunk's body.
    fn read(chunk: &[u8]) -> Result<Self, WavProblem> {
        let u16_at = |at: usize| {
            chunk
                .get(at..at + 2)
                .and_then(|field| field.try_into().ok())
                .map(u16::from_le_bytes)
                .ok_or(WavProblem::TruncatedFmt)
        };
        let rate_bytes: [u8; 4] = chunk
            .get(4..8)
            .and_then(|field| field.try_into().ok())
            .ok_or(WavProblem::TruncatedFmt)?;
        if u16_at(0)? != 1 {
            return Err(WavProblem::UnsupportedFormat);
        }
        if u16_at(14)? != 16 {
            return Err(WavProblem::UnsupportedBitDepth);
        }
        let channels = u16_at(2)?;
        if channels == 0 {
            return Err(WavProblem::NoChannels);
        }
        let rate = match u32::from_le_bytes(rate_bytes) {
            16_000 => SampleRate::Khz16,
            48_000 => SampleRate::Khz48,
            other => return Err(WavProblem::UnsupportedRate(other)),
        };
        Ok(Self { channels, rate })
    }
}

/// Returns a WAV's format and its sample bytes, whichever chunk comes first.
fn wav_parts(bytes: &[u8]) -> Result<(WavFormat, &[u8]), WavProblem> {
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err(WavProblem::MissingHeader);
    }
    let mut format = None;
    let mut data = None;
    let mut rest = bytes.get(12..).ok_or(WavProblem::MissingHeader)?;
    while !rest.is_empty() {
        let (header, after_header) = rest.split_at_checked(8).ok_or(WavProblem::TruncatedChunk)?;
        let (id, len_bytes) = header.split_at(4);
        let len = len_bytes
            .try_into()
            .ok()
            .map(u32::from_le_bytes)
            .and_then(|len| usize::try_from(len).ok())
            .ok_or(WavProblem::TruncatedChunk)?;
        let (chunk, after_chunk) = match after_header.split_at_checked(len) {
            Some(parts) => parts,
            // Recorders that write as they go may leave the data length larger than what
            // follows; we take the samples there are.
            None if id == b"data" => (after_header, &[][..]),
            None => return Err(WavProblem::TruncatedChunk),
        };
        match id {
            b"fmt " => format = Some(WavFormat::read(chunk)?),
            b"data" => data = Some(chunk),
            _ => {}
        }
        // RIFF pads a chunk of odd length with one byte, which a file's last chunk may lack.
        rest = after_chunk.get(len % 2..).unwrap_or(&[]);
    }
    Ok((
        format.ok_or(WavProblem::MissingFmt)?,
        data.ok_or(WavProblem::MissingData)?,
    ))
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error(
        "Whisper weights not found at {0}; download them in Settings → Speech or pick a local engine"
    )]
    MissingModel(PathBuf),
    #[error("couldn't read WAV audio {path}: {source}")]
    ReadAudio {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid 16-bit PCM WAV file: {0}")]
    InvalidWav(#[from] WavProblem),
    #[error("invalid Whisper config: num_mel_bins={0}")]
    InvalidMelBins(usize),
    #[error("IPC frame exceeded maximum size ({len} > {max} bytes)")]
    FrameTooLarge { len: usize, max: usize },
    #[error("couldn't confine speech process: {0}")]
    Confine(#[from] confine::Error),
    #[error("couldn't read model file {path}: {source}")]
    ReadModel {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("couldn't parse Whisper config.json: {0}")]
    Config(#[from] serde_json::Error),
    #[error("couldn't load Whisper tokenizer: {0}")]
    Tokenizer(String),
    #[error("Candle inference failed: {0}")]
    Candle(#[from] candle_core::Error),
    #[error("couldn't read/write stream: {0}")]
    Stream(#[source] std::io::Error),
}

/// Transcribes the WAV at `audio_path` with the Whisper weights in `model_dir` and prints the
/// transcript to stdout.
pub(crate) fn run(
    model_dir: &Path,
    audio_path: &Path,
    lang: Option<&str>,
    prompt: Option<&str>,
) -> Result<(), Error> {
    if !model_dir.is_dir() {
        return Err(Error::MissingModel(model_dir.to_path_buf()));
    }

    let wav_bytes = std::fs::read(audio_path).map_err(|source| Error::ReadAudio {
        path: audio_path.to_path_buf(),
        source,
    })?;
    // We parse the recording only once confined, as the warm worker does.
    confine::confine_to_model_dir(model_dir)?;
    let pcm = decode_wav_f32(&wav_bytes)?;
    if pcm.is_empty() {
        return Ok(());
    }

    let config_path = model_dir.join("config.json");
    let config_bytes = std::fs::read(&config_path).map_err(|source| Error::ReadModel {
        path: config_path,
        source,
    })?;
    let config: Config = serde_json::from_slice(&config_bytes)?;
    if config.num_mel_bins == 0 || config.num_mel_bins > 256 {
        return Err(Error::InvalidMelBins(config.num_mel_bins));
    }

    let tokenizer_path = model_dir.join("tokenizer.json");
    let tokenizer = Tokenizer::from_file(&tokenizer_path)
        .map_err(|error| Error::Tokenizer(error.to_string()))?;

    let weights_path = model_dir.join("model.safetensors");
    let weights_bytes = std::fs::read(&weights_path).map_err(|source| Error::ReadModel {
        path: weights_path,
        source,
    })?;

    let device = Device::Cpu;
    let vb = VarBuilder::from_buffered_safetensors(weights_bytes, whisper::DTYPE, &device)?;
    let mut model = whisper::model::Whisper::load(&vb, config.clone())?;

    let mel_filters = mel_filterbank(config.num_mel_bins);
    let mel = audio::pcm_to_mel(&config, &pcm, &mel_filters);
    let mel_len = mel.len();
    let frames = mel_len / config.num_mel_bins;
    let mel_tensor = Tensor::from_vec(mel, (1, config.num_mel_bins, frames), &device)?;

    let transcript = decode_greedy(&mut model, &tokenizer, &mel_tensor, lang, prompt, &device)?;
    println!("{}", transcript.trim());
    Ok(())
}

/// Keeps Whisper warm inside the sandbox, reading
/// `[u32 lang_len][lang][u32 prompt_len][prompt][u32 wav_len][wav]` frames on stdin and writing
/// `[u32 text_len][utf8 text]` frames on stdout.
pub(crate) fn serve(model_dir: &Path) -> Result<(), Error> {
    if !model_dir.is_dir() {
        return Err(Error::MissingModel(model_dir.to_path_buf()));
    }

    confine::confine_to_model_dir(model_dir)?;

    let config_path = model_dir.join("config.json");
    let config_bytes = std::fs::read(&config_path).map_err(|source| Error::ReadModel {
        path: config_path,
        source,
    })?;
    let config: Config = serde_json::from_slice(&config_bytes)?;
    if config.num_mel_bins == 0 || config.num_mel_bins > 256 {
        return Err(Error::InvalidMelBins(config.num_mel_bins));
    }

    let tokenizer_path = model_dir.join("tokenizer.json");
    let tokenizer = Tokenizer::from_file(&tokenizer_path)
        .map_err(|error| Error::Tokenizer(error.to_string()))?;

    let weights_path = model_dir.join("model.safetensors");
    let weights_bytes = std::fs::read(&weights_path).map_err(|source| Error::ReadModel {
        path: weights_path,
        source,
    })?;

    let device = Device::Cpu;
    let vb = VarBuilder::from_buffered_safetensors(weights_bytes, whisper::DTYPE, &device)?;
    let mut model = whisper::model::Whisper::load(&vb, config.clone())?;
    let mel_filters = mel_filterbank(config.num_mel_bins);

    let mut stdin = std::io::stdin().lock();
    let mut stdout = std::io::stdout().lock();

    while let Some(lang_bytes) = read_frame(&mut stdin, MAX_LANG_BYTES)? {
        let Some(prompt_bytes) = read_frame(&mut stdin, MAX_PROMPT_BYTES)? else {
            break;
        };
        let Some(wav_bytes) = read_frame(&mut stdin, MAX_WAV_BYTES)? else {
            break;
        };
        let lang_str = String::from_utf8_lossy(&lang_bytes);
        let lang = (!lang_str.is_empty()).then_some(lang_str.as_ref());
        let prompt_str = String::from_utf8_lossy(&prompt_bytes);
        let prompt = (!prompt_str.is_empty()).then_some(prompt_str.as_ref());

        let text = match decode_wav_f32(&wav_bytes) {
            Ok(pcm) if !pcm.is_empty() => {
                let mel = audio::pcm_to_mel(&config, &pcm, &mel_filters);
                let frames = mel.len() / config.num_mel_bins;
                let mel_tensor = Tensor::from_vec(mel, (1, config.num_mel_bins, frames), &device)?;
                decode_greedy(&mut model, &tokenizer, &mel_tensor, lang, prompt, &device)?
                    .trim()
                    .to_owned()
            }
            Ok(_) => String::new(),
            Err(error) => return Err(error),
        };
        let bytes = text.as_bytes();
        let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        stdout
            .write_all(&len.to_le_bytes())
            .map_err(Error::Stream)?;
        stdout.write_all(bytes).map_err(Error::Stream)?;
        stdout.flush().map_err(Error::Stream)?;
    }

    Ok(())
}

fn read_frame(reader: &mut impl std::io::Read, max_bytes: usize) -> Result<Option<Vec<u8>>, Error> {
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(Error::Stream(error)),
    }
    let len = usize::try_from(u32::from_le_bytes(header)).unwrap_or(usize::MAX);
    if len > max_bytes {
        return Err(Error::FrameTooLarge {
            len,
            max: max_bytes,
        });
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).map_err(Error::Stream)?;
    Ok(Some(buf))
}

struct SpecialTokens {
    sot: u32,
    transcribe: u32,
    no_timestamps: u32,
    eot: u32,
    lang: Option<u32>,
}

fn decode_greedy(
    model: &mut whisper::model::Whisper,
    tokenizer: &Tokenizer,
    mel: &Tensor,
    lang: Option<&str>,
    prompt: Option<&str>,
    device: &Device,
) -> Result<String, Error> {
    let (_, _, content_frames) = mel.dims3()?;
    if content_frames == 0 {
        return Ok(String::new());
    }

    let mut special = SpecialTokens {
        sot: token_id(tokenizer, whisper::SOT_TOKEN)?,
        transcribe: token_id(tokenizer, whisper::TRANSCRIBE_TOKEN)?,
        no_timestamps: token_id(tokenizer, whisper::NO_TIMESTAMPS_TOKEN)?,
        eot: token_id(tokenizer, whisper::EOT_TOKEN)?,
        lang: lang.and_then(|code| token_id(tokenizer, &format!("<|{code}|>")).ok()),
    };
    let mut chunks = Vec::new();
    let mut seek = 0usize;
    while seek < content_frames {
        let chunk_frames = (content_frames - seek).min(whisper::N_FRAMES);
        let mel_chunk = mel.narrow(2, seek, chunk_frames)?;
        let audio_features = model.encoder.forward(&mel_chunk, true)?;
        if special.lang.is_none() {
            // Detect language acoustically from [SOT] on the first chunk before prepending any prompt.
            special.lang =
                detect_language_token(model, tokenizer, &audio_features, special.sot, device)?;
        }
        let text = decode_window(model, tokenizer, &audio_features, &special, prompt, device)?;
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            chunks.push(trimmed.to_owned());
        }
        seek += chunk_frames;
    }

    Ok(chunks.join(" "))
}

fn decode_window(
    model: &mut whisper::model::Whisper,
    tokenizer: &Tokenizer,
    audio_features: &Tensor,
    special: &SpecialTokens,
    prompt: Option<&str>,
    device: &Device,
) -> Result<String, Error> {
    const MAX_PROMPT_TOKENS: usize = 200;

    let sot = special.sot;
    let transcribe = special.transcribe;
    let no_timestamps = special.no_timestamps;
    let eot = special.eot;
    let lang_token = special.lang;

    let mut tokens: Vec<u32> = Vec::new();
    if let Some(prompt_text) = prompt.map(str::trim).filter(|text| !text.is_empty())
        && let Some(prev_token) = tokenizer.token_to_id("<|startofprev|>")
        && let Ok(encoded) = tokenizer.encode(prompt_text, false)
    {
        let ids = encoded.get_ids();
        let start = ids.len().saturating_sub(MAX_PROMPT_TOKENS);
        if let Some(tail) = ids.get(start..)
            && !tail.is_empty()
        {
            tokens.push(prev_token);
            tokens.extend_from_slice(tail);
        }
    }
    tokens.push(sot);
    if let Some(lang_id) = lang_token {
        tokens.push(lang_id);
    }
    tokens.push(transcribe);
    tokens.push(no_timestamps);

    let mut output_tokens: Vec<u32> = Vec::new();
    let mut repeat_run = 0usize;
    let mut last_token: Option<u32> = None;
    for step in 0..MAX_TOKENS {
        let input = Tensor::new(tokens.as_slice(), device)?.unsqueeze(0)?;
        let ys = model.decoder.forward(&input, audio_features, step == 0)?;
        let (_, seq_len, _) = ys.dims3()?;
        let logits = model
            .decoder
            .final_linear(&ys.i((..1, seq_len - 1..))?)?
            .i(0)?
            .i(0)?;
        let next_token = logits.argmax(0)?.to_scalar::<u32>()?;
        if next_token == eot {
            break;
        }
        if last_token == Some(next_token) {
            repeat_run += 1;
            if repeat_run >= 6 {
                // Break out of greedy repetition loops instead of emitting 224 repeated tokens.
                output_tokens.truncate(output_tokens.len().saturating_sub(repeat_run));
                break;
            }
        } else {
            last_token = Some(next_token);
            repeat_run = 0;
        }
        tokens.push(next_token);
        output_tokens.push(next_token);
    }

    tokenizer
        .decode(&output_tokens, true)
        .map_err(|error| Error::Tokenizer(error.to_string()))
}

/// Runs a single `[SOT]` decoder step to pick the most likely Whisper language token when
/// auto-detect is selected.
fn detect_language_token(
    model: &mut whisper::model::Whisper,
    tokenizer: &Tokenizer,
    audio_features: &Tensor,
    sot: u32,
    device: &Device,
) -> Result<Option<u32>, Error> {
    const LANGUAGES: &[&str] = &[
        "en", "ja", "de", "fr", "es", "zh", "ko", "it", "pt", "ru", "nl", "pl", "uk", "sv", "tr",
        "vi", "th", "ar", "hi",
    ];
    let input = Tensor::new(&[sot], device)?.unsqueeze(0)?;
    let ys = model.decoder.forward(&input, audio_features, true)?;
    let logits = model.decoder.final_linear(&ys)?.i(0)?.i(0)?;
    let scores = logits.to_vec1::<f32>()?;
    let best = LANGUAGES
        .iter()
        .filter_map(|code| {
            let id = tokenizer.token_to_id(&format!("<|{code}|>"))?;
            let score = *scores.get(usize::try_from(id).ok()?)?;
            Some((id, score))
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(id, _)| id);
    Ok(best)
}

fn token_id(tokenizer: &Tokenizer, token: &str) -> Result<u32, Error> {
    tokenizer
        .token_to_id(token)
        .ok_or_else(|| Error::Tokenizer(format!("missing token {token}")))
}

/// Decodes a 16-bit PCM WAV file into 16 kHz mono `f32` samples in `[-1.0, 1.0]`, applying the
/// appropriate stereo/mono 48 kHz or 16 kHz speech front-end before Whisper.
fn decode_wav_f32(bytes: &[u8]) -> Result<Vec<f32>, Error> {
    let (WavFormat { channels, rate }, data) = wav_parts(bytes)?;
    let frame_bytes = usize::from(channels) * 2;
    let frame_count = data.len() / frame_bytes;

    if rate == SampleRate::Khz48 && channels == 2 {
        let mut left = Vec::with_capacity(frame_count);
        let mut right = Vec::with_capacity(frame_count);
        for frame in data.as_chunks::<4>().0 {
            let l = f32::from(i16::from_le_bytes([frame[0], frame[1]])) / 32768.0;
            let r = f32::from(i16::from_le_bytes([frame[2], frame[3]])) / 32768.0;
            left.push(l);
            right.push(r);
        }
        return Ok(crate::audio_prep::clean_stereo_48k_for_stt(
            &mut left, &mut right,
        ));
    }

    let mut samples = Vec::with_capacity(frame_count);
    for frame in data.chunks_exact(frame_bytes) {
        let mut sum = 0.0f32;
        for &pair in frame.as_chunks::<2>().0 {
            sum += f32::from(i16::from_le_bytes(pair)) / 32768.0;
        }
        samples.push(sum / f32::from(channels));
    }
    if rate == SampleRate::Khz48 {
        return Ok(crate::audio_prep::clean_mono_48k_for_stt(&mut samples));
    }
    crate::audio_prep::clean_for_stt(&mut samples);
    Ok(samples)
}

/// Computes Slaney-normalized Whisper mel filterbank (`n_mels x (N_FFT/2 + 1)`) in pure Rust.
fn mel_filterbank(n_mels: usize) -> Vec<f32> {
    let n_freqs = whisper::N_FFT / 2 + 1;
    let sample_rate = 16_000.0f32;
    let f_min = 0.0f32;
    let f_max = sample_rate / 2.0;

    let hz_to_mel = |hz: f32| -> f32 {
        let f_sp = 200.0 / 3.0;
        let min_log_hz = 1000.0;
        let min_log_mel = min_log_hz / f_sp;
        let logstep = (6.4f32).ln() / 27.0;
        if hz >= min_log_hz {
            min_log_mel + (hz / min_log_hz).ln() / logstep
        } else {
            hz / f_sp
        }
    };
    let mel_to_hz = |mel: f32| -> f32 {
        let f_sp = 200.0 / 3.0;
        let min_log_hz = 1000.0;
        let min_log_mel = min_log_hz / f_sp;
        let logstep = (6.4f32).ln() / 27.0;
        if mel >= min_log_mel {
            min_log_hz * (logstep * (mel - min_log_mel)).exp()
        } else {
            mel * f_sp
        }
    };

    let mel_min = hz_to_mel(f_min);
    let mel_max = hz_to_mel(f_max);
    let denom = u16::try_from(n_mels + 1).map_or(1.0, f32::from);
    let mut mel_pts = Vec::with_capacity(n_mels + 2);
    for i in 0..=n_mels + 1 {
        let frac = u16::try_from(i).map_or(0.0, f32::from) / denom;
        mel_pts.push(mel_to_hz(mel_min + frac * (mel_max - mel_min)));
    }

    let n_fft = u16::try_from(whisper::N_FFT).map_or(400.0, f32::from);
    let mut weights = vec![0.0f32; n_mels * n_freqs];
    for m in 0..n_mels {
        let left = *mel_pts.get(m).unwrap_or(&0.0);
        let center = *mel_pts.get(m + 1).unwrap_or(&0.0);
        let right = *mel_pts.get(m + 2).unwrap_or(&0.0);
        let enorm = 2.0 / (right - left).max(1e-12);
        for k in 0..n_freqs {
            let freq = u16::try_from(k).map_or(0.0, f32::from) * (sample_rate / n_fft);
            let lower = (freq - left) / (center - left).max(1e-12);
            let upper = (right - freq) / (right - center).max(1e-12);
            let val = lower.min(upper).max(0.0) * enorm;
            if let Some(slot) = weights.get_mut(m * n_freqs + k) {
                *slot = val;
            }
        }
    }
    weights
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(channels: u16, rate_hz: u32, bits: u16) -> (&'static [u8; 4], Vec<u8>) {
        let block_align = channels * bits / 8;
        let mut body = Vec::new();
        body.extend_from_slice(&1u16.to_le_bytes());
        body.extend_from_slice(&channels.to_le_bytes());
        body.extend_from_slice(&rate_hz.to_le_bytes());
        body.extend_from_slice(&(rate_hz * u32::from(block_align)).to_le_bytes());
        body.extend_from_slice(&block_align.to_le_bytes());
        body.extend_from_slice(&bits.to_le_bytes());
        (b"fmt ", body)
    }

    fn samples(count: u16) -> (&'static [u8; 4], Vec<u8>) {
        (b"data", (0..count).flat_map(u16::to_le_bytes).collect())
    }

    fn riff(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut body = b"WAVE".to_vec();
        for (id, chunk) in chunks {
            body.extend_from_slice(*id);
            body.extend_from_slice(&u32::try_from(chunk.len()).unwrap().to_le_bytes());
            body.extend_from_slice(chunk);
            if chunk.len() % 2 == 1 {
                body.push(0);
            }
        }
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
        wav.extend_from_slice(&body);
        wav
    }

    #[test]
    fn the_format_may_follow_the_samples() {
        let ahead = riff(&[fmt(1, 16_000, 16), (b"LIST", vec![7; 3]), samples(8)]);
        let behind = riff(&[samples(8), fmt(1, 16_000, 16)]);

        let (format, data) = wav_parts(&ahead).unwrap();
        assert_eq!(
            format,
            WavFormat {
                channels: 1,
                rate: SampleRate::Khz16
            }
        );
        assert_eq!(data.len(), 16);
        assert_eq!(wav_parts(&behind).unwrap(), (format, data));
    }

    #[test]
    fn samples_without_a_format_are_refused() {
        let wav = riff(&[samples(8)]);

        assert!(matches!(wav_parts(&wav), Err(WavProblem::MissingFmt)));
    }

    #[test]
    fn only_16_and_48_khz_are_taken() {
        let cd = riff(&[fmt(2, 44_100, 16), samples(8)]);
        let laptop = riff(&[fmt(2, 48_000, 16), samples(8)]);

        assert!(matches!(
            wav_parts(&cd),
            Err(WavProblem::UnsupportedRate(44_100))
        ));
        assert_eq!(wav_parts(&laptop).unwrap().0.rate, SampleRate::Khz48);
    }

    #[test]
    fn a_format_without_channels_is_refused() {
        let wav = riff(&[fmt(0, 16_000, 16), samples(8)]);

        assert!(matches!(wav_parts(&wav), Err(WavProblem::NoChannels)));
    }

    #[test]
    fn only_the_samples_may_be_cut_short() {
        let mut short_samples = riff(&[fmt(1, 16_000, 16), samples(8)]);
        short_samples.truncate(short_samples.len() - 6);
        let mut short_list = riff(&[fmt(1, 16_000, 16), (b"LIST", vec![7; 10]), samples(8)]);
        let list_at = short_list.windows(4).position(|id| id == b"LIST").unwrap();
        short_list.truncate(list_at + 12);

        assert_eq!(wav_parts(&short_samples).unwrap().1.len(), 10);
        assert!(matches!(
            wav_parts(&short_list),
            Err(WavProblem::TruncatedChunk)
        ));
    }
}
