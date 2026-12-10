//! Explicit model weight downloader with pinned SHA-256 verification for Kokoro-82M (TTS) and
//! Whisper (`base` or `small`, STT).

use std::io::Read as _;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

#[derive(Debug, Clone, Copy)]
pub(crate) enum ModelRepo {
    Kokoro82M,
    WhisperBase,
    WhisperSmall,
}

#[derive(Debug, Clone, Copy)]
enum Asset {
    KokoroConfig,
    KokoroWeights,
    KokoroVoiceJfAlpha,
    KokoroVoiceJfGongitsune,
    KokoroVoiceJmKumo,
    KokoroVoiceAfHeart,
    KokoroVoicePfDora,
    KokoroVoiceHfAlpha,
    KokoroVoiceZfXiaobei,
    KokoroVoiceEfDora,
    KokoroVoiceFfSiwis,
    KokoroVoiceIfSara,
    WhisperBaseConfig,
    WhisperBaseTokenizer,
    WhisperBaseWeights,
    WhisperSmallConfig,
    WhisperSmallTokenizer,
    WhisperSmallWeights,
}

impl Asset {
    fn path(self) -> &'static str {
        match self {
            Self::KokoroConfig | Self::WhisperBaseConfig | Self::WhisperSmallConfig => {
                "config.json"
            }
            Self::KokoroWeights => "kokoro-v1_0.pth",
            Self::KokoroVoiceJfAlpha => "voices/jf_alpha.pt",
            Self::KokoroVoiceJfGongitsune => "voices/jf_gongitsune.pt",
            Self::KokoroVoiceJmKumo => "voices/jm_kumo.pt",
            Self::KokoroVoiceAfHeart => "voices/af_heart.pt",
            Self::KokoroVoicePfDora => "voices/pf_dora.pt",
            Self::KokoroVoiceHfAlpha => "voices/hf_alpha.pt",
            Self::KokoroVoiceZfXiaobei => "voices/zf_xiaobei.pt",
            Self::KokoroVoiceEfDora => "voices/ef_dora.pt",
            Self::KokoroVoiceFfSiwis => "voices/ff_siwis.pt",
            Self::KokoroVoiceIfSara => "voices/if_sara.pt",
            Self::WhisperBaseTokenizer | Self::WhisperSmallTokenizer => "tokenizer.json",
            Self::WhisperBaseWeights | Self::WhisperSmallWeights => "model.safetensors",
        }
    }

    /// Pinned SHA-256 hex digest for this asset.
    fn sha256(self) -> &'static str {
        match self {
            Self::KokoroConfig => {
                "5abb01e2403b072bf03d04fde160443e209d7a0dad49a423be15196b9b43c17f"
            }
            Self::KokoroWeights => {
                "496dba118d1a58f5f3db2efc88dbdc216e0483fc89fe6e47ee1f2c53f18ad1e4"
            }
            Self::KokoroVoiceJfAlpha => {
                "1bf4c9dc69e45ee46183b071f4db766349aac5592acbcfeaf051018048a5d787"
            }
            Self::KokoroVoiceJfGongitsune => {
                "1b171917f18f351e65f2bf9657700cd6bfec4e65589c297525b9cf3c20105770"
            }
            Self::KokoroVoiceJmKumo => {
                "98340afd68b1cee84fe0cd95528cfa6d4b39e416aa75a9df64049d52c8b55896"
            }
            Self::KokoroVoiceAfHeart => {
                "0ab5709b8ffab19bfd849cd11d98f75b60af7733253ad0d67b12382a102cb4ff"
            }
            Self::KokoroVoicePfDora => {
                "07e4ff987c5d5a8c3995efd15cc4f0db7c4c15e881b198d8ab7f67ecf51f5eb7"
            }
            Self::KokoroVoiceHfAlpha => {
                "06906fe05746d13a79c5c01e21fd7233b05027221a933c9ada650f5aafc8f044"
            }
            Self::KokoroVoiceZfXiaobei => {
                "9b76be63dab4f4f96962030acc0126a9aee9728608fbbe115e2b58a2bd504df6"
            }
            Self::KokoroVoiceEfDora => {
                "d9d69b0f8a2b87a345f269d89639f89dfbd1a6c9da0c498ae36dd34afcf35530"
            }
            Self::KokoroVoiceFfSiwis => {
                "8073bf2d2c4b9543a90f2f0fd2144de4ed157e2d4b79ddeb0d5123066171fbc9"
            }
            Self::KokoroVoiceIfSara => {
                "6c0b253b955fe32f1a1a86006aebe83d050ea95afd0e7be15182f087deedbf55"
            }
            Self::WhisperBaseConfig => {
                "a153c53883a6799b6f056b4a8d1a515c9926d03994682ba88a7616618d7da0c1"
            }
            Self::WhisperBaseTokenizer | Self::WhisperSmallTokenizer => {
                "27fc476bfe7f17299480be2273fc0608e4d5a99aba2ab5dec5374b4482d1a566"
            }
            Self::WhisperBaseWeights => {
                "07cadb9f25677c8d50df603e66a98fbd842cce45047139baeb16e6219a1e807b"
            }
            Self::WhisperSmallConfig => {
                "e6a2b489da1b5aed65a8eb8d1e7466fa867ad5643a8bc138ba708bd56b2875c4"
            }
            Self::WhisperSmallWeights => {
                "1d7734884874f1a1513ed9aa760a4f8e97aaa02fd6d93a3a85d27b2ae9ca596b"
            }
        }
    }
}

impl ModelRepo {
    fn repo_id(self) -> &'static str {
        match self {
            Self::Kokoro82M => "hexgrad/Kokoro-82M",
            Self::WhisperBase => "openai/whisper-base",
            Self::WhisperSmall => "openai/whisper-small",
        }
    }

    fn assets(self) -> &'static [Asset] {
        match self {
            Self::Kokoro82M => &[
                Asset::KokoroConfig,
                Asset::KokoroWeights,
                Asset::KokoroVoiceJfAlpha,
                Asset::KokoroVoiceJfGongitsune,
                Asset::KokoroVoiceJmKumo,
                Asset::KokoroVoiceAfHeart,
                Asset::KokoroVoicePfDora,
                Asset::KokoroVoiceHfAlpha,
                Asset::KokoroVoiceZfXiaobei,
                Asset::KokoroVoiceEfDora,
                Asset::KokoroVoiceFfSiwis,
                Asset::KokoroVoiceIfSara,
            ],
            Self::WhisperBase => &[
                Asset::WhisperBaseConfig,
                Asset::WhisperBaseTokenizer,
                Asset::WhisperBaseWeights,
            ],
            Self::WhisperSmall => &[
                Asset::WhisperSmallConfig,
                Asset::WhisperSmallTokenizer,
                Asset::WhisperSmallWeights,
            ],
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("couldn't download {file} from {repo}: {source}")]
    Download {
        repo: String,
        file: String,
        #[source]
        source: any_tts::TtsError,
    },
    #[error("couldn't read/write {dest}: {source}")]
    Io {
        dest: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("SHA-256 mismatch for {file}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        file: String,
        expected: String,
        actual: String,
    },
}

/// Downloads and verifies Kokoro-82M weights and Japanese/English voices into `target_dir`.
pub(crate) fn download_kokoro(target_dir: &Path) -> Result<(), Error> {
    download_all(ModelRepo::Kokoro82M, target_dir)
}

/// Downloads and verifies Whisper-base weights and tokenizer into `target_dir`.
pub(crate) fn download_whisper_base(target_dir: &Path) -> Result<(), Error> {
    download_all(ModelRepo::WhisperBase, target_dir)
}

/// Downloads Whisper-small (244M) weights and tokenizer into `target_dir`.
pub(crate) fn download_whisper_small(target_dir: &Path) -> Result<(), Error> {
    download_all(ModelRepo::WhisperSmall, target_dir)
}

fn download_all(model: ModelRepo, target_dir: &Path) -> Result<(), Error> {
    let repo = model.repo_id();
    for &asset in model.assets() {
        let rel = asset.path();
        let dest = target_dir.join(rel);
        if dest.is_file() {
            verify_sha256(&dest, rel, asset.sha256())?;
            eprintln!("verified: {}", dest.display());
            continue;
        }
        eprintln!("downloading {repo}/{rel} …");
        let cached =
            any_tts::download::download_file(repo, rel).map_err(|source| Error::Download {
                repo: repo.to_owned(),
                file: rel.to_owned(),
                source,
            })?;
        verify_sha256(&cached, rel, asset.sha256())?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|source| Error::Io {
                dest: parent.to_path_buf(),
                source,
            })?;
        }
        std::fs::copy(&cached, &dest).map_err(|source| Error::Io { dest, source })?;
    }
    Ok(())
}

fn verify_sha256(path: &Path, label: &str, expected: &str) -> Result<(), Error> {
    let mut file = std::fs::File::open(path).map_err(|source| Error::Io {
        dest: path.to_path_buf(),
        source,
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf).map_err(|source| Error::Io {
            dest: path.to_path_buf(),
            source,
        })?;
        if read == 0 {
            break;
        }
        hasher.update(buf.get(..read).unwrap_or(&[]));
    }
    let digest = hasher.finalize();
    let mut actual = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _written = write!(actual, "{byte:02x}");
    }
    if actual != expected {
        return Err(Error::ChecksumMismatch {
            file: label.to_owned(),
            expected: expected.to_owned(),
            actual,
        });
    }
    Ok(())
}
