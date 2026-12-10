//! Opt-in speech output (TTS) and speech input (STT) coordination.

use super::App;
use crate::chat::Body;
use crate::ids::{DictationId, SpeechId};
use crate::present::{Command, Frontend, Seat};
use crate::settings;
use crate::stt::{self, DictationState, SttDomain, SttEngine};
use crate::tts::{self, Found, SpeechLanguage, SpeechState, TtsEngine};

/// An utterance currently playing on the desktop seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Speaking {
    pub(super) id: SpeechId,
    pub(super) entry: usize,
}

/// An active speech-to-text recording or transcription on the desktop seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Dictation {
    pub(super) id: DictationId,
    pub(super) state: DictationState,
}

/// The speech output engines Settings offers, and the one messages are read with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Choices {
    pub(super) offered: Vec<TtsEngine>,
    /// Its place in `offered`.
    pub(super) chosen: Option<usize>,
}

impl Choices {
    /// Offers the engines `found`, `kept` if it isn't among them, and [`TtsEngine::Custom`]
    /// always at the end so users can switch to their own command at any time.
    pub(super) fn of(
        found: &[Found],
        kept: Option<TtsEngine>,
        custom_command: Option<&str>,
    ) -> Self {
        let mut offered: Vec<TtsEngine> = found.iter().map(|found| found.engine).collect();
        let has_custom = custom_command.is_some_and(|cmd| !cmd.trim().is_empty());
        if let Some(kept) = kept
            && kept != TtsEngine::Custom
            && !offered.contains(&kept)
        {
            offered.push(kept);
        }
        if !offered.contains(&TtsEngine::Custom) {
            offered.push(TtsEngine::Custom);
        }
        let chosen = match kept {
            Some(kept) => offered.iter().position(|&engine| engine == kept),
            None if has_custom => offered
                .iter()
                .position(|&engine| engine == TtsEngine::Custom),
            None if !found.is_empty() => Some(0),
            None => None,
        };
        Self { offered, chosen }
    }

    fn chosen(&self) -> Option<TtsEngine> {
        self.chosen
            .and_then(|index| self.offered.get(index).copied())
    }
}

/// The speech input engines Settings offers, and the one dictation uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SttChoices {
    pub(super) offered: Vec<SttEngine>,
    /// Its place in `offered`.
    pub(super) chosen: Option<usize>,
}

impl SttChoices {
    /// Offers the engines `found`, `kept` if it isn't among them, and [`SttEngine::Custom`]
    /// always at the end so users can switch to their own command at any time.
    pub(super) fn of(
        found: &[stt::Found],
        kept: Option<SttEngine>,
        custom_command: Option<&str>,
    ) -> Self {
        let mut offered: Vec<SttEngine> = found.iter().map(|found| found.engine).collect();
        let has_custom = custom_command.is_some_and(|cmd| !cmd.trim().is_empty());
        if let Some(kept) = kept
            && kept != SttEngine::Custom
            && !offered.contains(&kept)
        {
            offered.push(kept);
        }
        if !offered.contains(&SttEngine::Custom) {
            offered.push(SttEngine::Custom);
        }
        let chosen = match kept {
            Some(kept) => offered.iter().position(|&engine| engine == kept),
            None if has_custom => offered
                .iter()
                .position(|&engine| engine == SttEngine::Custom),
            None if !found.is_empty() => Some(0),
            None => None,
        };
        Self { offered, chosen }
    }

    fn chosen(&self) -> Option<SttEngine> {
        self.chosen
            .and_then(|index| self.offered.get(index).copied())
    }
}

impl<F: Frontend> App<F> {
    pub(super) fn tts_choices(&self) -> Choices {
        Choices::of(
            &self.found_tts,
            self.settings.tts_engine,
            self.settings.tts_command(),
        )
    }

    pub(super) fn stt_choices(&self) -> SttChoices {
        SttChoices::of(
            &self.found_stt,
            self.settings.stt_engine,
            self.settings.stt_command(),
        )
    }

    pub(super) fn set_tts_enabled(&mut self, enabled: bool) {
        self.change_settings(settings::Change::TtsEnabled(enabled));
        self.view.set_tts_enabled(enabled);
        if !enabled {
            self.stop_speaking();
        }
    }

    pub(super) fn set_tts_auto_read(&mut self, enabled: bool) {
        self.change_settings(settings::Change::TtsAutoRead(enabled));
        self.view.set_tts_auto_read(enabled);
    }

    pub(super) fn set_tts_reply_in_language(&mut self, enabled: bool) {
        self.change_settings(settings::Change::TtsReplyInLanguage(enabled));
        self.view.set_tts_reply_in_language(enabled);
    }

    pub(super) fn choose_tts_language(&mut self, index: usize) {
        let offered = SpeechLanguage::for_tts_engine(self.tts_choices().chosen());
        let Some(&language) = offered.get(index) else {
            return;
        };
        self.change_settings(settings::Change::TtsLanguage(language));
        self.view.set_tts_language(offered, language);
    }

    pub(super) fn sync_tts_language_for_engine(&mut self) {
        let offered = SpeechLanguage::for_tts_engine(self.tts_choices().chosen());
        let language = if offered.contains(&self.settings.tts_language) {
            self.settings.tts_language
        } else {
            self.change_settings(settings::Change::TtsLanguage(SpeechLanguage::Auto));
            SpeechLanguage::Auto
        };
        self.view.set_tts_language(offered, language);
    }

    pub(super) fn set_tts_voice(&mut self, voice: &str) {
        let trimmed = voice.trim().to_owned();
        let kept = (!trimmed.is_empty()).then_some(trimmed);
        self.change_settings(settings::Change::TtsVoice(kept));
        self.view
            .set_tts_voice(self.settings.tts_voice().unwrap_or(""));
    }

    pub(super) fn choose_tts_engine(&mut self, index: usize) {
        let Some(engine) = self.tts_choices().offered.get(index).copied() else {
            return;
        };
        let previous = self.tts_choices().chosen();
        self.change_settings(settings::Change::TtsEngine(engine));
        if previous != Some(engine) && self.settings.tts_voice().is_some() {
            // Voices are engine-specific (e.g. Kokoro's `jf_alpha` is invalid for Windows/say).
            self.change_settings(settings::Change::TtsVoice(None));
            self.view.set_tts_voice("");
        }
        let choices = self.tts_choices();
        self.view.set_tts_engines(&choices.offered, choices.chosen);
        self.sync_tts_language_for_engine();
    }

    pub(super) fn set_tts_command(&mut self, command: &str) {
        let trimmed = command.trim().to_owned();
        let kept = (!trimmed.is_empty()).then_some(trimmed);
        let activating_custom = kept.is_some();
        self.change_settings(settings::Change::TtsCommand(kept));
        if activating_custom && self.settings.tts_engine != Some(TtsEngine::Custom) {
            self.change_settings(settings::Change::TtsEngine(TtsEngine::Custom));
        }
        self.view
            .set_tts_command(self.settings.tts_command().unwrap_or(""));
        let choices = self.tts_choices();
        self.view.set_tts_engines(&choices.offered, choices.chosen);
        self.sync_tts_language_for_engine();
    }

    pub(super) fn set_stt_enabled(&mut self, enabled: bool) {
        self.change_settings(settings::Change::SttEnabled(enabled));
        self.view.set_stt_enabled(enabled);
        if !enabled {
            self.cancel_dictation();
        }
    }

    pub(super) fn set_stt_language(&mut self, language: SpeechLanguage) {
        self.change_settings(settings::Change::SttLanguage(language));
        self.view.set_stt_language(language);
    }

    pub(super) fn set_stt_domain(&mut self, domain: SttDomain) {
        self.change_settings(settings::Change::SttDomain(domain));
        self.view.set_stt_domain(domain);
    }

    pub(super) fn set_stt_project_topic(&mut self, topic: &str) {
        let Some(folder) = self.location.cwd().map(std::path::Path::to_path_buf) else {
            return;
        };
        let trimmed = topic.trim().to_owned();
        let kept = (!trimmed.is_empty()).then_some(trimmed);
        self.change_settings(settings::Change::SttProjectTopic {
            folder,
            topic: kept,
        });
        self.sync_stt_project_topic();
    }

    /// Syncs the Settings "Project lingo" field with the active project's saved topic.
    pub(super) fn sync_stt_project_topic(&mut self) {
        match self.location.cwd() {
            Some(folder) => {
                let name = folder.file_name().map_or_else(
                    || folder.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                let topic = self.settings.stt_project_topic(folder).unwrap_or("");
                self.view.set_stt_project_topic(&name, topic);
            }
            None => self.view.set_stt_project_topic("", ""),
        }
    }

    fn effective_stt_prompt(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        let domain_prompt = self.settings.stt_domain.prompt(self.settings.stt_language);
        if !domain_prompt.is_empty() {
            parts.push(domain_prompt.to_owned());
        }
        if let Some(folder) = self.location.cwd() {
            if let Some(topic) = self.settings.stt_project_topic(folder) {
                parts.push(topic.to_owned());
            }
            // Include the active project's folder name in memory when a domain or topic is active.
            if (!parts.is_empty())
                && let Some(name) = folder.file_name()
            {
                parts.push(format!("Project: {}.", name.to_string_lossy()));
            }
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }

    pub(super) fn choose_stt_engine(&mut self, index: usize) {
        let Some(engine) = self.stt_choices().offered.get(index).copied() else {
            return;
        };
        self.change_settings(settings::Change::SttEngine(engine));
        let choices = self.stt_choices();
        self.view.set_stt_engines(&choices.offered, choices.chosen);
    }

    pub(super) fn set_stt_command(&mut self, command: &str) {
        let trimmed = command.trim().to_owned();
        let kept = (!trimmed.is_empty()).then_some(trimmed);
        let activating_custom = kept.is_some();
        self.change_settings(settings::Change::SttCommand(kept));
        if activating_custom && self.settings.stt_engine != Some(SttEngine::Custom) {
            self.change_settings(settings::Change::SttEngine(SttEngine::Custom));
        }
        self.view
            .set_stt_command(self.settings.stt_command().unwrap_or(""));
        let choices = self.stt_choices();
        self.view.set_stt_engines(&choices.offered, choices.chosen);
    }

    pub(super) fn download_speech_model(&mut self, model: crate::present::SpeechModel) {
        if !self.settings.allow_model_downloads {
            self.view.set_speech_model_status(
                model,
                None,
                Some(
                    "Model downloads are disabled in config.toml (allow_model_downloads = false).",
                ),
            );
            return;
        }
        self.view.set_speech_model_downloading(model, true);
        self.view.seat(Seat::DownloadSpeechModel(model));
    }

    pub(super) fn remove_speech_model(&mut self, model: crate::present::SpeechModel) {
        self.view.set_speech_model_downloading(model, true);
        self.view.seat(Seat::RemoveSpeechModel(model));
    }

    pub(super) fn speech_model_changed(
        &mut self,
        model: crate::present::SpeechModel,
        installed: bool,
        error: Option<&str>,
    ) {
        self.view
            .set_speech_model_status(model, Some(installed), error);
    }

    /// Reads entry `index` aloud, or stops if that entry is already being read.
    pub(super) fn speak_entry(&mut self, index: usize) {
        if !self.settings.tts_enabled {
            return;
        }
        if self
            .speaking
            .is_some_and(|speaking| speaking.entry == index)
        {
            self.stop_speaking();
            return;
        }
        self.speak_entry_inner(index, true);
    }

    /// Reads the last assistant message of the finished turn when TTS and auto-read are enabled.
    pub(super) fn auto_read_last_assistant(&mut self) {
        if !self.settings.tts_enabled || !self.settings.tts_auto_read {
            return;
        }
        if let Some(index) = self.last_turn_assistant_entry() {
            self.speak_entry_inner(index, false);
        }
    }

    /// Stops any utterance in flight.
    pub(super) fn stop_speaking(&mut self) {
        if self.speaking.take().is_some() {
            self.view.set_speaking(None, SpeechState::Idle);
            self.view.seat(Seat::StopSpeaking);
        }
    }

    /// Marks utterance `id` as actively playing audio once the first chunk starts.
    pub(super) fn speech_playing(&mut self, id: SpeechId) {
        if let Some(speaking) = self.speaking
            && speaking.id == id
        {
            self.view
                .set_speaking(Some(speaking.entry), SpeechState::Speaking);
        }
    }

    /// Clears the speaking indicator when utterance `id` finishes on the seat.
    pub(super) fn speech_ended(&mut self, id: SpeechId) {
        if self.speaking.is_some_and(|speaking| speaking.id == id) {
            self.speaking = None;
            self.view.set_speaking(None, SpeechState::Idle);
        }
    }

    /// Starts microphone dictation, or stops recording to transcribe what was spoken.
    pub(super) fn toggle_dictation(&mut self) {
        if !self.settings.stt_enabled {
            return;
        }
        match self.dictation {
            Some(Dictation {
                id,
                state: DictationState::Recording,
            }) => {
                self.dictation = Some(Dictation {
                    id,
                    state: DictationState::Transcribing,
                });
                self.view.set_dictation_state(DictationState::Transcribing);
                self.view.seat(Seat::StopDictation { id });
            }
            Some(Dictation {
                state: DictationState::Transcribing,
                ..
            }) => {}
            None
            | Some(Dictation {
                state: DictationState::Idle,
                ..
            }) => {
                let Some(engine) = self.stt_choices().chosen() else {
                    self.chat.error(
                        "No speech-to-text engine found on PATH. Install whisper-cli or whisper, or set a custom command in Settings."
                            .to_owned(),
                    );
                    return;
                };
                if engine == SttEngine::Custom && self.settings.stt_command().is_none() {
                    self.chat.error(
                        "Set a custom speech-to-text command in Settings before dictating."
                            .to_owned(),
                    );
                    return;
                }
                if self.found_recorder.is_none() {
                    self.chat.error(
                        "No microphone recorder found on PATH (pw-record, parecord, arecord, rec, or ffmpeg)."
                            .to_owned(),
                    );
                    return;
                }
                self.stop_speaking();
                self.next_dictation_id = self.next_dictation_id.next();
                let id = self.next_dictation_id;
                self.dictation = Some(Dictation {
                    id,
                    state: DictationState::Recording,
                });
                self.view.set_dictation_state(DictationState::Recording);
                let prompt = self.effective_stt_prompt();
                self.view.seat(Seat::StartDictation {
                    id,
                    engine,
                    language: self.settings.stt_language,
                    prompt,
                    custom_command: self.settings.stt_command().map(str::to_owned),
                });
            }
        }
    }

    /// Cancels an active dictation session without inserting text.
    pub(super) fn cancel_dictation(&mut self) {
        if self.dictation.take().is_some() {
            self.view.set_dictation_state(DictationState::Idle);
            self.view.seat(Seat::CancelDictation);
        }
    }

    /// Updates the live composer waveform while dictation `id` is actively recording.
    pub(super) fn dictation_levels(&mut self, id: DictationId, levels: Vec<f32>) {
        if self.dictation
            == Some(Dictation {
                id,
                state: DictationState::Recording,
            })
        {
            self.view.set_dictation_levels(levels);
        }
    }

    /// Handles transcribed text (or an error) returning from the desktop seat.
    pub(super) fn dictation_finished(&mut self, id: DictationId, result: Result<String, String>) {
        if !self.dictation.is_some_and(|d| d.id == id) {
            return;
        }
        self.dictation = None;
        self.view.set_dictation_state(DictationState::Idle);
        match result {
            Ok(text) => {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    self.view.command(Command::AppendDraft(trimmed.to_owned()));
                    self.view.focus_composer();
                }
            }
            Err(failure) => {
                self.chat.error(failure);
            }
        }
    }

    fn speak_entry_inner(&mut self, index: usize, report_problem: bool) {
        let Some(entry) = self.chat.entries.get(index) else {
            return;
        };
        let text = tts::spoken_text(entry.copy_text());
        if text.is_empty() {
            if report_problem {
                self.stop_speaking();
            }
            return;
        }
        let Some(engine) = self.tts_choices().chosen() else {
            if report_problem {
                self.chat.error(
                    "No speech engine found on PATH. Install espeak-ng or spd-say, or set a custom command in Settings."
                        .to_owned(),
                );
            }
            return;
        };
        if engine == TtsEngine::Custom && self.settings.tts_command().is_none() {
            if report_problem {
                self.chat.error(
                    "Set a custom speech command in Settings before reading aloud.".to_owned(),
                );
            }
            return;
        }
        self.next_speech_id = self.next_speech_id.next();
        let id = self.next_speech_id;
        self.speaking = Some(Speaking { id, entry: index });
        self.view.set_speaking(Some(index), SpeechState::Preparing);
        self.view.seat(Seat::Speak {
            id,
            text,
            engine,
            language: self.settings.tts_language,
            voice: self.settings.tts_voice().map(str::to_owned),
            custom_command: self.settings.tts_command().map(str::to_owned),
        });
    }

    fn last_turn_assistant_entry(&self) -> Option<usize> {
        for (index, entry) in self.chat.entries.iter().enumerate().rev() {
            if entry.nested {
                continue;
            }
            match &entry.body {
                Body::Assistant(_) => return Some(index),
                Body::User { .. } => return None,
                Body::Info(_)
                | Body::Error(_)
                | Body::Thinking { .. }
                | Body::Tool { .. }
                | Body::Shell { .. }
                | Body::Peer { .. }
                | Body::Compacted { .. }
                | Body::Image(_)
                | Body::TurnEnd(_) => {}
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn tts_choices_prefer_custom_when_command_set_without_kept_engine() {
        let found = vec![Found {
            engine: TtsEngine::EspeakNg,
            program: PathBuf::from("/usr/bin/espeak-ng"),
        }];
        let choices = Choices::of(&found, None, Some("voicevox-cli"));
        assert_eq!(choices.offered, [TtsEngine::EspeakNg, TtsEngine::Custom]);
        assert_eq!(choices.chosen(), Some(TtsEngine::Custom));
    }

    #[test]
    fn tts_choices_keep_explicit_engine_over_custom_command() {
        let found = vec![Found {
            engine: TtsEngine::Say,
            program: PathBuf::from("/usr/bin/say"),
        }];
        let choices = Choices::of(&found, Some(TtsEngine::Say), Some("voicevox-cli"));
        assert_eq!(choices.offered, [TtsEngine::Say, TtsEngine::Custom]);
        assert_eq!(choices.chosen(), Some(TtsEngine::Say));
    }

    #[test]
    fn stt_choices_offer_custom_when_no_builtin_found() {
        let choices = SttChoices::of(&[], None, Some("my-stt"));
        assert_eq!(choices.offered, [SttEngine::Custom]);
        assert_eq!(choices.chosen(), Some(SttEngine::Custom));
    }
}
