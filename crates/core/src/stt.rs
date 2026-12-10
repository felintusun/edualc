//! Local speech-to-text engines and audio recorders found on PATH.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// A local speech-to-text engine that transcribes recorded microphone audio.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SttEngine {
    /// Built-in sandboxed Candle Whisper helper (`edualc-speech`).
    Candle,
    /// `whisper-cli` (whisper.cpp CLI).
    WhisperCli,
    /// `whisper-cpp` (older whisper.cpp package binary name).
    WhisperCpp,
    /// OpenAI `whisper` CLI.
    Whisper,
    /// A user-configured command in Settings (`EDUALC_STT_AUDIO` and `EDUALC_STT_LANG`).
    Custom,
}

/// A speech-to-text engine found on PATH, with its launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub engine: SttEngine,
    pub program: PathBuf,
}

impl SttEngine {
    /// The built-in engines looked for on PATH, in order of preference.
    pub const KNOWN: &'static [Self] = &[
        Self::Candle,
        Self::WhisperCli,
        Self::WhisperCpp,
        Self::Whisper,
    ];

    /// Returns the name shown in Settings and Doctor.
    pub fn name(self) -> &'static str {
        match self {
            Self::Candle => "Built-in Candle Whisper (sandboxed)",
            Self::WhisperCli => "whisper-cli (whisper.cpp)",
            Self::WhisperCpp => "whisper-cpp",
            Self::Whisper => "whisper",
            Self::Custom => "Custom command",
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn launchers(self) -> &'static [&'static str] {
        match self {
            Self::Candle => &["edualc-speech"],
            Self::WhisperCli => &["whisper-cli"],
            Self::WhisperCpp => &["whisper-cpp"],
            Self::Whisper => &["whisper"],
            Self::Custom => &[],
        }
    }

    /// Returns the launcher program for this engine found in `path`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn program_on(self, path: &std::ffi::OsStr) -> Option<PathBuf> {
        if self == Self::Candle {
            return crate::tts::find_speech_helper(path);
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

/// A local CLI audio recorder that captures 16 kHz mono WAV from the default microphone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorder {
    PwRecord,
    Parecord,
    Arecord,
    SoxRec,
    Ffmpeg,
}

/// A recorder found on PATH, with its launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundRecorder {
    pub recorder: Recorder,
    pub program: PathBuf,
}

impl Recorder {
    /// Recorders checked on PATH, in order of preference for this platform.
    #[cfg(target_os = "linux")]
    pub const KNOWN: &'static [Self] = &[
        Self::PwRecord,
        Self::Parecord,
        Self::Arecord,
        Self::SoxRec,
        Self::Ffmpeg,
    ];

    /// Recorders checked on PATH, in order of preference for this platform.
    #[cfg(target_os = "macos")]
    pub const KNOWN: &'static [Self] = &[Self::SoxRec, Self::Ffmpeg];

    /// Recorders checked on PATH, in order of preference for this platform.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub const KNOWN: &'static [Self] = &[Self::Ffmpeg];

    /// Returns the name shown in Doctor.
    pub fn name(self) -> &'static str {
        match self {
            Self::PwRecord => "PipeWire (pw-record)",
            Self::Parecord => "PulseAudio (parecord)",
            Self::Arecord => "ALSA (arecord)",
            Self::SoxRec => "SoX (rec)",
            Self::Ffmpeg => "FFmpeg (ffmpeg)",
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn launcher(self) -> &'static str {
        match self {
            Self::PwRecord => "pw-record",
            Self::Parecord => "parecord",
            Self::Arecord => "arecord",
            Self::SoxRec => "rec",
            Self::Ffmpeg => "ffmpeg",
        }
    }

    /// Returns the first recorder found in `path`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn first_on(path: &std::ffi::OsStr) -> Option<FoundRecorder> {
        Self::KNOWN.iter().find_map(|&recorder| {
            crate::on_path::find_in(path, std::ffi::OsStr::new(recorder.launcher()))
                .map(|program| FoundRecorder { recorder, program })
        })
    }

    /// Returns the first recorder found on the process's `PATH`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn first_on_path() -> Option<FoundRecorder> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        Self::first_on(&path)
    }
}

/// Domain preset that primes Whisper's `<|startofprev|>` decoder prompt with relevant style and
/// terminology (no personal data).
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SttDomain {
    #[default]
    General,
    Programming,
    Law,
    Medicine,
    Finance,
}

impl SttDomain {
    /// All domain presets offered in Settings, in display order.
    pub const ALL: &'static [Self] = &[
        Self::General,
        Self::Programming,
        Self::Law,
        Self::Medicine,
        Self::Finance,
    ];

    /// Returns the display label shown in Settings.
    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Programming => "Programming / IT",
            Self::Law => "Law / Legal",
            Self::Medicine => "Medicine / Clinical",
            Self::Finance => "Finance / Business",
        }
    }

    /// Returns a short description shown in the Settings dropdown.
    pub fn description(self) -> &'static str {
        match self {
            Self::General => "No domain bias",
            Self::Programming => "Code-switching IT & software terms",
            Self::Law => "Contracts, statutes, compliance",
            Self::Medicine => "Clinical & diagnostic terms",
            Self::Finance => "Accounting, metrics, markets",
        }
    }

    /// Returns the index of this domain in [`Self::ALL`].
    pub fn picker_index(self) -> usize {
        Self::ALL
            .iter()
            .position(|&domain| domain == self)
            .unwrap_or(0)
    }

    /// Returns a natural style-matching initial prompt for Whisper (`<|startofprev|>`).
    pub fn prompt(self, language: crate::tts::SpeechLanguage) -> &'static str {
        match self {
            Self::General => "",
            Self::Programming => match language {
                crate::tts::SpeechLanguage::German => {
                    "Wir haben das Feature im Branch deployed, den Pull Request gemerged und den Rust- und TypeScript-Build, Lint und die Tests gefixt. Git, Cargo, API, CLI, JSON, HTTP, Docker, async, refactor."
                }
                crate::tts::SpeechLanguage::Japanese => {
                    "RustやTypeScriptのビルドとテストを修正して、ブランチにコミットし、Pull Requestをマージしました。Git, Cargo, API, CLI, JSON, HTTP, Docker, async, refactor."
                }
                crate::tts::SpeechLanguage::Auto
                | crate::tts::SpeechLanguage::English
                | crate::tts::SpeechLanguage::French
                | crate::tts::SpeechLanguage::Spanish
                | crate::tts::SpeechLanguage::Italian
                | crate::tts::SpeechLanguage::Portuguese
                | crate::tts::SpeechLanguage::Chinese
                | crate::tts::SpeechLanguage::Korean
                | crate::tts::SpeechLanguage::Hindi
                | crate::tts::SpeechLanguage::Arabic
                | crate::tts::SpeechLanguage::Turkish => {
                    "Software engineering discussion: Git, Rust, Cargo, TypeScript, Python, API, PR, commit, branch, merge, build, test, lint, async, refactor, CLI, JSON, HTTP, Docker, Linux."
                }
            },
            Self::Law => {
                "Legal discussion: contract, clause, liability, jurisdiction, statute, compliance, GDPR, NDA, indemnification, litigation, arbitration, counsel."
            }
            Self::Medicine => {
                "Medical discussion: diagnosis, prognosis, dosage, symptom, therapy, prescription, pathology, radiology, hypertension, ECG, MRI."
            }
            Self::Finance => {
                "Finance discussion: EBITDA, GAAP, revenue, margin, balance sheet, forecast, equity, audit, liquidity, valuation, SaaS, ARR."
            }
        }
    }
}

/// Whether the composer is currently recording or transcribing dictated speech.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DictationState {
    #[default]
    Idle,
    Recording,
    Transcribing,
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn finds_stt_engine_on_path() {
        let folder = std::env::temp_dir().join(format!("edualc-stt-found-{}", std::process::id()));
        if folder.exists() {
            std::fs::remove_dir_all(&folder).expect("stale temp folder");
        }
        std::fs::create_dir_all(&folder).expect("temp folder");

        #[cfg(windows)]
        let file = "whisper-cli.exe";
        #[cfg(not(windows))]
        let file = "whisper-cli";

        let bin = folder.join(file);
        std::fs::write(&bin, b"").expect("launcher");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))
                .expect("executable");
        }
        let path = std::env::join_paths([&folder]).expect("PATH");
        assert_eq!(
            SttEngine::found_on(&path),
            vec![Found {
                engine: SttEngine::WhisperCli,
                program: bin,
            }]
        );
        std::fs::remove_dir_all(&folder).expect("cleaned up");
    }
}
