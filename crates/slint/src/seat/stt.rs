//! Local microphone recording with live waveform metering and speech-to-text transcription on a
//! single-owner thread.

use std::io::{BufRead as _, Read as _, Write as _};
use std::path::Path;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc;

use crate::app::Event;
use crate::ids::DictationId;
use crate::stt::{Recorder, SttEngine};
use crate::tts::SpeechLanguage;

/// Number of vertical bars shown in the composer's live recording waveform.
const WAVEFORM_BARS: usize = 56;

enum Order {
    Start {
        id: DictationId,
        engine: SttEngine,
        language: SpeechLanguage,
        prompt: Option<String>,
        custom_command: Option<String>,
    },
    Stop {
        id: DictationId,
    },
    Cancel,
}

struct Recording {
    id: DictationId,
    child: Child,
    pcm_rx: mpsc::Receiver<Vec<u8>>,
    sample_rate: u32,
    channels: u16,
    engine: SttEngine,
    language: SpeechLanguage,
    prompt: Option<String>,
    custom_command: Option<String>,
}

/// Records microphone audio and transcribes it on a thread of its own.
#[derive(Debug)]
pub(crate) struct Listener {
    orders: mpsc::Sender<Order>,
}

impl Listener {
    /// Starts the dictation thread; levels and transcriptions come back through `events`.
    pub(crate) fn start(events: async_channel::Sender<Event>) -> Self {
        let (orders, taken) = mpsc::channel();
        std::thread::spawn(move || serve(&taken, &events));
        Self { orders }
    }

    pub(crate) fn start_dictation(
        &self,
        id: DictationId,
        engine: SttEngine,
        language: SpeechLanguage,
        prompt: Option<String>,
        custom_command: Option<String>,
    ) {
        if self
            .orders
            .send(Order::Start {
                id,
                engine,
                language,
                prompt,
                custom_command,
            })
            .is_err()
        {
            tracing::warn!("the speech-to-text thread is gone");
        }
    }

    pub(crate) fn stop_dictation(&self, id: DictationId) {
        if self.orders.send(Order::Stop { id }).is_err() {
            tracing::warn!("the speech-to-text thread is gone");
        }
    }

    pub(crate) fn cancel(&self) {
        if self.orders.send(Order::Cancel).is_err() {
            tracing::warn!("the speech-to-text thread is gone");
        }
    }
}

/// Upper bound on transcript frame bytes read from `edualc-speech serve-stt`.
const MAX_TRANSCRIPT_BYTES: usize = 1024 * 1024;
/// Upper bound on captured raw PCM bytes (~5.5 minutes at 48 kHz stereo 16-bit).
const MAX_RECORDING_BYTES: usize = 64 * 1024 * 1024;

/// A warm, Landlock-confined `edualc-speech serve-stt` process kept alive between dictations.
struct CandleSttWorker {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    /// The last line the worker wrote to stderr, sent once its stderr closes.
    last_words: mpsc::Receiver<String>,
}

/// Why a warm worker gave no transcript.
enum WorkerFailure {
    /// The worker couldn't transcribe this recording and waits for the next.
    Refused(String),
    /// The worker is gone, or out of step with us, and has been stopped.
    Lost(String),
}

/// The first byte of a `serve-stt` answer, as `edualc-speech` writes it.
enum Reply {
    Text,
    Failed,
}

impl Reply {
    fn read(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Text),
            1 => Some(Self::Failed),
            _ => None,
        }
    }
}

impl Drop for CandleSttWorker {
    fn drop(&mut self) {
        let _kill = self.child.kill();
        let _wait = self.child.wait();
    }
}

impl CandleSttWorker {
    fn spawn() -> Result<Self, String> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let helper = SttEngine::Candle
            .program_on(&path)
            .ok_or_else(|| "couldn't find edualc-speech helper binary".to_owned())?;
        Self::start(&helper)
    }

    fn start(helper: &Path) -> Result<Self, String> {
        let mut cmd = Command::new(helper);
        cmd.arg("serve-stt")
            .env_remove("HF_TOKEN")
            .env_remove("HF_ENDPOINT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
        let mut child = cmd
            .spawn()
            .map_err(|error| format!("couldn't start edualc-speech: {error}"))?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _kill = child.kill();
            let _wait = child.wait();
            return Err("edualc-speech had no stdio pipes".to_owned());
        };
        let (said, last_words) = mpsc::channel();
        std::thread::spawn(move || pass_on_stderr(stderr, &said));
        Ok(Self {
            child,
            stdin,
            stdout,
            last_words,
        })
    }

    fn transcribe(
        &mut self,
        wav_bytes: &[u8],
        lang: Option<&str>,
        prompt: Option<&str>,
    ) -> Result<String, WorkerFailure> {
        let lang_bytes = lang.unwrap_or("").as_bytes();
        let lang_len = u32::try_from(lang_bytes.len()).map_err(|error| {
            WorkerFailure::Refused(format!("language tag is too large: {error}"))
        })?;
        let prompt_bytes = prompt.unwrap_or("").as_bytes();
        let prompt_len = u32::try_from(prompt_bytes.len()).map_err(|error| {
            WorkerFailure::Refused(format!("topic prompt is too large: {error}"))
        })?;
        let wav_len = u32::try_from(wav_bytes.len()).map_err(|error| {
            WorkerFailure::Refused(format!("recording is too large to transcribe: {error}"))
        })?;
        self.stdin
            .write_all(&lang_len.to_le_bytes())
            .and_then(|()| self.stdin.write_all(lang_bytes))
            .and_then(|()| self.stdin.write_all(&prompt_len.to_le_bytes()))
            .and_then(|()| self.stdin.write_all(prompt_bytes))
            .and_then(|()| self.stdin.write_all(&wav_len.to_le_bytes()))
            .and_then(|()| self.stdin.write_all(wav_bytes))
            .and_then(|()| self.stdin.flush())
            .map_err(|error| {
                self.lost(&format!("couldn't send audio to edualc-speech: {error}"))
            })?;

        let mut header = [0u8; 5];
        self.stdout.read_exact(&mut header).map_err(|error| {
            self.lost(&format!(
                "couldn't read transcript from edualc-speech: {error}"
            ))
        })?;
        let [reply, len @ ..] = header;
        let Some(reply) = Reply::read(reply) else {
            return Err(self.lost(&format!("edualc-speech answered with {reply}")));
        };
        let text_len = usize::try_from(u32::from_le_bytes(len))
            .ok()
            .filter(|text_len| *text_len <= MAX_TRANSCRIPT_BYTES)
            .ok_or_else(|| self.lost("edualc-speech returned an oversized transcript frame"))?;
        let mut buf = vec![0u8; text_len];
        self.stdout.read_exact(&mut buf).map_err(|error| {
            self.lost(&format!(
                "couldn't read transcript from edualc-speech: {error}"
            ))
        })?;
        let text = String::from_utf8(buf).map_err(|error| {
            self.lost(&format!(
                "edualc-speech answered with something other than text: {error}"
            ))
        })?;
        match reply {
            Reply::Text => Ok(text.trim().to_owned()),
            Reply::Failed => Err(WorkerFailure::Refused(text)),
        }
    }

    /// Stops the worker and returns why it was lost: its last words, or else `ours`.
    fn lost(&mut self, ours: &str) -> WorkerFailure {
        let _kill = self.child.kill();
        let _wait = self.child.wait();
        WorkerFailure::Lost(
            self.last_words
                .recv()
                .unwrap_or_else(|_silent| ours.to_owned()),
        )
    }

    fn stop(self) {
        drop(self);
    }
}

/// Logs each line the worker writes to stderr, then sends the last one once stderr closes.
fn pass_on_stderr(stderr: ChildStderr, said: &mpsc::Sender<String>) {
    let mut lines = std::io::BufReader::new(stderr);
    let mut line = Vec::new();
    let mut last = None;
    loop {
        line.clear();
        match lines.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&line).trim().to_owned();
                if !text.is_empty() {
                    tracing::warn!(%text, "edualc-speech");
                    last = Some(text);
                }
            }
            Err(error) => {
                tracing::debug!(%error, "couldn't read edualc-speech's stderr");
                break;
            }
        }
    }
    if let Some(last) = last {
        let _sent = said.send(last);
    }
}

fn serve(taken: &mpsc::Receiver<Order>, events: &async_channel::Sender<Event>) {
    let mut active: Option<Recording> = None;
    let mut warm_candle: Option<CandleSttWorker> = None;

    while let Ok(order) = taken.recv() {
        match order {
            Order::Start {
                id,
                engine,
                language,
                prompt,
                custom_command,
            } => {
                if let Some(old) = active.take() {
                    abort_recording(old);
                }
                // Warm up the Candle STT worker while the user is speaking so transcription is
                // instant when they stop.
                if engine == SttEngine::Candle && warm_candle.is_none() {
                    warm_candle = CandleSttWorker::spawn().ok();
                }
                match start_recording(id, engine, language, prompt, custom_command, events) {
                    Ok(recording) => active = Some(recording),
                    Err(failure) => {
                        if events
                            .send_blocking(Event::DictationFinished {
                                id,
                                result: Err(failure),
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
            Order::Stop { id } => {
                let Some(mut recording) = active.take() else {
                    continue;
                };
                if recording.id != id {
                    abort_recording(recording);
                    continue;
                }
                finish_recorder(&mut recording.child);
                let pcm_bytes = recording.pcm_rx.recv().unwrap_or_default();
                let wav_bytes =
                    wrap_pcm16_wav(&pcm_bytes, recording.sample_rate, recording.channels);
                let result = transcribe(
                    id,
                    &wav_bytes,
                    recording.engine,
                    recording.language,
                    recording.prompt.as_deref(),
                    recording.custom_command.as_deref(),
                    &mut warm_candle,
                );
                if events
                    .send_blocking(Event::DictationFinished { id, result })
                    .is_err()
                {
                    break;
                }
            }
            Order::Cancel => {
                if let Some(old) = active.take() {
                    abort_recording(old);
                }
            }
        }
    }

    if let Some(old) = active.take() {
        abort_recording(old);
    }
    if let Some(worker) = warm_candle.take() {
        worker.stop();
    }
}

fn abort_recording(mut recording: Recording) {
    if let Err(error) = recording.child.kill() {
        tracing::debug!(%error, "recorder already exited before cancel");
    }
    if let Err(error) = recording.child.wait() {
        tracing::debug!(%error, "couldn't reap cancelled recorder");
    }
}

fn start_recording(
    id: DictationId,
    engine: SttEngine,
    language: SpeechLanguage,
    prompt: Option<String>,
    custom_command: Option<String>,
    events: &async_channel::Sender<Event>,
) -> Result<Recording, String> {
    let found = Recorder::first_on_path().ok_or_else(|| {
        "No microphone recorder found on PATH (pw-record, parecord, arecord, rec, or ffmpeg)."
            .to_owned()
    })?;

    // Capture native 48 kHz stereo on PipeWire/PulseAudio for Candle so `edualc-speech` can run
    // its 2-mic center-focus spatial filter and native 48 kHz RNNoise without upsampling.
    let stereo_48k = engine == SttEngine::Candle
        && matches!(found.recorder, Recorder::PwRecord | Recorder::Parecord);
    let (sample_rate, channels) = if stereo_48k {
        (48_000u32, 2u16)
    } else {
        (16_000u32, 1u16)
    };

    let mut command = Command::new(&found.program);
    match found.recorder {
        Recorder::PwRecord => {
            let rate = sample_rate.to_string();
            let ch = channels.to_string();
            command.args([
                "--raw",
                "--format",
                "s16",
                "--rate",
                &rate,
                "--channels",
                &ch,
                "-",
            ]);
        }
        Recorder::Parecord => {
            command.args([
                "--raw",
                "--format=s16le",
                &format!("--rate={sample_rate}"),
                &format!("--channels={channels}"),
            ]);
        }
        Recorder::Arecord => {
            command.args(["-q", "-f", "S16_LE", "-r", "16000", "-c", "1", "-t", "raw"]);
        }
        Recorder::SoxRec => {
            command.args(["-q", "-r", "16000", "-c", "1", "-b", "16", "-t", "raw", "-"]);
        }
        Recorder::Ffmpeg => {
            #[cfg(target_os = "macos")]
            command.args(["-f", "avfoundation", "-i", ":0"]);
            #[cfg(target_os = "linux")]
            command.args(["-f", "pulse", "-i", "default"]);
            #[cfg(windows)]
            command.args(["-f", "dshow", "-i", "audio=default"]);
            command.args(["-ar", "16000", "-ac", "1", "-f", "s16le", "-"]);
        }
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);

    let mut child = command
        .spawn()
        .map_err(|error| format!("couldn't start {}: {error}", found.recorder.name()))?;
    let Some(stdout) = child.stdout.take() else {
        let _kill = child.kill();
        let _wait = child.wait();
        return Err("microphone recorder had no stdout pipe".to_owned());
    };

    let (pcm_tx, pcm_rx) = mpsc::channel();
    let events_tx = events.clone();
    std::thread::spawn(move || {
        capture_and_meter(id, stdout, sample_rate, channels, &events_tx, &pcm_tx);
    });

    Ok(Recording {
        id,
        child,
        pcm_rx,
        sample_rate,
        channels,
        engine,
        language,
        prompt,
        custom_command,
    })
}

/// Reads raw 16-bit LE PCM from the recorder, tracks the room's noise floor at runtime, emits
/// SNR-calibrated waveform bar levels every 25 ms, and returns all captured PCM bytes when the
/// recorder closes stdout.
fn capture_and_meter(
    id: DictationId,
    mut stdout: ChildStdout,
    sample_rate: u32,
    channels: u16,
    events: &async_channel::Sender<Event>,
    pcm_tx: &mpsc::Sender<Vec<u8>>,
) {
    // 25 ms per waveform bar: `(sample_rate / 40) * channels * 2 bytes`.
    let chunk_bytes = usize::try_from(sample_rate / 40)
        .unwrap_or(400)
        .saturating_mul(usize::from(channels.max(1)))
        .saturating_mul(2);
    let mut all_pcm = Vec::new();
    let mut bars = vec![0.04f32; WAVEFORM_BARS];
    let mut meter = AdaptiveMeter::new(sample_rate, channels);
    let _initial = events.send_blocking(Event::DictationLevels {
        id,
        levels: bars.clone(),
    });

    let mut buf = vec![0u8; chunk_bytes];
    let mut pending = Vec::with_capacity(chunk_bytes);
    loop {
        match stdout.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let slice = buf.get(..n).unwrap_or(&[]);
                let remaining = MAX_RECORDING_BYTES.saturating_sub(all_pcm.len());
                if remaining > 0 {
                    all_pcm
                        .extend_from_slice(slice.get(..slice.len().min(remaining)).unwrap_or(&[]));
                }
                pending.extend_from_slice(slice);
                while pending.len() >= chunk_bytes {
                    let level = meter.push_chunk(pending.get(..chunk_bytes).unwrap_or(&[]));
                    pending.drain(..chunk_bytes);
                    if !bars.is_empty() {
                        bars.remove(0);
                    }
                    bars.push(level);
                    if events
                        .send_blocking(Event::DictationLevels {
                            id,
                            levels: bars.clone(),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    }
    let _sent = pcm_tx.send(all_pcm);
}

/// Runtime high-pass filter and asymmetric noise-floor tracker for the live composer waveform.
/// Lives in memory for a single recording only; nothing is persisted to disk.
#[derive(Debug)]
struct AdaptiveMeter {
    hp_alpha: f32,
    channels: usize,
    prev_x: f32,
    prev_y: f32,
    noise_floor_db: Option<f32>,
    frames: u32,
}

impl AdaptiveMeter {
    fn new(sample_rate: u32, channels: u16) -> Self {
        // Continuous 85 Hz first-order high-pass removes hardware DC bias and rumble.
        let hp_alpha = if sample_rate >= 40_000 {
            0.9890
        } else {
            0.9677
        };
        Self {
            hp_alpha,
            channels: usize::from(channels.max(1)),
            prev_x: 0.0,
            prev_y: 0.0,
            noise_floor_db: None,
            frames: 0,
        }
    }

    /// Processes a 25 ms 16-bit LE PCM chunk and returns a display bar height in `0.04..=1.0`:
    /// `< 0.35` is room noise/silence, `0.35..0.92` is the speaking sweet spot, and `>= 0.92`
    /// flags absolute clipping (`>= -3 dBFS`).
    fn push_chunk(&mut self, bytes: &[u8]) -> f32 {
        let frame_bytes = self.channels * 2;
        if bytes.len() < frame_bytes {
            return 0.04;
        }
        let inv_ch = 1.0 / u16::try_from(self.channels).map_or(1.0, f32::from);
        let mut energy = 0.0f32;
        let mut peak = 0.0f32;
        let mut frames = 0usize;
        for frame in bytes.chunks_exact(frame_bytes) {
            let mut sum = 0.0f32;
            for &pair in frame.as_chunks::<2>().0 {
                sum += f32::from(i16::from_le_bytes(pair)) / 32_768.0;
            }
            let x = sum * inv_ch;
            let y = self.hp_alpha * (self.prev_y + x - self.prev_x);
            self.prev_x = x;
            self.prev_y = y;
            energy += y * y;
            peak = peak.max(y.abs());
            frames += 1;
        }
        let count = u16::try_from(frames).map_or(1.0, f32::from);
        let rms = (energy / count).sqrt();
        let db = 20.0 * rms.max(1e-5).log10();

        // Seed noise floor over the initial ~100 ms (4 frames), then track asymmetrically:
        // drop fast on quieter pauses, drift up very slowly on steady fan/room noise, and never
        // let speech (> +10 dB above floor) drag the floor upward.
        let floor = match self.noise_floor_db {
            None => db,
            Some(prev) if self.frames < 4 => prev.min(db),
            Some(prev) if db < prev => prev + 0.25 * (db - prev),
            Some(prev) if db < prev + 10.0 => prev + 0.015 * (db - prev),
            Some(prev) => prev,
        };
        self.noise_floor_db = Some(floor);
        self.frames = self.frames.saturating_add(1);

        // Absolute clipping check takes priority over SNR scaling.
        if peak >= 0.71 {
            return 0.96;
        }
        // Map SNR above live room noise (`0 dB` .. `+26 dB`) onto `0.04..0.90`.
        let snr_db = (db - floor).max(0.0);
        (0.04 + (snr_db / 26.0) * 0.86).clamp(0.04, 0.90)
    }
}

/// Wraps raw 16-bit LE PCM bytes with a standard 44-byte RIFF WAV header.
fn wrap_pcm16_wav(pcm: &[u8], sample_rate: u32, channels: u16) -> Vec<u8> {
    let channels = channels.max(1);
    let block_align = channels.saturating_mul(2);
    let byte_rate = sample_rate.saturating_mul(u32::from(block_align));
    let data_len = u32::try_from(pcm.len()).unwrap_or(u32::MAX);
    let riff_len = data_len.saturating_add(36);
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_len.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes()); // Bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(pcm);
    wav
}

/// Sends SIGINT on Unix so the recorder flushes cleanly before exiting.
fn finish_recorder(child: &mut Child) {
    #[cfg(unix)]
    {
        use std::time::{Duration, Instant};
        let pid = child.id().to_string();
        let _signal = Command::new("kill")
            .args(["-INT", &pid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }
    if let Err(error) = child.kill() {
        tracing::debug!(%error, "recorder already exited before kill");
    }
    if let Err(error) = child.wait() {
        tracing::debug!(%error, "couldn't reap recorder");
    }
}

fn transcribe(
    id: DictationId,
    wav_bytes: &[u8],
    engine: SttEngine,
    language: SpeechLanguage,
    prompt: Option<&str>,
    custom_command: Option<&str>,
    warm_candle: &mut Option<CandleSttWorker>,
) -> Result<String, String> {
    if wav_bytes.len() <= 44 {
        return Err("No audio was recorded.".to_owned());
    }
    if engine == SttEngine::Candle {
        let worker = match warm_candle.as_mut() {
            Some(worker) => worker,
            None => warm_candle.insert(CandleSttWorker::spawn()?),
        };
        return match worker.transcribe(wav_bytes, language.iso_code(), prompt) {
            Ok(text) => Ok(text),
            Err(WorkerFailure::Refused(reason)) => Err(reason),
            // A worker kept warm may have died since; we try a fresh one once.
            Err(WorkerFailure::Lost(reason)) => {
                tracing::debug!(%reason, "warm edualc-speech was lost; starting another");
                if let Some(stale) = warm_candle.take() {
                    stale.stop();
                }
                let fresh = warm_candle.insert(CandleSttWorker::spawn()?);
                fresh
                    .transcribe(wav_bytes, language.iso_code(), prompt)
                    .map_err(|failure| match failure {
                        WorkerFailure::Refused(reason) | WorkerFailure::Lost(reason) => reason,
                    })
            }
        };
    }

    // External CLI engines expect a WAV file on disk; keep it inside a private 0700 directory
    // removed on drop so other local users cannot read recordings or pre-plant symlinks.
    let temp_dir = PrivateTempDir::create(id)?;
    let audio_path = temp_dir.path.join("recording.wav");
    write_private_file(&audio_path, wav_bytes)?;
    transcribe_file(&audio_path, engine, language, prompt, custom_command)
}

struct PrivateTempDir {
    path: std::path::PathBuf,
}

impl PrivateTempDir {
    fn create(id: DictationId) -> Result<Self, String> {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(std::path::PathBuf::from)
            .filter(|dir| dir.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let path = base.join(format!("edualc-stt-{}-{id}-{nonce:x}", std::process::id()));
        #[cfg(unix)]
        let builder = {
            let mut builder = std::fs::DirBuilder::new();
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder
        };
        #[cfg(not(unix))]
        let builder = std::fs::DirBuilder::new();
        builder
            .create(&path)
            .map_err(|error| format!("couldn't create private audio folder: {error}"))?;
        Ok(Self { path })
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            tracing::debug!(%error, path = %self.path.display(), "couldn't remove private audio folder");
        }
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    #[cfg(windows)]
    let opened = edualc_core::private::create_new_file(path);
    #[cfg(not(windows))]
    let opened = {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        opts.open(path)
    };
    let mut file =
        opened.map_err(|error| format!("couldn't create recorded audio file: {error}"))?;
    file.write_all(bytes)
        .map_err(|error| format!("couldn't write recorded audio: {error}"))
}

fn transcribe_file(
    audio_path: &Path,
    engine: SttEngine,
    language: SpeechLanguage,
    prompt: Option<&str>,
    custom_command: Option<&str>,
) -> Result<String, String> {
    match engine {
        SttEngine::Candle => Ok(String::new()),
        SttEngine::Custom => {
            let custom = custom_command
                .map(str::trim)
                .filter(|cmd| !cmd.is_empty())
                .ok_or_else(|| {
                    "Set a custom speech-to-text command in Settings first.".to_owned()
                })?;
            #[cfg(windows)]
            let mut command = {
                let mut cmd = Command::new("cmd");
                cmd.args(["/C", custom]);
                cmd
            };
            #[cfg(not(windows))]
            let mut command = {
                let mut cmd = Command::new("sh");
                cmd.args(["-c", custom]);
                cmd
            };
            command.env("EDUALC_STT_AUDIO", audio_path);
            if let Some(lang) = language.iso_code() {
                command.env("EDUALC_STT_LANG", lang);
            } else {
                command.env_remove("EDUALC_STT_LANG");
            }
            if let Some(prompt) = prompt {
                command.env("EDUALC_STT_PROMPT", prompt);
            } else {
                command.env_remove("EDUALC_STT_PROMPT");
            }
            run_capture(&mut command, engine.name())
        }
        SttEngine::WhisperCli | SttEngine::WhisperCpp => {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let program = engine
                .program_on(&path)
                .ok_or_else(|| format!("couldn't start {}: it isn't on PATH", engine.name()))?;
            let mut command = Command::new(&program);
            command.args(["-nt", "-np", "-f"]).arg(audio_path);
            if let Some(lang) = language.iso_code() {
                command.args(["-l", lang]);
            }
            if let Some(prompt) = prompt {
                command.arg(format!("--prompt={prompt}"));
            }
            run_capture(&mut command, engine.name())
        }
        SttEngine::Whisper => {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let program = engine
                .program_on(&path)
                .ok_or_else(|| format!("couldn't start {}: it isn't on PATH", engine.name()))?;
            let out_dir = audio_path
                .parent()
                .map_or_else(std::env::temp_dir, Path::to_path_buf);
            let mut command = Command::new(&program);
            command
                .args(["--output_format", "txt", "--output_dir"])
                .arg(&out_dir);
            if let Some(lang) = language.iso_code() {
                command.args(["--language", lang]);
            }
            if let Some(prompt) = prompt {
                command.arg(format!("--initial_prompt={prompt}"));
            }
            command.arg("--").arg(audio_path);
            let _stdout = run_capture(&mut command, engine.name())?;
            let txt_path = audio_path.with_extension("txt");
            let text = std::fs::read_to_string(&txt_path)
                .map_err(|error| format!("couldn't read whisper transcript: {error}"))?;
            Ok(text.trim().to_owned())
        }
    }
}

fn run_capture(command: &mut Command, name: &str) -> Result<String, String> {
    command.stdin(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(command, 0x0800_0000);
    let output = command
        .output()
        .map_err(|error| format!("couldn't run {name}: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            format!("{name} failed with {}", output.status)
        } else {
            format!("{name} failed: {detail}")
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn stand_in(name: &str, script: &str) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("edualc-stt-worker-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        let program = folder.join(name);
        std::fs::write(&program, format!("#!/bin/sh\n{script}\n")).expect("a stand-in");
        std::fs::set_permissions(
            &program,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .expect("an executable stand-in");
        program
    }

    #[test]
    fn a_refused_recording_leaves_the_worker_for_the_next() {
        let program = stand_in(
            "refuses-once",
            r"printf '\001\004\000\000\000nope\000\002\000\000\000ok'; exec cat >/dev/null",
        );
        let mut worker = CandleSttWorker::start(&program).expect("a worker");

        assert!(matches!(
            worker.transcribe(b"RIFF", Some("en"), None),
            Err(WorkerFailure::Refused(reason)) if reason == "nope"
        ));
        assert!(matches!(
            worker.transcribe(b"RIFF", Some("en"), None),
            Ok(text) if text == "ok"
        ));
    }

    #[test]
    fn a_worker_that_ends_is_lost_with_its_last_words() {
        let program = stand_in(
            "ends",
            "echo starting >&2; echo 'edualc-speech: Whisper weights not found' >&2; exit 1",
        );
        let mut worker = CandleSttWorker::start(&program).expect("a worker");

        assert!(matches!(
            worker.transcribe(b"RIFF", None, None),
            Err(WorkerFailure::Lost(reason)) if reason == "edualc-speech: Whisper weights not found"
        ));
    }
}
