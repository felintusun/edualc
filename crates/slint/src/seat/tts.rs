//! Local text-to-speech playback on a dedicated single-owner thread, with a persistent warm
//! sandboxed Candle worker that streams sentence-by-sentence PCM audio.

use std::io::{Read as _, Write as _};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use crate::app::Event;
use crate::ids::SpeechId;
use crate::tts::{SpeechLanguage, TtsEngine};

/// How often the playback thread polls an active speech process for exit while listening for Stop.
const POLL_INTERVAL: Duration = Duration::from_millis(40);

enum Order {
    Speak(SpeakOrder),
    Stop,
}

struct SpeakOrder {
    id: SpeechId,
    text: String,
    engine: TtsEngine,
    language: SpeechLanguage,
    voice: Option<String>,
    custom_command: Option<String>,
}

/// A warm, Landlock-confined `edualc-speech serve-tts` process kept alive between utterances.
/// Upper bounds on binary IPC frames from `edualc-speech serve-tts` so a corrupted or hostile
/// stream can never trigger an OOM allocation in the GUI process.
const MAX_ERR_FRAME_BYTES: usize = 8 * 1024;
const MAX_PCM_CHUNK_BYTES: usize = 16 * 1024 * 1024;

struct CandleWorker {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
}

impl Drop for CandleWorker {
    fn drop(&mut self) {
        stop_child(&mut self.child);
    }
}

impl CandleWorker {
    fn spawn() -> Result<Self, String> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let helper = TtsEngine::Candle
            .program_on(&path)
            .ok_or_else(|| "couldn't find edualc-speech helper binary".to_owned())?;
        let mut cmd = Command::new(&helper);
        cmd.arg("serve-tts")
            .env_remove("HF_TOKEN")
            .env_remove("HF_ENDPOINT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
        let mut child = cmd
            .spawn()
            .map_err(|error| format!("couldn't start edualc-speech: {error}"))?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            stop_child(&mut child);
            return Err("edualc-speech had no stdio pipes".to_owned());
        };
        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }

    fn stop(self) {
        drop(self);
    }
}

/// Active playback process, plus an optional channel returning the warm Candle worker once done.
struct Running {
    player: Child,
    returned_worker: Option<mpsc::Receiver<CandleWorker>>,
}

impl Running {
    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.player.try_wait()
    }

    fn take_returned_worker(&self) -> Option<CandleWorker> {
        self.returned_worker
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
    }

    fn stop(mut self) {
        stop_child(&mut self.player);
    }
}

/// Runs one local speech process at a time on a thread of its own.
#[derive(Debug)]
pub(crate) struct Speaker {
    orders: mpsc::Sender<Order>,
}

impl Speaker {
    /// Starts the playback thread; completion and errors come back through `events`.
    pub(crate) fn start(events: async_channel::Sender<Event>) -> Self {
        let (orders, taken) = mpsc::channel();
        std::thread::spawn(move || serve(&taken, &events));
        Self { orders }
    }

    pub(crate) fn speak(
        &self,
        id: SpeechId,
        text: String,
        engine: TtsEngine,
        language: SpeechLanguage,
        voice: Option<String>,
        custom_command: Option<String>,
    ) {
        if self
            .orders
            .send(Order::Speak(SpeakOrder {
                id,
                text,
                engine,
                language,
                voice,
                custom_command,
            }))
            .is_err()
        {
            tracing::warn!("the speech playback thread is gone");
        }
    }

    pub(crate) fn stop(&self) {
        if self.orders.send(Order::Stop).is_err() {
            tracing::warn!("the speech playback thread is gone");
        }
    }
}

fn serve(taken: &mpsc::Receiver<Order>, events: &async_channel::Sender<Event>) {
    let mut current: Option<(SpeechId, Running)> = None;
    let mut warm_candle: Option<CandleWorker> = None;

    loop {
        let order = match current.as_mut() {
            None => match taken.recv() {
                Ok(order) => Some(order),
                Err(_) => {
                    if let Some(worker) = warm_candle.take() {
                        worker.stop();
                    }
                    return;
                }
            },
            Some((id, running)) => match taken.recv_timeout(POLL_INTERVAL) {
                Ok(order) => Some(order),
                Err(RecvTimeoutError::Timeout) => {
                    if warm_candle.is_none()
                        && let Some(worker) = running.take_returned_worker()
                    {
                        warm_candle = Some(worker);
                    }
                    match running.try_wait() {
                        Ok(Some(_)) | Err(_) => {
                            let finished = *id;
                            if let Some((_, done)) = current.take()
                                && warm_candle.is_none()
                                && let Some(worker) = done.take_returned_worker()
                            {
                                warm_candle = Some(worker);
                            }
                            if events.send_blocking(Event::SpeechEnded(finished)).is_err() {
                                if let Some(worker) = warm_candle.take() {
                                    worker.stop();
                                }
                                return;
                            }
                        }
                        Ok(None) => {}
                    }
                    None
                }
                Err(RecvTimeoutError::Disconnected) => {
                    if let Some((_, running)) = current.take() {
                        running.stop();
                    }
                    if let Some(worker) = warm_candle.take() {
                        worker.stop();
                    }
                    return;
                }
            },
        };

        let Some(order) = order else {
            continue;
        };

        if let Some((old_id, running)) = current.take() {
            if warm_candle.is_none()
                && let Some(worker) = running.take_returned_worker()
            {
                warm_candle = Some(worker);
            }
            running.stop();
            if events.send_blocking(Event::SpeechEnded(old_id)).is_err() {
                if let Some(worker) = warm_candle.take() {
                    worker.stop();
                }
                return;
            }
        }

        match order {
            Order::Stop => {}
            Order::Speak(request) => {
                let id = request.id;
                match spawn_speech(&request, &mut warm_candle, events) {
                    Ok(running) => current = Some((id, running)),
                    Err(failure) => {
                        if events.send_blocking(Event::SpeechEnded(id)).is_err() {
                            return;
                        }
                        if events.send_blocking(Event::SeatFailed(failure)).is_err() {
                            return;
                        }
                    }
                }
            }
        }
    }
}

fn stop_child(child: &mut Child) {
    if let Err(error) = child.kill() {
        tracing::debug!(%error, "speech process already exited before kill");
    }
    if let Err(error) = child.wait() {
        tracing::debug!(%error, "couldn't reap stopped speech process");
    }
}

fn spawn_speech(
    request: &SpeakOrder,
    warm_candle: &mut Option<CandleWorker>,
    events: &async_channel::Sender<Event>,
) -> Result<Running, String> {
    if request.engine == TtsEngine::Candle {
        return spawn_candle_stream(request, warm_candle, events);
    }

    let mut command = build_command(
        request.engine,
        request.language,
        request.voice.as_deref(),
        request.custom_command.as_deref(),
    )?;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // `CREATE_NO_WINDOW`: avoid flashing a console window when running PowerShell or cmd.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);

    let mut child = command
        .spawn()
        .map_err(|error| format!("couldn't start {}: {error}", request.engine.name()))?;

    write_stdin(&mut child, &request.text);
    let _sent = events.send_blocking(Event::SpeechPlaying(request.id));
    Ok(Running {
        player: child,
        returned_worker: None,
    })
}

/// Streams sentence-by-sentence 24 kHz mono 16-bit PCM from the warm `edualc-speech serve-tts`
/// worker directly into the local raw PCM player.
fn spawn_candle_stream(
    request: &SpeakOrder,
    warm_candle: &mut Option<CandleWorker>,
    events: &async_channel::Sender<Event>,
) -> Result<Running, String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut player_cmd = build_raw_pcm_player(&path)?;
    let mut worker = match warm_candle.take() {
        Some(worker) => worker,
        None => CandleWorker::spawn()?,
    };

    let lang = request.language.iso_code().unwrap_or("");
    let voice = request
        .voice
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("");
    let id = request.id;
    if write_tts_frame(&mut worker.stdin, lang, voice, &request.text).is_err() {
        worker.stop();
        worker = CandleWorker::spawn()?;
        write_tts_frame(&mut worker.stdin, lang, voice, &request.text)
            .map_err(|error| format!("couldn't send text to edualc-speech: {error}"))?;
    }

    player_cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut player_cmd, 0x0800_0000);
    let mut player = player_cmd
        .spawn()
        .map_err(|error| format!("couldn't start audio player: {error}"))?;
    let Some(mut player_stdin) = player.stdin.take() else {
        stop_child(&mut player);
        return Err("audio player had no stdin pipe".to_owned());
    };

    let (return_tx, return_rx) = mpsc::channel();
    let events_tx = events.clone();
    std::thread::spawn(move || {
        let mut notified_playing = false;
        let mut header = [0u8; 4];
        loop {
            if worker.stdout.read_exact(&mut header).is_err() {
                drop(player_stdin);
                worker.stop();
                if !notified_playing {
                    let _sent = events_tx.send_blocking(Event::SeatFailed(
                        "Speech synthesis stopped before producing audio.".to_owned(),
                    ));
                }
                return;
            }
            let raw_len = u32::from_le_bytes(header);
            if raw_len == u32::MAX {
                // Recoverable synthesis error frame (`[u32::MAX][u32 err_len][utf8 error]`):
                // surface to the window and keep the warm worker alive for the next utterance.
                let mut err_len_bytes = [0u8; 4];
                let message = if worker.stdout.read_exact(&mut err_len_bytes).is_ok() {
                    let err_len =
                        usize::try_from(u32::from_le_bytes(err_len_bytes)).unwrap_or(usize::MAX);
                    if err_len <= MAX_ERR_FRAME_BYTES {
                        let mut err_buf = vec![0u8; err_len];
                        if worker.stdout.read_exact(&mut err_buf).is_ok() {
                            String::from_utf8_lossy(&err_buf).into_owned()
                        } else {
                            "Speech synthesis failed.".to_owned()
                        }
                    } else {
                        drop(player_stdin);
                        worker.stop();
                        let _sent = events_tx.send_blocking(Event::SeatFailed(
                            "Speech worker sent an oversized error frame.".to_owned(),
                        ));
                        return;
                    }
                } else {
                    "Speech synthesis failed.".to_owned()
                };
                drop(player_stdin);
                let _returned = return_tx.send(worker);
                let _sent = events_tx.send_blocking(Event::SeatFailed(message));
                return;
            }
            let len = usize::try_from(raw_len).unwrap_or(usize::MAX);
            if len == 0 {
                // End of utterance: close player stdin so it finishes buffered playback, and
                // return the warm worker for instant reuse on the next utterance.
                drop(player_stdin);
                let _returned = return_tx.send(worker);
                return;
            }
            if len > MAX_PCM_CHUNK_BYTES {
                drop(player_stdin);
                worker.stop();
                let _sent = events_tx.send_blocking(Event::SeatFailed(
                    "Speech worker sent an oversized audio frame.".to_owned(),
                ));
                return;
            }
            let mut pcm = vec![0u8; len];
            if worker.stdout.read_exact(&mut pcm).is_err() {
                drop(player_stdin);
                worker.stop();
                return;
            }
            if !notified_playing {
                notified_playing = true;
                let _sent = events_tx.send_blocking(Event::SpeechPlaying(id));
            }
            if player_stdin.write_all(&pcm).is_err() {
                // Player was stopped early: stop worker so a fresh one starts next time.
                worker.stop();
                return;
            }
        }
    });

    Ok(Running {
        player,
        returned_worker: Some(return_rx),
    })
}

fn write_tts_frame(
    stdin: &mut ChildStdin,
    lang: &str,
    voice: &str,
    text: &str,
) -> std::io::Result<()> {
    for part in [lang.as_bytes(), voice.as_bytes(), text.as_bytes()] {
        let len = u32::try_from(part.len()).map_err(|error| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("speech frame exceeds 4 GiB: {error}"),
            )
        })?;
        stdin.write_all(&len.to_le_bytes())?;
        stdin.write_all(part)?;
    }
    stdin.flush()
}

fn build_raw_pcm_player(path: &std::ffi::OsStr) -> Result<Command, String> {
    for (bin, args) in [
        (
            "pw-play",
            &[
                "--raw",
                "--format",
                "s16",
                "--rate",
                "24000",
                "--channels",
                "1",
                "-",
            ][..],
        ),
        (
            "paplay",
            &["--raw", "--format=s16le", "--rate=24000", "--channels=1"][..],
        ),
        (
            "aplay",
            &["-q", "-f", "S16_LE", "-r", "24000", "-c", "1", "-"][..],
        ),
        (
            "ffplay",
            &[
                "-nodisp",
                "-autoexit",
                "-loglevel",
                "quiet",
                "-f",
                "s16le",
                "-ar",
                "24000",
                "-ac",
                "1",
                "-",
            ][..],
        ),
    ] {
        if let Some(program) = crate::on_path::find_in(path, std::ffi::OsStr::new(bin)) {
            let mut cmd = Command::new(program);
            cmd.args(args);
            return Ok(cmd);
        }
    }
    Err("No PCM audio player found on PATH (pw-play, paplay, aplay, or ffplay).".to_owned())
}

fn write_stdin(child: &mut Child, text: &str) {
    if let Some(mut stdin) = child.stdin.take() {
        let bytes = text.as_bytes().to_vec();
        std::thread::spawn(move || {
            let _write_result: std::io::Result<()> = stdin.write_all(&bytes);
        });
    }
}

fn build_command(
    engine: TtsEngine,
    language: SpeechLanguage,
    voice: Option<&str>,
    custom_command: Option<&str>,
) -> Result<Command, String> {
    let voice = voice.map(str::trim).filter(|name| !name.is_empty());

    if engine == TtsEngine::Custom {
        let custom = custom_command
            .map(str::trim)
            .filter(|cmd| !cmd.is_empty())
            .ok_or_else(|| "Set a custom speech command in Settings first.".to_owned())?;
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
        if let Some(lang) = language.iso_code() {
            command.env("EDUALC_TTS_LANG", lang);
        } else {
            command.env_remove("EDUALC_TTS_LANG");
        }
        if let Some(voice) = voice {
            command.env("EDUALC_TTS_VOICE", voice);
        } else {
            command.env_remove("EDUALC_TTS_VOICE");
        }
        return Ok(command);
    }

    let safe_voice = voice.filter(|name| !name.starts_with('-'));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let program = engine
        .program_on(&path)
        .ok_or_else(|| format!("couldn't start {}: it isn't on PATH", engine.name()))?;
    let mut command = Command::new(&program);
    match engine {
        TtsEngine::SpdSay => {
            command.args(["-e", "-w"]);
            if let Some(lang) = language.iso_code() {
                command.args(["-l", lang]);
            }
            if let Some(voice) = safe_voice {
                command.args(["-y", voice]);
            }
        }
        TtsEngine::EspeakNg | TtsEngine::Espeak => {
            command.arg("--stdin");
            if let Some(selected) = safe_voice.or_else(|| language.iso_code()) {
                command.args(["-v", selected]);
            }
        }
        TtsEngine::Say => {
            command.args(["-f", "-"]);
            if let Some(selected) = safe_voice.or_else(|| language.macos_default_voice()) {
                command.args(["-v", selected]);
            }
        }
        TtsEngine::WindowsSpeech => {
            if let Some(voice) = voice {
                command.env("EDUALC_TTS_VOICE", voice);
            }
            if let Some(bcp47) = language.bcp47() {
                command.env("EDUALC_TTS_LANG", bcp47);
            }
            command.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Add-Type -AssemblyName System.Speech; \
                 $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
                 if ($env:EDUALC_TTS_VOICE) { $s.SelectVoice($env:EDUALC_TTS_VOICE) } \
                 elseif ($env:EDUALC_TTS_LANG) { \
                   $c = [System.Globalization.CultureInfo]::GetCultureInfo($env:EDUALC_TTS_LANG); \
                   $s.SelectVoiceByHints([System.Speech.Synthesis.VoiceGender]::NotSet, [System.Speech.Synthesis.VoiceAge]::NotSet, 0, $c) \
                 }; \
                 $s.Speak([Console]::In.ReadToEnd())",
            ]);
        }
        TtsEngine::Candle | TtsEngine::Custom => {}
    }
    Ok(command)
}
