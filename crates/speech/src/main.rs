//! Confined local speech helper for edualc: Kokoro-82M TTS and Whisper STT via Candle.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};

mod audio_prep;
mod confine;
mod download;
mod stt;
mod tts;

#[derive(Debug, Parser)]
#[command(
    name = "edualc-speech",
    about = "Sandboxed local Candle TTS and STT helper for edualc"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Reads UTF-8 text from stdin, synthesizes WAV audio with Kokoro-82M, and writes WAV to
    /// stdout.
    Tts {
        /// Language code (`ja`, `en`, or omit for auto-detect).
        #[arg(long)]
        lang: Option<String>,
        /// Voice name (e.g. `jf_alpha`, `jm_kumo`, `af_heart`).
        #[arg(long)]
        voice: Option<String>,
        /// Directory containing Kokoro-82M weights (`config.json`, `kokoro-v1_0.pth`, `voices/`).
        #[arg(long)]
        model_dir: Option<PathBuf>,
    },
    /// Transcribes a 16 kHz mono WAV file with Candle Whisper and prints the text to stdout.
    Stt {
        /// Path to the 16-bit PCM WAV recording.
        #[arg(long)]
        audio: PathBuf,
        /// Language code (`ja`, `en`, or omit for auto-detect).
        #[arg(long)]
        lang: Option<String>,
        /// Optional topic/domain prompt passed to Whisper via `<|startofprev|>`.
        #[arg(long)]
        prompt: Option<String>,
        /// Directory containing Whisper weights (`config.json`, `tokenizer.json`,
        /// `model.safetensors`).
        #[arg(long)]
        model_dir: Option<PathBuf>,
    },
    /// Downloads model weights into `~/.local/share/edualc/models/`.
    Download {
        /// Download only TTS or STT weights (default: both).
        #[arg(long, value_enum)]
        only: Option<DownloadKind>,
        /// Which Whisper model size to download for STT (`base` ~290 MB or `small` ~970 MB).
        #[arg(long, value_enum, default_value_t = WhisperSize::Base)]
        stt_model: WhisperSize,
    },
    /// Removes downloaded model weights from `~/.local/share/edualc/models/`.
    Remove {
        /// Remove only TTS or STT weights (default: both).
        #[arg(long, value_enum)]
        only: Option<DownloadKind>,
    },
    /// Runs a persistent sandboxed Kokoro-82M worker streaming 24 kHz PCM sentence by sentence.
    ServeTts {
        /// Directory containing Kokoro-82M weights.
        #[arg(long)]
        model_dir: Option<PathBuf>,
    },
    /// Runs a persistent sandboxed Whisper worker transcribing framed WAV payloads.
    ServeStt {
        /// Directory containing Whisper weights.
        #[arg(long)]
        model_dir: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum DownloadKind {
    Tts,
    Stt,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum WhisperSize {
    Base,
    Small,
}

/// Returns the folder that holds downloaded weights.
///
/// # Errors
///
/// When the system names no local data folder, as without `HOME`.
fn models_root() -> Result<PathBuf, String> {
    dirs::data_local_dir()
        .map(|data| data.join("edualc").join("models"))
        .ok_or_else(|| {
            "couldn't find your local data folder for the models; pass --model-dir".to_owned()
        })
}

/// Prefers `whisper-small` if installed, falling back to `whisper-base`.
fn default_whisper_dir(root: &std::path::Path) -> PathBuf {
    let small = root.join("whisper-small");
    if small.join("model.safetensors").is_file() {
        small
    } else {
        root.join("whisper-base")
    }
}

fn remove_dir_if_present(dir: &std::path::Path) -> Result<(), String> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("couldn't remove {}: {error}", dir.display())),
    }
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("edualc-speech: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<(), String> {
    match command {
        Command::Tts {
            lang,
            voice,
            model_dir,
        } => {
            let dir = match model_dir {
                Some(dir) => dir,
                None => models_root()?.join("kokoro-82m"),
            };
            tts::run(&dir, lang.as_deref(), voice.as_deref()).map_err(|error| error.to_string())
        }
        Command::Stt {
            audio,
            lang,
            prompt,
            model_dir,
        } => {
            let dir = match model_dir {
                Some(dir) => dir,
                None => default_whisper_dir(&models_root()?),
            };
            stt::run(&dir, &audio, lang.as_deref(), prompt.as_deref())
                .map_err(|error| error.to_string())
        }
        Command::Download { only, stt_model } => {
            let root = models_root()?;
            let mut result = Ok(());
            if matches!(only, None | Some(DownloadKind::Tts)) {
                result = download::download_kokoro(&root.join("kokoro-82m"))
                    .map_err(|error| error.to_string());
            }
            if result.is_ok() && matches!(only, None | Some(DownloadKind::Stt)) {
                result = match stt_model {
                    WhisperSize::Base => {
                        download::download_whisper_base(&root.join("whisper-base"))
                            .map_err(|error| error.to_string())
                    }
                    WhisperSize::Small => {
                        download::download_whisper_small(&root.join("whisper-small"))
                            .map_err(|error| error.to_string())
                    }
                };
            }
            result
        }
        Command::Remove { only } => {
            let root = models_root()?;
            let mut result = Ok(());
            if matches!(only, None | Some(DownloadKind::Tts)) {
                result = remove_dir_if_present(&root.join("kokoro-82m"));
            }
            if result.is_ok() && matches!(only, None | Some(DownloadKind::Stt)) {
                result = remove_dir_if_present(&root.join("whisper-base"))
                    .and_then(|()| remove_dir_if_present(&root.join("whisper-small")));
            }
            result
        }
        Command::ServeTts { model_dir } => {
            let dir = match model_dir {
                Some(dir) => dir,
                None => models_root()?.join("kokoro-82m"),
            };
            tts::serve(&dir).map_err(|error| error.to_string())
        }
        Command::ServeStt { model_dir } => {
            let dir = match model_dir {
                Some(dir) => dir,
                None => default_whisper_dir(&models_root()?),
            };
            stt::serve(&dir).map_err(|error| error.to_string())
        }
    }
}
