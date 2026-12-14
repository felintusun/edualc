//! What is kept between runs: what you set, in `config.toml`, changed a key at a time so your
//! comments stay, and what edualc keeps for itself, in `state.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::app::MachineName;
use crate::cjk::CjkLanguage;
use crate::editor::Editor;
use crate::ids::SessionId;
use crate::provider::Backend;
use crate::stt::{SttDomain, SttEngine};
use crate::tts::{SpeechLanguage, TtsEngine};

#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// The text size relative to the desktop's, in percent.
    pub zoom_percent: u16,
    /// Trusted here (see [`crate::trust`]), with what is under them.
    #[cfg_attr(test, generator(crate::ipc::generate::paths()))]
    pub trusted_folders: Vec<PathBuf>,
    /// The composer's height as dragged, in logical pixels; `None` fits it to its text.
    pub composer_height_px: Option<u16>,
    /// Where new projects are made; `None` for `~/code` if it exists, else `~`.
    #[cfg_attr(test, generator(crate::ipc::generate::optional_path()))]
    pub new_projects_in: Option<PathBuf>,
    /// Folders trusted here that you chose not to trust for Claude Code, so it isn't asked
    /// again.
    #[cfg_attr(test, generator(crate::ipc::generate::paths()))]
    pub not_for_claude_code: Vec<PathBuf>,
    /// The window's colours (dark or light as `appearance` asks).
    pub look: Look,
    /// Whether the window follows the desktop's dark/light setting or stays dark or light.
    pub appearance: Appearance,
    /// The key that sends what is written in the composer.
    pub send_with: SendKey,
    /// The language of text with Han characters alone (see [`crate::cjk`]); `None` for the
    /// desktop's, or Japanese if that isn't a CJK one.
    pub han_text: Option<CjkLanguage>,
    /// Whether a message from another session comes in at once, or only once you let its
    /// sender in. Messages edualc doesn't carry follow the receiving program's own rules.
    pub peer_messages: PeerMessages,
    /// Whether desktop notifications fire when another session starts waiting for you.
    pub notifications: bool,
    /// The editor a session's folder opens in; `None` for the first one found on PATH.
    pub editor: Option<Editor>,
    /// Whether text-to-speech output is opted into in Settings.
    pub tts_enabled: bool,
    /// Whether Settings may download built-in speech model weights; set `false` in `config.toml`
    /// to forbid downloads.
    pub allow_model_downloads: bool,
    /// Whether assistant answers are read aloud when a turn finishes.
    pub tts_auto_read: bool,
    /// The speech engine that reads assistant answers; `None` for the first one found on PATH.
    pub tts_engine: Option<TtsEngine>,
    /// Language hint for speech output (`auto`, `japanese`, `english`).
    pub tts_language: SpeechLanguage,
    /// Whether new sessions ask the model to reply in `tts_language` regardless of input language.
    pub tts_reply_in_language: bool,
    /// Whether speech-to-text input is opted into in Settings.
    pub stt_enabled: bool,
    /// The speech-to-text engine that transcribes recorded audio; `None` for the first found.
    pub stt_engine: Option<SttEngine>,
    /// Language hint for speech-to-text (`auto`, `japanese`, `english`).
    pub stt_language: SpeechLanguage,
    /// Domain preset priming Whisper's `<|startofprev|>` decoder prompt.
    pub stt_domain: SttDomain,
    /// Optional speech strings (voice name, custom TTS/STT commands, per-project STT topics),
    /// stored compactly so [`Settings`] stays small on the wire and inside `FromDaemon::Hello`.
    pub(crate) speech_text: Vec<(SpeechText, String)>,
    /// Project folders pinned, hidden or removed on the start page.
    #[cfg_attr(test, generator(crate::ipc::generate::project_marks()))]
    pub project_marks: BTreeMap<PathBuf, ProjectMark>,
    /// How project cards on the start page are sorted.
    pub project_sort: ProjectSort,
    /// Whether hidden projects are shown on the start page.
    pub show_hidden_projects: bool,
    /// Whether all recent projects are shown instead of the compact start-page list.
    pub show_all_projects: bool,
    /// Project folders created or opened here, newest first, so they stay on the start page
    /// even before a first turn writes a transcript.
    pub recent_projects: Vec<RecentProject>,
    /// The sessions you have open, in the order you opened them. One stays until you close it,
    /// whether its process runs or not, so the start page lists it after a restart too.
    pub open_sessions: Vec<OpenSession>,
    /// The colours chosen for a window reaching a paired machine, by the name it was paired as;
    /// one with none has `look`.
    pub machine_looks: BTreeMap<MachineName, Look>,
}

/// Which optional speech string a [`Settings::speech_text`] entry holds.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SpeechText {
    TtsVoice,
    TtsCommand,
    SttCommand,
    SttProjectTopic(#[cfg_attr(test, generator(crate::ipc::generate::path()))] PathBuf),
}

/// A session you have open, and the project folder it was opened in.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenSession {
    pub session: SessionId,
    #[cfg_attr(test, generator(crate::ipc::generate::path()))]
    pub folder: PathBuf,
    pub backend: Backend,
}

/// How projects on the start page are ordered.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectSort {
    #[default]
    PinnedFirst,
    Recent,
}

/// What you made of a project folder on the start page; a folder has one of these at most.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectMark {
    /// At the top of the list.
    Pinned,
    /// Left out of the list unless hidden projects are shown.
    Hidden,
    /// Left out of edualc, its files and transcripts kept, until you open it again.
    Removed,
}

/// A project folder explicitly opened or created, with when it was last opened.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecentProject {
    #[cfg_attr(test, generator(crate::ipc::generate::path()))]
    pub path: PathBuf,
    pub opened_secs: u64,
}

/// How messages from other sessions come into a session edualc runs.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerMessages {
    /// You're asked before the first message from each sender, in each session.
    #[default]
    AskEachSender,
    /// Every message comes in without asking, as between Claude Code's own sessions.
    LetAllIn,
}

/// The key that sends the draft: Enter, with Shift+Enter or Ctrl+Enter for a new line; or
/// Ctrl+Enter, with Enter for a new line, so that a stray Enter never sends.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendKey {
    #[default]
    Enter,
    CtrlEnter,
}

/// The colour themes to choose from, each with matched dark and light palettes.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Look {
    #[default]
    Gruvbox,
    Plain,
    Catppuccin,
    TokyoNight,
    RosePine,
    Everforest,
    Nord,
    Modus,
    ModusColorblind,
    BlueTui,
    AmberCrt,
    Classic95,
}

/// Whether the window follows the desktop's dark/light preference or stays dark or light.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Appearance {
    #[default]
    Auto,
    Dark,
    Light,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            zoom_percent: Self::full_size(),
            trusted_folders: Vec::new(),
            composer_height_px: None,
            new_projects_in: None,
            not_for_claude_code: Vec::new(),
            look: Look::default(),
            appearance: Appearance::default(),
            send_with: SendKey::default(),
            han_text: None,
            peer_messages: PeerMessages::default(),
            notifications: true,
            editor: None,
            tts_enabled: false,
            allow_model_downloads: true,
            tts_auto_read: false,
            tts_engine: None,
            tts_language: SpeechLanguage::default(),
            tts_reply_in_language: false,
            stt_enabled: false,
            stt_engine: None,
            stt_language: SpeechLanguage::default(),
            stt_domain: SttDomain::default(),
            speech_text: Vec::new(),
            project_marks: BTreeMap::new(),
            project_sort: ProjectSort::default(),
            show_hidden_projects: false,
            show_all_projects: false,
            recent_projects: Vec::new(),
            open_sessions: Vec::new(),
            machine_looks: BTreeMap::new(),
        }
    }
}

/// How far the text zooms, in percent, and in what steps.
const ZOOM_RANGE: std::ops::RangeInclusive<u16> = 70..=200;
const ZOOM_STEP: u16 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zoom {
    In,
    Out,
    Reset,
}

impl Settings {
    fn full_size() -> u16 {
        100
    }

    pub fn zoom(&mut self, zoom: Zoom) {
        let wanted = match zoom {
            Zoom::In => self.zoom_percent.saturating_add(ZOOM_STEP),
            Zoom::Out => self.zoom_percent.saturating_sub(ZOOM_STEP),
            Zoom::Reset => Self::full_size(),
        };
        self.zoom_percent = wanted.clamp(*ZOOM_RANGE.start(), *ZOOM_RANGE.end());
    }

    pub fn scale(&self) -> f32 {
        f32::from(self.zoom_percent) / 100.0
    }

    /// Returns the folder for new projects: the one you set, else `~/code` if it exists, else
    /// `~`.
    pub fn effective_projects_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.new_projects_in {
            return Some(dir.clone());
        }
        let home = dirs::home_dir()?;
        let code = home.join("code");
        Some(if code.is_dir() { code } else { home })
    }

    /// Returns the language of text with Han characters alone: the one chosen, else the
    /// desktop's if CJK, else Japanese.
    pub fn han_language(&self) -> CjkLanguage {
        self.han_text
            .or_else(CjkLanguage::of_desktop)
            .unwrap_or(CjkLanguage::Japanese)
    }

    /// Returns the optional voice or speaker name for speech output.
    pub fn tts_voice(&self) -> Option<&str> {
        self.speech_value(&SpeechText::TtsVoice)
    }

    /// Returns the custom speech output command, if configured.
    pub fn tts_command(&self) -> Option<&str> {
        self.speech_value(&SpeechText::TtsCommand)
    }

    /// Returns the custom speech-to-text command, if configured.
    pub fn stt_command(&self) -> Option<&str> {
        self.speech_value(&SpeechText::SttCommand)
    }

    /// Returns the per-project speech-to-text topic/lingo hint for `folder`, if set.
    pub fn stt_project_topic(&self, folder: &Path) -> Option<&str> {
        self.speech_text
            .iter()
            .find(|(k, _)| matches!(k, SpeechText::SttProjectTopic(path) if path == folder))
            .map(|(_, value)| value.as_str())
    }

    /// Returns the language new sessions should ask the model to reply in, when speech output is
    /// enabled, `tts_reply_in_language` is turned on, and a specific language is chosen.
    pub fn tts_reply_language(&self) -> Option<SpeechLanguage> {
        (self.tts_enabled
            && self.tts_reply_in_language
            && self.tts_language != SpeechLanguage::Auto)
            .then_some(self.tts_language)
    }

    fn speech_value(&self, key: &SpeechText) -> Option<&str> {
        self.speech_text
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, value)| value.as_str())
    }

    fn set_speech_value(&mut self, key: SpeechText, value: Option<String>) {
        self.speech_text.retain(|(k, _)| k != &key);
        if let Some(trimmed) = value
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
        {
            self.speech_text.push((key, trimmed));
        }
    }

    pub fn project_mark(&self, folder: &Path) -> Option<ProjectMark> {
        self.project_marks.get(folder).copied()
    }

    pub fn is_removed(&self, folder: &Path) -> bool {
        self.project_mark(folder) == Some(ProjectMark::Removed)
    }

    /// Marks `folder` so, or takes the mark off if it has it already.
    fn toggle_mark(&mut self, folder: PathBuf, mark: ProjectMark) {
        if self.project_marks.get(&folder) == Some(&mark) {
            self.project_marks.remove(&folder);
        } else {
            self.project_marks.insert(folder, mark);
        }
    }
}

/// One thing you changed. A window sends the change, not its whole copy of the settings, so
/// that what another window changed meanwhile is kept.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Change {
    ZoomPercent(u16),
    Look(Look),
    Appearance(Appearance),
    SendWith(SendKey),
    HanText(CjkLanguage),
    ComposerHeight(Option<u16>),
    /// The folder New project makes projects in; `None` for the default.
    NewProjectsIn(
        #[cfg_attr(test, generator(crate::ipc::generate::optional_path()))] Option<PathBuf>,
    ),
    /// A folder trusted here, with what is under it.
    Trust(#[cfg_attr(test, generator(crate::ipc::generate::path()))] PathBuf),
    /// A folder trusted here that you don't want trusted for Claude Code, nor asked about.
    NotForClaudeCode(#[cfg_attr(test, generator(crate::ipc::generate::path()))] PathBuf),
    PeerMessages(PeerMessages),
    Notifications(bool),
    Editor(Editor),
    TtsEnabled(bool),
    TtsAutoRead(bool),
    TtsEngine(TtsEngine),
    TtsLanguage(SpeechLanguage),
    TtsReplyInLanguage(bool),
    TtsVoice(Option<String>),
    TtsCommand(Option<String>),
    SttEnabled(bool),
    SttEngine(SttEngine),
    SttLanguage(SpeechLanguage),
    SttDomain(SttDomain),
    SttProjectTopic {
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        folder: PathBuf,
        topic: Option<String>,
    },
    SttCommand(Option<String>),
    TogglePinProject(#[cfg_attr(test, generator(crate::ipc::generate::path()))] PathBuf),
    ToggleHideProject(#[cfg_attr(test, generator(crate::ipc::generate::path()))] PathBuf),
    /// Takes a folder off the start page, its files and transcripts kept, until it is opened
    /// again.
    RemoveProject(#[cfg_attr(test, generator(crate::ipc::generate::path()))] PathBuf),
    ProjectSort(ProjectSort),
    ShowHiddenProjects(bool),
    ShowAllProjects(bool),
    TouchProject {
        #[cfg_attr(test, generator(crate::ipc::generate::path()))]
        path: PathBuf,
        opened_secs: u64,
    },
    /// A session you used: open from now on, where it was in the list if it was open already.
    KeepOpen(OpenSession),
    /// A session you closed: off the list of open ones.
    Close(SessionId),
    /// The colours of a window reaching `machine`; `None` for those of every other window.
    MachineLook {
        machine: MachineName,
        look: Option<Look>,
    },
}

/// How many folders opened or created are kept; the oldest go first.
const MAX_RECENT_PROJECTS: usize = 50;

impl Change {
    /// Returns whether this changes one of the window's keys, kept on the machine the window
    /// runs on rather than by the edualcd it reaches.
    pub(crate) fn belongs_to_window(&self) -> bool {
        match self {
            Self::ZoomPercent(_)
            | Self::Look(_)
            | Self::Appearance(_)
            | Self::SendWith(_)
            | Self::HanText(_)
            | Self::Notifications(_)
            | Self::Editor(_)
            | Self::TtsEnabled(_)
            | Self::TtsAutoRead(_)
            | Self::TtsEngine(_)
            | Self::TtsLanguage(_)
            | Self::TtsReplyInLanguage(_)
            | Self::TtsVoice(_)
            | Self::TtsCommand(_)
            | Self::SttEnabled(_)
            | Self::SttEngine(_)
            | Self::SttLanguage(_)
            | Self::SttDomain(_)
            | Self::SttCommand(_)
            | Self::ProjectSort(_)
            | Self::MachineLook { .. } => true,
            Self::ComposerHeight(_)
            | Self::NewProjectsIn(_)
            | Self::Trust(_)
            | Self::NotForClaudeCode(_)
            | Self::PeerMessages(_)
            | Self::SttProjectTopic { .. }
            | Self::TogglePinProject(_)
            | Self::ToggleHideProject(_)
            | Self::RemoveProject(_)
            | Self::ShowHiddenProjects(_)
            | Self::ShowAllProjects(_)
            | Self::TouchProject { .. }
            | Self::KeepOpen(_)
            | Self::Close(_) => false,
        }
    }
}

impl Settings {
    /// Takes the window's keys from `local`, the settings of the machine the window runs on,
    /// and keeps the rest as the edualcd it reaches has them.
    pub fn take_window_keys(&mut self, local: &Self) {
        let Self {
            zoom_percent,
            look,
            appearance,
            send_with,
            han_text,
            notifications,
            editor,
            tts_enabled,
            allow_model_downloads,
            tts_auto_read,
            tts_engine,
            tts_language,
            tts_reply_in_language,
            stt_enabled,
            stt_engine,
            stt_language,
            stt_domain,
            speech_text,
            project_sort,
            machine_looks,
            ..
        } = local;
        self.machine_looks.clone_from(machine_looks);
        self.zoom_percent = *zoom_percent;
        self.look = *look;
        self.appearance = *appearance;
        self.send_with = *send_with;
        self.han_text = *han_text;
        self.notifications = *notifications;
        self.editor.clone_from(editor);
        self.tts_enabled = *tts_enabled;
        self.allow_model_downloads = *allow_model_downloads;
        self.tts_auto_read = *tts_auto_read;
        self.tts_engine = *tts_engine;
        self.tts_language = *tts_language;
        self.tts_reply_in_language = *tts_reply_in_language;
        self.stt_enabled = *stt_enabled;
        self.stt_engine = *stt_engine;
        self.stt_language = *stt_language;
        self.stt_domain = *stt_domain;
        self.project_sort = *project_sort;
        // A project's topic is the project's, kept where its sessions run.
        let of_project = |key: &SpeechText| matches!(key, SpeechText::SttProjectTopic(_));
        self.speech_text.retain(|(key, _)| of_project(key));
        self.speech_text.extend(
            speech_text
                .iter()
                .filter(|(key, _)| !of_project(key))
                .cloned(),
        );
    }

    pub fn apply(&mut self, change: Change) {
        match change {
            Change::ZoomPercent(percent) => {
                self.zoom_percent = percent.clamp(*ZOOM_RANGE.start(), *ZOOM_RANGE.end());
            }
            Change::Look(look) => self.look = look,
            Change::Appearance(appearance) => self.appearance = appearance,
            Change::SendWith(key) => self.send_with = key,
            Change::HanText(language) => self.han_text = Some(language),
            Change::ComposerHeight(height) => self.composer_height_px = height,
            Change::NewProjectsIn(folder) => self.new_projects_in = folder,
            Change::Trust(folder) => {
                if !self.trusted_folders.contains(&folder) {
                    self.trusted_folders.push(folder);
                }
            }
            Change::NotForClaudeCode(folder) => {
                if !self.not_for_claude_code.contains(&folder) {
                    self.not_for_claude_code.push(folder);
                }
            }
            Change::PeerMessages(peer_messages) => self.peer_messages = peer_messages,
            Change::Notifications(enabled) => self.notifications = enabled,
            Change::Editor(editor) => self.editor = Some(editor),
            Change::TtsEnabled(enabled) => self.tts_enabled = enabled,
            Change::TtsAutoRead(enabled) => self.tts_auto_read = enabled,
            Change::TtsEngine(engine) => self.tts_engine = Some(engine),
            Change::TtsLanguage(language) => self.tts_language = language,
            Change::TtsReplyInLanguage(enabled) => self.tts_reply_in_language = enabled,
            Change::TtsVoice(voice) => self.set_speech_value(SpeechText::TtsVoice, voice),
            Change::TtsCommand(command) => self.set_speech_value(SpeechText::TtsCommand, command),
            Change::SttEnabled(enabled) => self.stt_enabled = enabled,
            Change::SttEngine(engine) => self.stt_engine = Some(engine),
            Change::SttLanguage(language) => self.stt_language = language,
            Change::SttDomain(domain) => self.stt_domain = domain,
            Change::SttProjectTopic { folder, topic } => {
                self.set_speech_value(SpeechText::SttProjectTopic(folder), topic);
            }
            Change::SttCommand(command) => self.set_speech_value(SpeechText::SttCommand, command),
            Change::TogglePinProject(folder) => self.toggle_mark(folder, ProjectMark::Pinned),
            Change::ToggleHideProject(folder) => self.toggle_mark(folder, ProjectMark::Hidden),
            Change::RemoveProject(folder) => {
                self.recent_projects.retain(|recent| recent.path != folder);
                self.speech_text
                    .retain(|(k, _)| !matches!(k, SpeechText::SttProjectTopic(p) if p == &folder));
                self.project_marks.insert(folder, ProjectMark::Removed);
            }
            Change::ProjectSort(sort) => self.project_sort = sort,
            Change::ShowHiddenProjects(show) => self.show_hidden_projects = show,
            Change::ShowAllProjects(show) => self.show_all_projects = show,
            Change::TouchProject { path, opened_secs } => {
                if self.is_removed(&path) {
                    self.project_marks.remove(&path);
                }
                self.recent_projects.retain(|recent| recent.path != path);
                self.recent_projects
                    .insert(0, RecentProject { path, opened_secs });
                self.recent_projects.truncate(MAX_RECENT_PROJECTS);
            }
            Change::KeepOpen(open) => {
                match self
                    .open_sessions
                    .iter_mut()
                    .find(|kept| kept.session == open.session)
                {
                    Some(kept) => *kept = open,
                    None => self.open_sessions.push(open),
                }
            }
            Change::Close(session) => self.open_sessions.retain(|kept| kept.session != session),
            Change::MachineLook {
                machine,
                look: Some(look),
            } => {
                self.machine_looks.insert(machine, look);
            }
            Change::MachineLook {
                machine,
                look: None,
            } => {
                self.machine_looks.remove(&machine);
            }
        }
    }
}

impl Change {
    /// Whether `self` sets what `other` sets, so that the later one is all that counts.
    fn sets_what(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::MachineLook { machine, .. },
                Self::MachineLook {
                    machine: theirs, ..
                },
            ) => machine == theirs,
            (
                Self::SttProjectTopic { folder, .. },
                Self::SttProjectTopic { folder: theirs, .. },
            ) => folder == theirs,
            (mine, theirs) => std::mem::discriminant(mine) == std::mem::discriminant(theirs),
        }
    }
}

/// The window's keys as a browser keeps them for the page: the last change you made to each.
/// A change kept by another edualc, one this edualc no longer has, is told as it is read and
/// goes with the next change kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeptChanges(Vec<Change>);

/// What a browser's kept changes read as.
#[derive(Debug)]
pub struct ReadChanges {
    pub kept: KeptChanges,
    /// Why each change that didn't read didn't.
    pub unread: Vec<serde_json::Error>,
}

impl KeptChanges {
    /// Reads changes as [`Self::written`] wrote them.
    ///
    /// # Errors
    /// The text isn't a list of changes in JSON.
    pub fn read(text: &str) -> Result<ReadChanges, serde_json::Error> {
        let listed: Vec<serde_json::Value> = serde_json::from_str(text)?;
        let mut read = ReadChanges {
            kept: Self::default(),
            unread: Vec::new(),
        };
        for change in listed {
            match serde_json::from_value(change) {
                Ok(change) => read.kept.keep(change),
                Err(error) => read.unread.push(error),
            }
        }
        Ok(read)
    }

    /// Keeps `change`, a change of the window's keys, in place of what set the same key.
    pub fn keep(&mut self, change: Change) {
        self.0.retain(|kept| !kept.sets_what(&change));
        self.0.push(change);
    }

    /// Returns the changes as [`Self::read`] reads them.
    ///
    /// # Errors
    /// A change didn't write as JSON.
    pub fn written(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(&self.0)
    }

    /// Returns the default settings with the kept changes made.
    #[must_use]
    pub fn settings(&self) -> Settings {
        let mut settings = Settings::default();
        for change in &self.0 {
            settings.apply(change.clone());
        }
        settings
    }
}

/// What `config.toml` holds: what you might set by hand.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    zoom_percent: u16,
    look: Look,
    appearance: Appearance,
    send_with: SendKey,
    han_text: Option<CjkLanguage>,
    new_projects_in: Option<PathBuf>,
    peer_messages: PeerMessages,
    notifications: bool,
    editor: Option<Editor>,
    tts_enabled: bool,
    allow_model_downloads: bool,
    tts_auto_read: bool,
    tts_engine: Option<TtsEngine>,
    tts_language: SpeechLanguage,
    tts_reply_in_language: bool,
    tts_voice: Option<String>,
    tts_command: Option<String>,
    stt_enabled: bool,
    stt_engine: Option<SttEngine>,
    stt_language: SpeechLanguage,
    stt_domain: SttDomain,
    stt_command: Option<String>,
    project_sort: ProjectSort,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    servers: BTreeMap<MachineName, Server>,
}

/// What `config.toml` holds for a window reaching a paired machine, under `[servers.NAME]`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Server {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    look: Option<Look>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Default for Config {
    fn default() -> Self {
        Self::from(&Settings::default())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl From<&Settings> for Config {
    fn from(settings: &Settings) -> Self {
        Self {
            zoom_percent: settings.zoom_percent,
            look: settings.look,
            appearance: settings.appearance,
            send_with: settings.send_with,
            han_text: settings.han_text,
            new_projects_in: settings.new_projects_in.clone(),
            peer_messages: settings.peer_messages,
            notifications: settings.notifications,
            editor: settings.editor.clone(),
            tts_enabled: settings.tts_enabled,
            allow_model_downloads: settings.allow_model_downloads,
            tts_auto_read: settings.tts_auto_read,
            tts_engine: settings.tts_engine,
            tts_language: settings.tts_language,
            tts_reply_in_language: settings.tts_reply_in_language,
            tts_voice: settings.tts_voice().map(str::to_owned),
            tts_command: settings.tts_command().map(str::to_owned),
            stt_enabled: settings.stt_enabled,
            stt_engine: settings.stt_engine,
            stt_language: settings.stt_language,
            stt_domain: settings.stt_domain,
            stt_command: settings.stt_command().map(str::to_owned),
            project_sort: settings.project_sort,
            servers: settings
                .machine_looks
                .iter()
                .map(|(machine, look)| (machine.clone(), Server { look: Some(*look) }))
                .collect(),
        }
    }
}

/// A key of `config.toml`, named as [`Config`]'s field is.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Copy, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
enum ConfigKey {
    ZoomPercent,
    Look,
    Appearance,
    SendWith,
    HanText,
    NewProjectsIn,
    PeerMessages,
    Notifications,
    Editor,
    TtsEnabled,
    TtsAutoRead,
    TtsEngine,
    TtsLanguage,
    TtsReplyInLanguage,
    TtsVoice,
    TtsCommand,
    SttEnabled,
    SttEngine,
    SttLanguage,
    SttDomain,
    SttCommand,
    ProjectSort,
    Servers,
}

/// What `state.json` holds: what edualc keeps for itself.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct State {
    trusted_folders: Vec<PathBuf>,
    composer_height_px: Option<u16>,
    not_for_claude_code: Vec<PathBuf>,
    project_marks: BTreeMap<PathBuf, ProjectMark>,
    stt_project_topics: BTreeMap<PathBuf, String>,
    show_hidden_projects: bool,
    show_all_projects: bool,
    recent_projects: Vec<RecentProject>,
    open_sessions: Vec<OpenSession>,
}

#[cfg(not(target_arch = "wasm32"))]
impl From<&Settings> for State {
    fn from(settings: &Settings) -> Self {
        Self {
            trusted_folders: settings.trusted_folders.clone(),
            composer_height_px: settings.composer_height_px,
            not_for_claude_code: settings.not_for_claude_code.clone(),
            project_marks: settings.project_marks.clone(),
            stt_project_topics: settings
                .speech_text
                .iter()
                .filter_map(|(key, value)| match key {
                    SpeechText::SttProjectTopic(path) => Some((path.clone(), value.clone())),
                    SpeechText::TtsVoice | SpeechText::TtsCommand | SpeechText::SttCommand => None,
                })
                .collect(),
            show_hidden_projects: settings.show_hidden_projects,
            show_all_projects: settings.show_all_projects,
            recent_projects: settings.recent_projects.clone(),
            open_sessions: settings.open_sessions.clone(),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Settings {
    fn from_parts(config: Config, state: State) -> Self {
        let mut settings = Self {
            zoom_percent: config.zoom_percent,
            trusted_folders: state.trusted_folders,
            composer_height_px: state.composer_height_px,
            new_projects_in: config.new_projects_in,
            not_for_claude_code: state.not_for_claude_code,
            look: config.look,
            appearance: config.appearance,
            send_with: config.send_with,
            han_text: config.han_text,
            peer_messages: config.peer_messages,
            notifications: config.notifications,
            editor: config.editor,
            tts_enabled: config.tts_enabled,
            allow_model_downloads: config.allow_model_downloads,
            tts_auto_read: config.tts_auto_read,
            tts_engine: config.tts_engine,
            tts_language: config.tts_language,
            tts_reply_in_language: config.tts_reply_in_language,
            stt_enabled: config.stt_enabled,
            stt_engine: config.stt_engine,
            stt_language: config.stt_language,
            stt_domain: config.stt_domain,
            speech_text: Vec::new(),
            project_marks: state.project_marks,
            project_sort: config.project_sort,
            show_hidden_projects: state.show_hidden_projects,
            show_all_projects: state.show_all_projects,
            recent_projects: state.recent_projects,
            open_sessions: state.open_sessions,
            machine_looks: config
                .servers
                .into_iter()
                .filter_map(|(machine, server)| server.look.map(|look| (machine, look)))
                .collect(),
        };
        settings.set_speech_value(SpeechText::TtsVoice, config.tts_voice);
        settings.set_speech_value(SpeechText::TtsCommand, config.tts_command);
        settings.set_speech_value(SpeechText::SttCommand, config.stt_command);
        for (folder, topic) in state.stt_project_topics {
            settings.set_speech_value(SpeechText::SttProjectTopic(folder), Some(topic));
        }
        settings
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Change {
    /// Returns the key of `config.toml` this changes; `None` for what `state.json` keeps.
    fn config_key(&self) -> Option<ConfigKey> {
        match self {
            Self::ZoomPercent(_) => Some(ConfigKey::ZoomPercent),
            Self::Look(_) => Some(ConfigKey::Look),
            Self::Appearance(_) => Some(ConfigKey::Appearance),
            Self::SendWith(_) => Some(ConfigKey::SendWith),
            Self::HanText(_) => Some(ConfigKey::HanText),
            Self::NewProjectsIn(_) => Some(ConfigKey::NewProjectsIn),
            Self::PeerMessages(_) => Some(ConfigKey::PeerMessages),
            Self::Notifications(_) => Some(ConfigKey::Notifications),
            Self::Editor(_) => Some(ConfigKey::Editor),
            Self::TtsEnabled(_) => Some(ConfigKey::TtsEnabled),
            Self::TtsAutoRead(_) => Some(ConfigKey::TtsAutoRead),
            Self::TtsEngine(_) => Some(ConfigKey::TtsEngine),
            Self::TtsLanguage(_) => Some(ConfigKey::TtsLanguage),
            Self::TtsReplyInLanguage(_) => Some(ConfigKey::TtsReplyInLanguage),
            Self::TtsVoice(_) => Some(ConfigKey::TtsVoice),
            Self::TtsCommand(_) => Some(ConfigKey::TtsCommand),
            Self::SttEnabled(_) => Some(ConfigKey::SttEnabled),
            Self::SttEngine(_) => Some(ConfigKey::SttEngine),
            Self::SttLanguage(_) => Some(ConfigKey::SttLanguage),
            Self::SttDomain(_) => Some(ConfigKey::SttDomain),
            Self::SttCommand(_) => Some(ConfigKey::SttCommand),
            Self::ProjectSort(_) => Some(ConfigKey::ProjectSort),
            Self::MachineLook { .. } => Some(ConfigKey::Servers),
            Self::ComposerHeight(_)
            | Self::Trust(_)
            | Self::NotForClaudeCode(_)
            | Self::TogglePinProject(_)
            | Self::ToggleHideProject(_)
            | Self::RemoveProject(_)
            | Self::ShowHiddenProjects(_)
            | Self::ShowAllProjects(_)
            | Self::TouchProject { .. }
            | Self::KeepOpen(_)
            | Self::SttProjectTopic { .. }
            | Self::Close(_) => None,
        }
    }
}

/// The `settings.json` of earlier versions, read only to move what it holds. The keys it has no
/// place for any more (the sandbox's, gone on 2026-11-13; the sidebar's width) are read and
/// passed over.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Legacy {
    #[serde(rename = "sidebar_width_px")]
    _sidebar_width_px: serde::de::IgnoredAny,
    #[serde(rename = "sandbox")]
    _sandbox: serde::de::IgnoredAny,
    #[serde(rename = "sandbox_desktop")]
    _sandbox_desktop: serde::de::IgnoredAny,
    #[serde(rename = "sandbox_hardware")]
    _sandbox_hardware: serde::de::IgnoredAny,
    #[serde(rename = "sandbox_messages_unasked")]
    _sandbox_messages_unasked: serde::de::IgnoredAny,
    #[serde(rename = "sandbox_read")]
    _sandbox_read: serde::de::IgnoredAny,
    #[serde(rename = "sandbox_write")]
    _sandbox_write: serde::de::IgnoredAny,
    #[serde(default = "Settings::full_size")]
    zoom_percent: u16,
    trusted_folders: Vec<PathBuf>,
    composer_height_px: Option<u16>,
    new_projects_in: Option<PathBuf>,
    not_for_claude_code: Vec<PathBuf>,
    look: Look,
    send_with: SendKey,
    han_text: Option<CjkLanguage>,
    peer_messages: PeerMessages,
    pinned_projects: Vec<PathBuf>,
    hidden_projects: Vec<PathBuf>,
    project_sort: ProjectSort,
    show_hidden_projects: bool,
    show_all_projects: bool,
    recent_projects: Vec<RecentProject>,
}

#[cfg(not(target_arch = "wasm32"))]
impl From<Legacy> for Settings {
    fn from(legacy: Legacy) -> Self {
        // Pinning a folder unhid it, and hiding one unpinned it: a folder was in one list at most.
        let project_marks = legacy
            .hidden_projects
            .into_iter()
            .map(|folder| (folder, ProjectMark::Hidden))
            .chain(
                legacy
                    .pinned_projects
                    .into_iter()
                    .map(|folder| (folder, ProjectMark::Pinned)),
            )
            .collect();
        Self {
            zoom_percent: legacy.zoom_percent,
            trusted_folders: legacy.trusted_folders,
            composer_height_px: legacy.composer_height_px,
            new_projects_in: legacy.new_projects_in,
            not_for_claude_code: legacy.not_for_claude_code,
            look: legacy.look,
            appearance: Appearance::default(),
            send_with: legacy.send_with,
            han_text: legacy.han_text,
            peer_messages: legacy.peer_messages,
            notifications: true,
            editor: None,
            tts_enabled: false,
            allow_model_downloads: true,
            tts_auto_read: false,
            tts_engine: None,
            tts_language: SpeechLanguage::default(),
            tts_reply_in_language: false,
            stt_enabled: false,
            stt_engine: None,
            stt_language: SpeechLanguage::default(),
            stt_domain: SttDomain::default(),
            speech_text: Vec::new(),
            project_marks,
            project_sort: legacy.project_sort,
            show_hidden_projects: legacy.show_hidden_projects,
            show_all_projects: legacy.show_all_projects,
            recent_projects: legacy.recent_projects,
            open_sessions: Vec::new(),
            machine_looks: BTreeMap::new(),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no configuration folder to keep settings in")]
    NoConfigDir,
    #[error("no state folder to keep edualc's state in")]
    NoStateDir,
    #[error("couldn't read {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} isn't TOML: {source}")]
    NotToml {
        path: PathBuf,
        #[source]
        source: toml_edit::TomlError,
    },
    #[error("{path} isn't configuration this version reads: {source}")]
    Config {
        path: PathBuf,
        #[source]
        source: toml_edit::de::Error,
    },
    #[error("{path} isn't what this version reads: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("couldn't put the configuration into TOML: {0}")]
    EncodeToml(#[source] toml_edit::ser::Error),
    #[error("couldn't put the state into JSON: {0}")]
    EncodeJson(#[source] serde_json::Error),
    #[error("couldn't lock {path}: {source}")]
    Lock {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("couldn't write {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Where the settings are kept.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Clone)]
struct Paths {
    config: PathBuf,
    state: PathBuf,
    legacy: PathBuf,
}

#[cfg(not(target_arch = "wasm32"))]
impl Paths {
    fn of_user() -> Result<Self, Error> {
        let config = dirs::config_dir().ok_or(Error::NoConfigDir)?.join("edualc");
        // macOS has no state folder: its application support folder, as for data.
        let state = dirs::state_dir()
            .or_else(dirs::data_local_dir)
            .ok_or(Error::NoStateDir)?
            .join("edualc");
        Ok(Self {
            config: config.join("config.toml"),
            state: state.join("state.json"),
            legacy: config.join("settings.json"),
        })
    }
}

/// The settings as kept, with what `config.toml` holds as written, to change a key of.
#[cfg(not(target_arch = "wasm32"))]
enum Kept {
    /// In `config.toml` and `state.json`, or in neither.
    Split {
        settings: Settings,
        config: Option<toml_edit::DocumentMut>,
    },
    /// In the `settings.json` of an earlier version.
    Legacy(Settings),
}

#[cfg(not(target_arch = "wasm32"))]
impl Kept {
    fn into_settings(self) -> Settings {
        match self {
            Self::Split { settings, .. } | Self::Legacy(settings) => settings,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_optional(path: &Path) -> Result<Option<String>, Error> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(Error::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn load_at(paths: &Paths) -> Result<Kept, Error> {
    let config_text = read_optional(&paths.config)?;
    let state_text = read_optional(&paths.state)?;
    if config_text.is_none()
        && state_text.is_none()
        && let Some(legacy) = read_optional(&paths.legacy)?
    {
        let legacy: Legacy = serde_json::from_str(&legacy).map_err(|source| Error::Json {
            path: paths.legacy.clone(),
            source,
        })?;
        return Ok(Kept::Legacy(legacy.into()));
    }
    let config_doc = config_text
        .map(|text| {
            text.parse::<toml_edit::DocumentMut>()
                .map_err(|source| Error::NotToml {
                    path: paths.config.clone(),
                    source,
                })
        })
        .transpose()?;
    let config = match &config_doc {
        Some(doc) => toml_edit::de::from_document(doc.clone()).map_err(|source| Error::Config {
            path: paths.config.clone(),
            source,
        })?,
        None => Config::default(),
    };
    let state = match state_text {
        Some(text) => serde_json::from_str(&text).map_err(|source| Error::Json {
            path: paths.state.clone(),
            source,
        })?,
        None => State::default(),
    };
    Ok(Kept::Split {
        settings: Settings::from_parts(config, state),
        config: config_doc,
    })
}

/// Returns where `config.toml` is kept.
///
/// # Errors
/// There is no configuration or state folder.
#[cfg(not(target_arch = "wasm32"))]
pub fn config_file() -> Result<PathBuf, Error> {
    Ok(Paths::of_user()?.config)
}

/// Returns where `state.json` is kept.
///
/// # Errors
/// There is no configuration or state folder.
#[cfg(not(target_arch = "wasm32"))]
pub fn state_file() -> Result<PathBuf, Error> {
    Ok(Paths::of_user()?.state)
}

/// Reads the kept settings; the defaults if none were kept yet.
#[cfg(not(target_arch = "wasm32"))]
pub fn load() -> Result<Settings, Error> {
    Ok(load_at(&Paths::of_user()?)?.into_settings())
}

/// Makes `change` to the kept settings and writes back the file it is in. edualcd calls this
/// for its keys and a window for its own, each under a lock beside `config.toml`.
///
/// # Errors
///
/// Fails if a file doesn't parse, as writing it would lose what it holds (a hand edit with a
/// typo, a later version's keys); it stays as it is until put right. Fails too if there is no
/// configuration or state folder, or a file can't be read or written.
#[cfg(not(target_arch = "wasm32"))]
pub fn change(change: Change) -> Result<Settings, Error> {
    change_at(&Paths::of_user()?, change)
}

#[cfg(not(target_arch = "wasm32"))]
fn change_at(paths: &Paths, change: Change) -> Result<Settings, Error> {
    // edualcd and each window write their own keys of the same file: the lock keeps one from
    // reading it while another writes it back without the first's change.
    let _held = hold(&paths.config.with_extension("lock"))?;
    let key = change.config_key();
    match load_at(paths)? {
        Kept::Legacy(mut settings) => {
            settings.apply(change);
            // Both, so neither the configuration nor the state is lost once one is there.
            let config = Config::from(&settings);
            let mut doc = toml_edit::ser::to_document(&config).map_err(Error::EncodeToml)?;
            drop_defaults(&mut doc, &config)?;
            write_atomically(&paths.config, doc.to_string().as_bytes())?;
            write_state(paths, &settings)?;
            Ok(settings)
        }
        Kept::Split {
            mut settings,
            config,
        } => {
            settings.apply(change);
            match key {
                Some(key) => {
                    let mut doc = config.unwrap_or_default();
                    let config = Config::from(&settings);
                    set_key(&mut doc, key, &config)?;
                    drop_defaults(&mut doc, &config)?;
                    write_atomically(&paths.config, doc.to_string().as_bytes())?;
                }
                None => write_state(paths, &settings)?,
            }
            Ok(settings)
        }
    }
}

/// Puts `key` in `doc` as `config` has it, or takes it out if `config` has none, keeping the
/// comments around a value. A table (`[servers]`) is written anew whole.
#[cfg(not(target_arch = "wasm32"))]
fn set_key(doc: &mut toml_edit::DocumentMut, key: ConfigKey, config: &Config) -> Result<(), Error> {
    let name: &'static str = key.into();
    let mut fresh = toml_edit::ser::to_document(config).map_err(Error::EncodeToml)?;
    match fresh.remove(name).map(as_tables) {
        Some(toml_edit::Item::Value(mut value)) => {
            match doc.get_mut(name).and_then(toml_edit::Item::as_value_mut) {
                Some(written) => {
                    *value.decor_mut() = written.decor().clone();
                    *written = value;
                }
                None => {
                    doc.insert(name, toml_edit::Item::Value(value));
                }
            }
        }
        Some(item) => {
            doc.insert(name, item);
        }
        None => {
            doc.remove(name);
        }
    }
    Ok(())
}

/// Returns `item` with its inline tables written as tables, `[servers.desktop]` as the docs
/// show it rather than `servers = { desktop = { … } }`.
#[cfg(not(target_arch = "wasm32"))]
fn as_tables(item: toml_edit::Item) -> toml_edit::Item {
    match item {
        toml_edit::Item::Value(toml_edit::Value::InlineTable(inline)) => {
            let mut table = inline.into_table();
            let names: Vec<String> = table.iter().map(|(name, _)| name.to_owned()).collect();
            for name in names {
                if let Some(inner) = table.remove(&name) {
                    table.insert(&name, as_tables(inner));
                }
            }
            // A table of tables alone gets no header of its own.
            let only_tables = table.iter().all(|(_, inner)| inner.is_table());
            table.set_implicit(only_tables);
            toml_edit::Item::Table(table)
        }
        other @ (toml_edit::Item::None
        | toml_edit::Item::Value(_)
        | toml_edit::Item::Table(_)
        | toml_edit::Item::ArrayOfTables(_)) => other,
    }
}

/// Returns `lock` opened and locked, for as long as it is held.
#[cfg(not(target_arch = "wasm32"))]
fn hold(lock: &Path) -> Result<std::fs::File, Error> {
    let locking = |source| Error::Lock {
        path: lock.to_owned(),
        source,
    };
    if let Some(dir) = lock.parent() {
        private_folder(dir).map_err(locking)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(lock).map_err(locking)?;
    file.lock().map_err(locking)?;
    Ok(file)
}

/// Takes out of `doc` every key whose value in `config` is its default, with the comments
/// around it.
#[cfg(not(target_arch = "wasm32"))]
fn drop_defaults(doc: &mut toml_edit::DocumentMut, config: &Config) -> Result<(), Error> {
    // Both are the serializer's own output, so equal values are written alike: a hand-written
    // `'gruvbox'` is compared as the value `config` read from it, not as typed.
    let fresh = toml_edit::ser::to_document(config).map_err(Error::EncodeToml)?;
    let defaults = toml_edit::ser::to_document(&Config::default()).map_err(Error::EncodeToml)?;
    let defaulted: Vec<String> = doc
        .iter()
        .map(|(name, _)| name)
        .filter(|name| {
            fresh.get(name).map(ToString::to_string) == defaults.get(name).map(ToString::to_string)
        })
        .map(str::to_owned)
        .collect();
    for name in defaulted {
        doc.remove(&name);
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn write_state(paths: &Paths, settings: &Settings) -> Result<(), Error> {
    let text = serde_json::to_string_pretty(&State::from(settings)).map_err(Error::EncodeJson)?;
    write_atomically(&paths.state, text.as_bytes())
}

#[cfg(not(target_arch = "wasm32"))]
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    if let Some(dir) = path.parent() {
        private_folder(dir).map_err(|source| Error::Write {
            path: dir.to_owned(),
            source,
        })?;
    }
    // Written beside the file and renamed over it, so a crash leaves the old file or the new
    // one, never half of one that no longer parses.
    let mut fresh_name = path.as_os_str().to_os_string();
    fresh_name.push(".new");
    let fresh = PathBuf::from(fresh_name);
    private_file(&fresh, bytes).map_err(|source| Error::Write {
        path: fresh.clone(),
        source,
    })?;
    std::fs::rename(&fresh, path).map_err(|source| Error::Write {
        path: path.to_path_buf(),
        source,
    })
}

/// Makes `dir` and the folders above it that aren't there yet, readable by you alone.
#[cfg(not(target_arch = "wasm32"))]
fn private_folder(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Writes `path` anew with `bytes`, readable by you alone.
#[cfg(not(target_arch = "wasm32"))]
fn private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(path)?, bytes)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// A folder of the test's own, with where the settings would be kept in it.
    fn scratch(label: &str) -> (PathBuf, Paths) {
        let dir = std::env::temp_dir().join(format!("edualc-{label}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let paths = Paths {
            config: dir.join("config").join("config.toml"),
            state: dir.join("state").join("state.json"),
            legacy: dir.join("config").join("settings.json"),
        };
        (dir, paths)
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        let metadata = std::fs::metadata(path).expect("the file is there");
        std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o777
    }

    #[test]
    fn zoom_steps_within_its_range() {
        let mut settings = Settings::default();
        settings.zoom(Zoom::In);
        assert_eq!(settings.zoom_percent, 110);
        for _ in 0..20 {
            settings.zoom(Zoom::In);
        }
        assert_eq!(settings.zoom_percent, 200);
        settings.zoom(Zoom::Reset);
        for _ in 0..20 {
            settings.zoom(Zoom::Out);
        }
        assert_eq!(settings.zoom_percent, 70);
    }

    #[test]
    fn nothing_kept_reads_as_the_defaults() {
        let (dir, paths) = scratch("nothing-kept");
        let kept = load_at(&paths).expect("loads").into_settings();
        assert_eq!(kept, Settings::default());
        let config: Config = toml_edit::de::from_str("").expect("an empty file parses");
        assert_eq!(config, Config::default());
        std::fs::remove_dir_all(&dir).expect("cleaned up");
    }

    #[test]
    fn an_earlier_settings_json_moves_into_both_files() {
        let (dir, paths) = scratch("earlier-settings");
        let earlier = r#"{
            "zoom_percent": 120,
            "trusted_folders": ["/work/app"],
            "sidebar_width_px": 300,
            "sandbox": false,
            "sandbox_write": ["/srv/shared"],
            "look": "plain",
            "pinned_projects": ["/work/app"],
            "hidden_projects": ["/work/old"]
        }"#;
        std::fs::create_dir_all(paths.legacy.parent().expect("a parent")).expect("made");
        std::fs::write(&paths.legacy, earlier).expect("written");

        let read = load_at(&paths).expect("loads").into_settings();
        assert_eq!(read.zoom_percent, 120);
        assert_eq!(read.look, Look::Plain);
        assert_eq!(read.trusted_folders, [PathBuf::from("/work/app")]);
        assert_eq!(
            read.project_mark(Path::new("/work/app")),
            Some(ProjectMark::Pinned)
        );
        assert_eq!(
            read.project_mark(Path::new("/work/old")),
            Some(ProjectMark::Hidden)
        );

        let changed = change_at(&paths, Change::ShowAllProjects(true)).expect("moved");
        assert!(changed.show_all_projects);
        let config = std::fs::read_to_string(&paths.config).expect("config.toml written");
        assert!(config.contains("zoom_percent = 120"), "{config}");
        assert!(config.contains("look = \"plain\""), "{config}");
        assert!(!config.contains("sandbox"), "{config}");
        assert_eq!(
            config.lines().count(),
            2,
            "only what isn't a default: {config}"
        );
        assert!(
            std::fs::read_to_string(&paths.state).is_ok_and(|state| !state.contains("sandbox"))
        );
        assert_eq!(load_at(&paths).expect("reloads").into_settings(), changed);
        std::fs::remove_dir_all(&dir).expect("cleaned up");
    }

    #[test]
    fn config_toml_keeps_its_comments() {
        let (dir, paths) = scratch("toml-comments");
        std::fs::create_dir_all(paths.config.parent().expect("a parent")).expect("made");
        let written = "\
# Mine
look = \"gruvbox\" # warm

# Enter for new lines
send_with = \"ctrl_enter\"
";
        std::fs::write(&paths.config, written).expect("written");

        change_at(&paths, Change::Trust(PathBuf::from("/work/app"))).expect("trusted");
        assert_eq!(
            std::fs::read_to_string(&paths.config).expect("read"),
            written
        );

        change_at(&paths, Change::Look(Look::Plain)).expect("changed");
        change_at(&paths, Change::NewProjectsIn(Some(PathBuf::from("/work")))).expect("set");
        assert_eq!(
            std::fs::read_to_string(&paths.config).expect("read"),
            "\
# Mine
look = \"plain\" # warm

# Enter for new lines
send_with = \"ctrl_enter\"
new_projects_in = \"/work\"
"
        );
        change_at(&paths, Change::NewProjectsIn(None)).expect("unset");
        assert!(
            std::fs::read_to_string(&paths.config).is_ok_and(|config| !config.contains("/work"))
        );
        std::fs::remove_dir_all(&dir).expect("cleaned up");
    }

    #[test]
    fn config_toml_holds_only_what_differs_from_the_defaults() {
        let (dir, paths) = scratch("toml-defaults");
        std::fs::create_dir_all(paths.config.parent().expect("a parent")).expect("made");
        let written = "\
look = 'gruvbox'
notifications = true
zoom_percent = 120
";
        std::fs::write(&paths.config, written).expect("written");

        change_at(&paths, Change::SendWith(SendKey::CtrlEnter)).expect("changed");
        let once = std::fs::read_to_string(&paths.config).expect("read");
        assert_eq!(once, "zoom_percent = 120\nsend_with = \"ctrl_enter\"\n");

        change_at(&paths, Change::SendWith(SendKey::CtrlEnter)).expect("again");
        assert_eq!(std::fs::read_to_string(&paths.config).expect("read"), once);

        change_at(&paths, Change::SendWith(SendKey::Enter)).expect("back");
        change_at(&paths, Change::ZoomPercent(100)).expect("back");
        assert_eq!(std::fs::read_to_string(&paths.config).expect("read"), "");
        assert_eq!(
            load_at(&paths).expect("reloads").into_settings(),
            Settings::default()
        );
        std::fs::remove_dir_all(&dir).expect("cleaned up");
    }

    #[test]
    fn a_machines_look_is_kept_under_its_name_until_taken_back() {
        let (dir, paths) = scratch("machine-looks");
        let desktop = MachineName::from("desktop".to_owned());
        let look_for = |look| Change::MachineLook {
            machine: desktop.clone(),
            look,
        };
        change_at(&paths, look_for(Some(Look::Nord))).expect("chosen");
        change_at(&paths, Change::SendWith(SendKey::CtrlEnter)).expect("changed");
        assert_eq!(
            std::fs::read_to_string(&paths.config).expect("read"),
            "send_with = \"ctrl_enter\"\n[servers.desktop]\nlook = \"nord\"\n"
        );
        let kept = load_at(&paths).expect("reloads").into_settings();
        assert_eq!(kept.machine_looks.get(&desktop), Some(&Look::Nord));

        change_at(&paths, look_for(None)).expect("taken back");
        assert_eq!(
            std::fs::read_to_string(&paths.config).expect("read"),
            "send_with = \"ctrl_enter\"\n"
        );
        std::fs::remove_dir_all(&dir).expect("cleaned up");
    }

    #[test]
    fn every_config_key_reads_back() {
        let (dir, paths) = scratch("config-keys");
        let changes = [
            Change::ZoomPercent(130),
            Change::Look(Look::ModusColorblind),
            Change::Appearance(Appearance::Dark),
            Change::SendWith(SendKey::CtrlEnter),
            Change::HanText(CjkLanguage::Korean),
            Change::NewProjectsIn(Some(PathBuf::from("/work"))),
            Change::PeerMessages(PeerMessages::LetAllIn),
            Change::Notifications(false),
            Change::Editor(Editor::Other(PathBuf::from("/opt/kate/bin/kate"))),
            Change::ProjectSort(ProjectSort::Recent),
        ];
        let mut expected = Settings::default();
        for change in changes {
            assert!(change.config_key().is_some(), "{change:?}");
            expected.apply(change.clone());
            change_at(&paths, change).expect("changed");
        }
        assert!(!paths.state.exists(), "only config.toml is written");
        assert_eq!(load_at(&paths).expect("reloads").into_settings(), expected);
        std::fs::remove_dir_all(&dir).expect("cleaned up");
    }

    #[test]
    fn a_file_that_doesnt_parse_isnt_written_over() {
        let (dir, paths) = scratch("bad-toml");
        std::fs::create_dir_all(paths.config.parent().expect("a parent")).expect("made");
        let typo = "look = \"plain\"\nzooom_percent = 120\n";
        std::fs::write(&paths.config, typo).expect("written");
        assert!(matches!(
            change_at(&paths, Change::Look(Look::Gruvbox)),
            Err(Error::Config { .. })
        ));
        let broken = "look = \"plain\n";
        std::fs::write(&paths.config, broken).expect("written");
        assert!(matches!(
            change_at(&paths, Change::Look(Look::Gruvbox)),
            Err(Error::NotToml { .. })
        ));
        assert_eq!(
            std::fs::read_to_string(&paths.config).ok().as_deref(),
            Some(broken)
        );
        std::fs::remove_file(&paths.config).expect("removed");
        change_at(&paths, Change::Look(Look::Plain)).expect("a missing file is written");
        std::fs::remove_dir_all(&dir).expect("cleaned up");
    }

    #[test]
    fn changes_from_two_windows_are_both_kept() {
        let (dir, paths) = scratch("two-windows");
        change_at(&paths, Change::Trust(PathBuf::from("/work/app"))).expect("trusted");
        change_at(&paths, Change::ZoomPercent(120)).expect("zoomed");
        change_at(&paths, Change::Trust(PathBuf::from("/work/app"))).expect("again");
        let kept = load_at(&paths).expect("reloads").into_settings();
        assert_eq!(kept.trusted_folders, [PathBuf::from("/work/app")]);
        assert_eq!(kept.zoom_percent, 120);
        assert!(!paths.config.with_extension("toml.new").exists());
        assert!(!paths.state.with_extension("json.new").exists());
        #[cfg(unix)]
        {
            assert_eq!(mode(&paths.config), 0o600);
            assert_eq!(mode(&paths.state), 0o600);
        }
        std::fs::remove_dir_all(&dir).expect("cleaned up");
    }

    #[test]
    fn an_editor_is_written_as_the_docs_show() {
        let known: Config = toml_edit::de::from_str("editor = \"vscode\"").expect("parses");
        assert_eq!(known.editor, Some(Editor::VsCode));
        let other: Config =
            toml_edit::de::from_str("editor = { other = \"/opt/kate/bin/kate\" }").expect("parses");
        assert_eq!(
            other.editor,
            Some(Editor::Other(PathBuf::from("/opt/kate/bin/kate")))
        );
    }

    #[test]
    fn a_misspelled_key_is_refused() {
        assert!(toml_edit::de::from_str::<Config>("send_wit = \"enter\"").is_err());
        assert!(toml_edit::de::from_str::<Config>("send_with = \"ctrl_enter\"").is_ok());
        assert!(serde_json::from_str::<State>(r#"{"trusted_foldres": ["/tmp"]}"#).is_err());
        assert!(serde_json::from_str::<State>(r#"{"trusted_folders": ["/tmp"]}"#).is_ok());
    }

    #[test]
    fn a_window_takes_its_keys_from_its_machine_and_the_rest_from_edualcd() {
        let app = PathBuf::from("/work/app");
        let mut reached = Settings::default();
        for change in [
            Change::Look(Look::Plain),
            Change::TtsVoice(Some("theirs".to_owned())),
            Change::Trust(app.clone()),
            Change::PeerMessages(PeerMessages::LetAllIn),
            Change::SttProjectTopic {
                folder: app.clone(),
                topic: Some("rust".to_owned()),
            },
        ] {
            reached.apply(change);
        }
        let mut here = Settings::default();
        for change in [
            Change::Look(Look::Nord),
            Change::ZoomPercent(130),
            Change::TtsVoice(Some("mine".to_owned())),
            Change::Trust(PathBuf::from("/home/me/notes")),
        ] {
            here.apply(change);
        }

        reached.take_window_keys(&here);
        assert_eq!(reached.look, Look::Nord);
        assert_eq!(reached.zoom_percent, 130);
        assert_eq!(reached.tts_voice(), Some("mine"));
        assert_eq!(reached.trusted_folders, std::slice::from_ref(&app));
        assert_eq!(reached.peer_messages, PeerMessages::LetAllIn);
        assert_eq!(reached.stt_project_topic(&app), Some("rust"));
    }

    #[test]
    fn a_browser_keeps_the_last_change_to_each_key_across_visits() {
        let desktop = MachineName::from("desktop".to_owned());
        let laptop = MachineName::from("laptop".to_owned());
        let mut kept = KeptChanges::default();
        for change in [
            Change::ZoomPercent(130),
            Change::Look(Look::Nord),
            Change::MachineLook {
                machine: desktop.clone(),
                look: Some(Look::Plain),
            },
            Change::MachineLook {
                machine: laptop.clone(),
                look: Some(Look::Nord),
            },
            Change::ZoomPercent(90),
            Change::MachineLook {
                machine: desktop.clone(),
                look: None,
            },
        ] {
            kept.keep(change);
        }

        let written = kept.written().expect("written");
        let read = KeptChanges::read(&written).expect("read");
        assert!(read.unread.is_empty());
        assert_eq!(read.kept, kept);
        let settings = read.kept.settings();
        assert_eq!(settings.zoom_percent, 90);
        assert_eq!(settings.look, Look::Nord);
        assert_eq!(settings.machine_looks.get(&desktop), None);
        assert_eq!(settings.machine_looks.get(&laptop), Some(&Look::Nord));
        assert_eq!(written.matches("ZoomPercent").count(), 1);
        assert_eq!(written.matches("desktop").count(), 1);
    }

    #[test]
    fn a_kept_change_no_edualc_has_now_is_told_and_goes_with_the_next() {
        let read = KeptChanges::read(r#"[{"Look":"nord"},{"Wallpaper":"heron"}]"#).expect("a list");
        assert_eq!(read.unread.len(), 1);
        assert_eq!(read.kept.settings().look, Look::Nord);

        let mut kept = read.kept;
        kept.keep(Change::ZoomPercent(120));
        assert_eq!(
            kept.written().expect("written"),
            r#"[{"Look":"nord"},{"ZoomPercent":120}]"#
        );
    }

    #[test]
    fn what_isnt_a_list_of_changes_doesnt_read() {
        assert!(KeptChanges::read(r#"{"Look":"nord"}"#).is_err());
    }

    #[test]
    fn a_folder_has_one_mark_at_most() {
        let mut settings = Settings::default();
        let alpha = PathBuf::from("/work/alpha");
        settings.apply(Change::TogglePinProject(alpha.clone()));
        assert_eq!(settings.project_mark(&alpha), Some(ProjectMark::Pinned));
        settings.apply(Change::ToggleHideProject(alpha.clone()));
        assert_eq!(settings.project_mark(&alpha), Some(ProjectMark::Hidden));
        settings.apply(Change::ToggleHideProject(alpha.clone()));
        assert_eq!(settings.project_mark(&alpha), None);
        settings.apply(Change::TogglePinProject(alpha.clone()));
        settings.apply(Change::RemoveProject(alpha.clone()));
        assert_eq!(settings.project_mark(&alpha), Some(ProjectMark::Removed));
        settings.apply(Change::TogglePinProject(alpha.clone()));
        assert_eq!(settings.project_mark(&alpha), Some(ProjectMark::Pinned));
    }

    #[test]
    fn a_removed_folder_comes_back_when_opened() {
        let mut settings = Settings::default();
        let alpha = PathBuf::from("/work/alpha");
        let beta = PathBuf::from("/work/beta");
        for (path, opened_secs) in [(&alpha, 10), (&beta, 20), (&alpha, 30)] {
            settings.apply(Change::TouchProject {
                path: path.clone(),
                opened_secs,
            });
        }
        let opened = |settings: &Settings| -> Vec<(PathBuf, u64)> {
            settings
                .recent_projects
                .iter()
                .map(|recent| (recent.path.clone(), recent.opened_secs))
                .collect()
        };
        assert_eq!(opened(&settings), [(alpha.clone(), 30), (beta.clone(), 20)]);

        settings.apply(Change::RemoveProject(beta.clone()));
        assert!(settings.is_removed(&beta));
        assert_eq!(opened(&settings), [(alpha.clone(), 30)]);

        settings.apply(Change::TouchProject {
            path: beta.clone(),
            opened_secs: 40,
        });
        assert_eq!(settings.project_mark(&beta), None);
        assert_eq!(opened(&settings), [(beta, 40), (alpha, 30)]);
    }

    #[test]
    fn open_sessions_keep_their_order_until_closed_and_outlast_a_restart() {
        let (dir, paths) = scratch("open-sessions");
        let open = |id: &str, folder: &str, backend: Backend| OpenSession {
            session: SessionId::try_from(id.to_owned()).expect("a session id"),
            folder: PathBuf::from(folder),
            backend,
        };
        let first = open(
            "11111111-1111-4111-8111-111111111111",
            "/work/a",
            Backend::Claude,
        );
        let second = open(
            "22222222-2222-4222-8222-222222222222",
            "/work/b",
            Backend::Agy,
        );
        let first_moved = open(
            "11111111-1111-4111-8111-111111111111",
            "/work/c",
            Backend::Claude,
        );
        for change in [
            Change::KeepOpen(first.clone()),
            Change::KeepOpen(second.clone()),
            Change::KeepOpen(first_moved.clone()),
        ] {
            change_at(&paths, change).expect("kept");
        }
        let kept = load_at(&paths).expect("reloads").into_settings();
        assert_eq!(kept.open_sessions, [first_moved, second.clone()]);
        assert!(!paths.config.exists(), "only state.json is written");

        change_at(&paths, Change::Close(first.session)).expect("closed");
        let kept = load_at(&paths).expect("reloads").into_settings();
        assert_eq!(kept.open_sessions, [second]);
        std::fs::remove_dir_all(&dir).expect("cleaned up");
    }

    #[test]
    fn opening_a_pinned_folder_keeps_it_pinned() {
        let mut settings = Settings::default();
        let alpha = PathBuf::from("/work/alpha");
        settings.apply(Change::TogglePinProject(alpha.clone()));
        settings.apply(Change::TouchProject {
            path: alpha.clone(),
            opened_secs: 10,
        });
        assert_eq!(settings.project_mark(&alpha), Some(ProjectMark::Pinned));
    }

    #[test]
    fn allow_model_downloads_defaults_true_and_reads_false_from_config() {
        assert!(Settings::default().allow_model_downloads);
        let disabled: Config =
            toml_edit::de::from_str("allow_model_downloads = false\n").expect("parses");
        assert!(!disabled.allow_model_downloads);
        let settings = Settings::from_parts(disabled, State::default());
        assert!(!settings.allow_model_downloads);
    }
}
