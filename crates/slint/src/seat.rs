//! The desktop the native window is on: links, notifications, the clipboard's image, the folder
//! picker and other programs' windows.

#[cfg(target_os = "linux")]
mod linux;
mod machines;
#[cfg(target_os = "macos")]
mod macos;
mod stt;
mod tts;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(windows)]
use windows as platform;

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use crate::app::Event;
use crate::decode;
use crate::desktop;
use crate::editor::Editor;
use crate::ipc::{ActId, PasteFailure, Pasted};
use crate::present::{Seat, SpeechModel};

/// Returns whether other programs' windows can be found from here.
pub(crate) fn finds_windows() -> bool {
    platform::finds_windows()
}

/// Does what the window asks of its desktop, one thing at a time, on a thread of its own.
#[derive(Debug)]
pub(crate) struct Desk {
    orders: mpsc::Sender<Seat>,
    events: async_channel::Sender<Event>,
    speaker: tts::Speaker,
    listener: stt::Listener,
}

impl Desk {
    /// Starts the thread; its answers come to the app as `events`.
    pub(crate) fn start(events: async_channel::Sender<Event>) -> Self {
        let speaker = tts::Speaker::start(events.clone());
        let listener = stt::Listener::start(events.clone());
        let (orders, taken) = mpsc::channel();
        let desk_events = events.clone();
        std::thread::spawn(move || serve(&taken, &desk_events));
        Self {
            orders,
            events,
            speaker,
            listener,
        }
    }

    pub(crate) fn ask(&self, seat: Seat) {
        match seat {
            Seat::Speak {
                id,
                text,
                engine,
                language,
                voice,
                custom_command,
            } => self
                .speaker
                .speak(id, text, engine, language, voice, custom_command),
            Seat::StopSpeaking => self.speaker.stop(),
            Seat::StartDictation {
                id,
                engine,
                language,
                prompt,
                custom_command,
            } => self
                .listener
                .start_dictation(id, engine, language, prompt, custom_command),
            Seat::StopDictation { id } => self.listener.stop_dictation(id),
            Seat::CancelDictation => self.listener.cancel(),
            Seat::DownloadSpeechModel(model) => {
                spawn_speech_model_task(model, SpeechModelAction::Download, self.events.clone());
            }
            Seat::RemoveSpeechModel(model) => {
                spawn_speech_model_task(model, SpeechModelAction::Remove, self.events.clone());
            }
            Seat::ScanBluetooth => machines::scan_bluetooth(self.events.clone()),
            Seat::PairMachine { target, code, name } => {
                machines::pair_machine(target, code, name, self.events.clone());
            }
            Seat::ResolveInvite { served, invited } => {
                machines::resolve_invite(served, invited, self.events.clone());
            }
            other @ (Seat::OpenUrl(_)
            | Seat::Notify { .. }
            | Seat::PasteImage
            | Seat::PickFolder(_)
            | Seat::FocusWindowOf { .. }
            | Seat::OpenFolder(_)
            | Seat::OpenInEditor { .. }
            | Seat::KeepSetting(_)
            | Seat::LoadMachines
            | Seat::RenameMachine { .. }
            | Seat::ForgetMachine(_)
            | Seat::OpenBluetoothSettings) => {
                if self.orders.send(other).is_err() {
                    tracing::warn!("the window's desktop thread is gone");
                }
            }
        }
    }
}

fn serve(taken: &mpsc::Receiver<Seat>, events: &async_channel::Sender<Event>) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::warn!(%error, "the window does nothing on its desktop: no runtime");
            return;
        }
    };
    platform::init();
    while let Ok(seat) = taken.recv() {
        if let Some(event) = runtime.block_on(done(seat, events))
            && events.send_blocking(event).is_err()
        {
            return;
        }
    }
}

/// Does `seat`; returns what the app is told of it.
async fn done(seat: Seat, events: &async_channel::Sender<Event>) -> Option<Event> {
    match seat {
        Seat::OpenUrl(link) => open_url(&link).await.err().map(Event::SeatFailed),
        Seat::Notify { summary, body } => {
            if let Err(error) = platform::notify(&summary, &body).await {
                tracing::warn!(%error, "couldn't notify");
            }
            None
        }
        Seat::PasteImage => Some(Event::Pasted {
            request: ActId::default(),
            pasted: platform::paste_image().await,
        }),
        Seat::PickFolder(request) => Some(Event::Picked {
            request,
            folder: pick_folder().await,
        }),
        Seat::FocusWindowOf { pid } => desktop::focus_window_of(pid)
            .err()
            .map(|error| Event::SeatFailed(error.to_string())),
        Seat::OpenFolder(folder) => platform::open_folder(&folder)
            .await
            .err()
            .map(Event::SeatFailed),
        Seat::OpenInEditor { editor, path } => {
            open_in_editor(&editor, &path).err().map(Event::SeatFailed)
        }
        Seat::KeepSetting(change) => crate::settings::change(change)
            .err()
            .map(|error| Event::SettingsNotKept(error.to_string())),
        Seat::LoadMachines => {
            machines::load_machines(events);
            None
        }
        Seat::RenameMachine { from, to } => {
            machines::rename_machine(&from, &to, events);
            None
        }
        Seat::ForgetMachine(name) => {
            machines::forget_machine(&name, events);
            None
        }
        Seat::OpenBluetoothSettings => machines::open_bluetooth_settings()
            .err()
            .map(Event::SeatFailed),
        Seat::Speak { .. }
        | Seat::StopSpeaking
        | Seat::StartDictation { .. }
        | Seat::StopDictation { .. }
        | Seat::CancelDictation
        | Seat::DownloadSpeechModel(_)
        | Seat::RemoveSpeechModel(_)
        | Seat::ScanBluetooth
        | Seat::PairMachine { .. }
        | Seat::ResolveInvite { .. } => None,
    }
}

/// Starts `editor` on `opened`, a folder or a file.
///
/// # Errors
/// What to tell: the editor isn't on PATH any more, or didn't start.
fn open_in_editor(editor: &Editor, opened: &Path) -> Result<(), String> {
    let name = editor.name();
    let shown = opened.display();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let program = editor
        .program_on(&path)
        .ok_or_else(|| format!("couldn't open {shown} in {name}: it isn't on PATH"))?;
    // Avoid passing a relative path starting with `-`, which an editor launcher could parse as
    // a flag.
    let target = if opened.is_absolute() {
        opened.to_path_buf()
    } else {
        std::path::Path::new(".").join(opened)
    };
    let mut command = std::process::Command::new(&program);
    command
        .arg(&target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // `CREATE_NO_WINDOW`: a launcher such as `code.cmd` runs in a console, which would flash up.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    let mut child = command
        .spawn()
        .map_err(|error| format!("couldn't open {shown} in {name}: {error}"))?;
    // We wait for it on a thread of its own: an editor that stays in the foreground would be
    // left unreaped when it ends.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Opens a web page or mail through the desktop.
///
/// # Errors
/// What to tell: the link isn't a web page's or mail, or the desktop refused.
async fn open_url(link: &str) -> Result<(), String> {
    // Claude writes the links: a file or another app's scheme could run what it wrote.
    if !desktop::is_web_link(link) {
        return Err(format!(
            "not opened: {link}\nOnly web links open from here; copy it to open it yourself."
        ));
    }
    platform::open_web_link(link).await
}

/// Returns the folder picked in the desktop's folder picker, if one was.
async fn pick_folder() -> Option<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_title("Open a folder")
        .pick_folder()
        .await
        .map(|picked| picked.path().to_path_buf())
}

/// Has the helper make an image to send of the clipboard's `bytes`.
async fn decoded(bytes: &[u8]) -> Pasted {
    decode::decode(bytes).await.map_err(|error| match error {
        decode::Error::Refused(refusal) => PasteFailure::Refused(refusal),
        error @ (decode::Error::Start(_)
        | decode::Error::NoPipes
        | decode::Error::Hand(_)
        | decode::Error::Read(_)
        | decode::Error::Slow
        | decode::Error::Failed(_)
        | decode::Error::TooMuch
        | decode::Error::Unreadable(_)
        | decode::Error::Malformed) => PasteFailure::Decoder(error.to_string()),
    })
}

#[derive(Debug, Clone, Copy)]
enum SpeechModelAction {
    Download,
    Remove,
}

fn spawn_speech_model_task(
    model: SpeechModel,
    action: SpeechModelAction,
    events: async_channel::Sender<Event>,
) {
    std::thread::spawn(move || {
        let error = run_speech_model_action(model, action).err();
        let installed = speech_model_installed(model);
        if events
            .send_blocking(Event::SpeechModelChanged {
                model,
                installed,
                error,
            })
            .is_err()
        {
            tracing::warn!("the window closed before the speech model task finished");
        }
    });
}

fn run_speech_model_action(model: SpeechModel, action: SpeechModelAction) -> Result<(), String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let helper = crate::tts::TtsEngine::Candle
        .program_on(&path)
        .ok_or_else(|| "couldn't find warte-speech helper binary".to_owned())?;
    let subcommand = match action {
        SpeechModelAction::Download => "download",
        SpeechModelAction::Remove => "remove",
    };
    let only = match model {
        SpeechModel::Kokoro => "tts",
        SpeechModel::Whisper => "stt",
    };
    let mut cmd = std::process::Command::new(&helper);
    cmd.args([subcommand, "--only", only])
        .env_remove("HF_TOKEN")
        .env_remove("HF_ENDPOINT")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
    let output = cmd
        .output()
        .map_err(|error| format!("couldn't run warte-speech {subcommand}: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if detail.is_empty() {
            Err(format!(
                "warte-speech {subcommand} failed with {}",
                output.status
            ))
        } else {
            Err(detail)
        }
    }
}

fn speech_model_installed(model: SpeechModel) -> bool {
    let Some(base) = dirs::data_local_dir() else {
        return false;
    };
    match model {
        SpeechModel::Kokoro => base
            .join("warte/models/kokoro-82m/kokoro-v1_0.pth")
            .is_file(),
        SpeechModel::Whisper => {
            base.join("warte/models/whisper-small/model.safetensors")
                .is_file()
                || base
                    .join("warte/models/whisper-base/model.safetensors")
                    .is_file()
        }
    }
}
