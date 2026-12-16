//! The window's callbacks: each sends what was done to the app as an [`Action`], and holds
//! nothing but the way there.

use std::path::PathBuf;

use async_channel::Sender;
use slint::{ComponentHandle, Model as _};

use crate::app::{Action, Event, PermissionMode, SessionTarget};
use crate::cjk::CjkLanguage;
use crate::generated::{
    AppWindow, Appearance, ApprovalDecision, ChangeLayout, ChangeScope, Changes, Clipboard,
    Composer, Focus, HanLanguage, LineBreak, Look, Machines, MarkdownPreview, Nav, Peek,
    PeerMessages, Preferences, PreviewAnnotationKind, PreviewLayout, PreviewMode, Program,
    ProjectSort, Prompt, SendKey, Session, Sessions, Side, SignInWith, Theme, Transcript, Usage,
};
use crate::ids::{RequestId, SessionId};
use crate::ipc::HostedId;
use crate::overview::SessionRef;
use crate::settings::{self, Zoom};

/// A way to the app, for a callback to keep.
#[derive(Clone)]
struct Actions(Sender<Event>);

impl Actions {
    fn send(&self, action: Action) {
        if self.0.try_send(Event::Action(action)).is_err() {
            tracing::debug!("an action after the app stopped");
        }
    }

    /// Makes a callback that sends `action`.
    fn on(&self, action: fn() -> Action) -> impl Fn() + 'static {
        let actions = self.clone();
        move || actions.send(action())
    }

    /// Makes a callback taking a row's index from Slint, which counts in `i32`.
    fn on_index(&self, action: fn(usize) -> Action) -> impl Fn(i32) + 'static {
        let actions = self.clone();
        move |index| match usize::try_from(index) {
            Ok(index) => actions.send(action(index)),
            Err(error) => tracing::debug!(%error, index, "a negative row index"),
        }
    }

    /// Makes a callback taking a row's index and what was typed for it.
    fn on_index_text(
        &self,
        action: fn(usize, String) -> Action,
    ) -> impl Fn(i32, slint::SharedString) + 'static {
        let actions = self.clone();
        move |index, text| match usize::try_from(index) {
            Ok(index) => actions.send(action(index, text.into())),
            Err(error) => tracing::debug!(%error, index, "a negative row index"),
        }
    }

    /// Makes a callback taking two indexes from Slint: a row's, and one within it.
    fn on_indexes(&self, action: fn(usize, usize) -> Action) -> impl Fn(i32, i32) + 'static {
        let actions = self.clone();
        move |outer, inner| match (usize::try_from(outer), usize::try_from(inner)) {
            (Ok(outer), Ok(inner)) => actions.send(action(outer, inner)),
            (Err(error), _) | (_, Err(error)) => {
                tracing::debug!(%error, outer, inner, "a negative row index");
            }
        }
    }

    fn on_text(&self, action: fn(String) -> Action) -> impl Fn(slint::SharedString) + 'static {
        let actions = self.clone();
        move |text| actions.send(action(text.into()))
    }

    /// Makes a callback taking the id of the request it answers.
    fn on_request(
        &self,
        action: fn(RequestId) -> Action,
    ) -> impl Fn(slint::SharedString) + 'static {
        let actions = self.clone();
        move |request| match RequestId::try_from(String::from(request)) {
            Ok(request) => actions.send(action(request)),
            Err(error) => tracing::warn!(%error, "an empty request id from the window"),
        }
    }

    /// Makes a callback taking a session's id, as the lists hold it.
    fn on_session(
        &self,
        action: fn(SessionId) -> Action,
    ) -> impl Fn(slint::SharedString) + 'static {
        let actions = self.clone();
        move |id| match SessionId::try_from(String::from(id)) {
            Ok(id) => actions.send(action(id)),
            Err(error) => tracing::warn!(%error, "a session the lists shouldn't hold"),
        }
    }
}

pub(crate) fn wire(window: &AppWindow, events: &Sender<Event>) {
    let actions = Actions(events.clone());

    let composer = window.global::<Composer>();
    composer.on_send(actions.on_text(Action::Send));
    composer.on_draft_edited(actions.on_text(Action::DraftEdited));
    composer.on_pick_command(actions.on_index(Action::PickCommand));
    composer.on_run_command(actions.on_index(Action::RunCommand));
    composer.on_height_chosen({
        let actions = actions.clone();
        // Zero (or what doesn't fit a `u16`) goes back to fitting the text.
        move |height_px| {
            let kept = u16::try_from(height_px)
                .ok()
                .filter(|height_px| *height_px > 0);
            actions.send(Action::ComposerHeight(kept));
        }
    });
    composer.on_paste_image(actions.on(|| Action::PasteImage));
    composer.on_remove_image(actions.on_index(Action::RemoveImage));
    composer.on_break_line(|text, from, to| break_line(&text, from, to));
    composer.on_toggle_shell(actions.on(|| Action::ToggleShell));
    composer.on_toggle_dictation(actions.on(|| Action::ToggleDictation));
    composer.on_recall_older(actions.on(|| Action::RecallOlder));
    composer.on_recall_newer(actions.on(|| Action::RecallNewer));
    composer.on_edit_queued({
        let actions = actions.clone();
        move |id| {
            if let Ok(prompt) = id.parse::<warte_core::ids::PromptId>() {
                actions.send(Action::EditQueuedPrompt(prompt));
            }
        }
    });
    composer.on_edit_last_queued(actions.on(|| Action::EditLastQueuedPrompt));
    composer.on_save_queued({
        let actions = actions.clone();
        move |id, text| {
            if let Ok(prompt) = id.parse::<warte_core::ids::PromptId>() {
                actions.send(Action::SaveQueuedPrompt(prompt, String::from(text)));
            }
        }
    });
    composer.on_cancel_edit_queued(actions.on(|| Action::CancelEditQueuedPrompt));
    composer.on_cancel_queued({
        let actions = actions.clone();
        move |id| {
            if let Ok(prompt) = id.parse::<warte_core::ids::PromptId>() {
                actions.send(Action::CancelQueuedPrompt(prompt));
            }
        }
    });
    composer.on_restore_queued({
        let actions = actions.clone();
        move |id| {
            if let Ok(prompt) = id.parse::<warte_core::ids::PromptId>() {
                actions.send(Action::RestoreQueuedPrompt(prompt));
            }
        }
    });

    let session = window.global::<Session>();
    session.on_interrupt(actions.on(|| Action::Interrupt));
    session.on_stop_task({
        let actions = actions.clone();
        move |task| match warte_core::external::wire::TaskId::try_from(task.to_string()) {
            Ok(task) => actions.send(Action::StopTask(task)),
            Err(error) => tracing::warn!(%error, %task, "an unknown task to stop"),
        }
    });
    session.on_stop_all_tasks(actions.on(|| Action::StopAllTasks));
    session.on_end_hosted({
        let actions = actions.clone();
        move |hosted| match hosted.parse::<HostedId>() {
            Ok(hosted) => actions.send(Action::EndHosted(hosted)),
            Err(error) => tracing::warn!(%error, %hosted, "an unknown child session to end"),
        }
    });
    session.on_choose_model(actions.on_index(Action::ChooseModel));
    session.on_choose_mode(actions.on_index(Action::ChooseMode));
    session.on_choose_effort(actions.on_index(Action::ChooseEffort));
    session.on_rename(actions.on_text(Action::RenameSession));
    session.on_open_url(actions.on_text(Action::OpenUrl));
    session.on_continue_here(actions.on(|| Action::ContinueHere));
    session.on_go_to_window(actions.on(|| Action::GoToWindow));
    session.on_try_sign_in_again(actions.on(|| Action::TrySignInAgain));
    session.on_dismiss_sign_in(actions.on(|| Action::DismissSignIn));
    session.on_trust_folder(actions.on(|| Action::TrustFolder));
    session.on_start_without_folder_settings(actions.on(|| Action::StartWithoutFolderSettings));
    session.on_trust_for_claude_code(actions.on(|| Action::TrustForClaudeCode));
    session.on_not_for_claude_code(actions.on(|| Action::NotForClaudeCode));
    session.on_show_usage(actions.on(|| Action::ShowUsage));

    let usage = window.global::<Usage>();
    usage.on_close(actions.on(|| Action::HideUsage));
    usage.on_refresh(actions.on(|| Action::RefreshUsage));
    usage.on_select_tab(actions.on_index(Action::SelectUsageTab));
    session.on_open_worktree(actions.on(|| Action::OpenWorktree));
    session.on_open_in_editor(actions.on(|| Action::OpenInEditor));
    session.on_pop_out(actions.on(|| Action::PopOut));
    let theme = window.global::<Theme>();
    theme.on_choose_look({
        let actions = actions.clone();
        move |look| {
            actions.send(Action::ChooseLook(match look {
                Look::Gruvbox => settings::Look::Gruvbox,
                Look::Plain => settings::Look::Plain,
                Look::Catppuccin => settings::Look::Catppuccin,
                Look::TokyoNight => settings::Look::TokyoNight,
                Look::RosePine => settings::Look::RosePine,
                Look::Everforest => settings::Look::Everforest,
                Look::Nord => settings::Look::Nord,
                Look::Modus => settings::Look::Modus,
                Look::ModusColorblind => settings::Look::ModusColorblind,
                Look::BlueTui => settings::Look::BlueTui,
                Look::AmberCrt => settings::Look::AmberCrt,
                Look::Classic95 => settings::Look::Classic95,
            }));
        }
    });
    theme.on_choose_appearance({
        let actions = actions.clone();
        move |appearance| {
            actions.send(Action::ChooseAppearance(match appearance {
                Appearance::Auto => settings::Appearance::Auto,
                Appearance::Dark => settings::Appearance::Dark,
                Appearance::Light => settings::Appearance::Light,
            }));
        }
    });
    session.on_syntax_colours_changed(actions.on(|| Action::RecolourCode));
    window.global::<Preferences>().on_choose_send_key({
        let actions = actions.clone();
        move |key| {
            actions.send(Action::SendWith(match key {
                SendKey::Enter => settings::SendKey::Enter,
                SendKey::CtrlEnter => settings::SendKey::CtrlEnter,
            }));
        }
    });
    window.global::<Preferences>().on_choose_peer_messages({
        let actions = actions.clone();
        move |peer_messages| {
            actions.send(Action::PeerMessages(match peer_messages {
                PeerMessages::AskEachSender => settings::PeerMessages::AskEachSender,
                PeerMessages::LetAllIn => settings::PeerMessages::LetAllIn,
            }));
        }
    });
    window.global::<Preferences>().on_set_notifications({
        let actions = actions.clone();
        move |enabled| actions.send(Action::Notifications(enabled))
    });
    window
        .global::<Preferences>()
        .on_choose_editor(actions.on_index(Action::ChooseEditor));
    window.global::<Preferences>().on_set_tts_enabled({
        let actions = actions.clone();
        move |enabled| actions.send(Action::TtsEnabled(enabled))
    });
    window.global::<Preferences>().on_set_tts_auto_read({
        let actions = actions.clone();
        move |enabled| actions.send(Action::TtsAutoRead(enabled))
    });
    window
        .global::<Preferences>()
        .on_set_tts_reply_in_language({
            let actions = actions.clone();
            move |enabled| actions.send(Action::TtsReplyInLanguage(enabled))
        });
    window
        .global::<Preferences>()
        .on_choose_tts_language(actions.on_index(Action::ChooseTtsLanguage));
    window
        .global::<Preferences>()
        .on_set_tts_voice(actions.on_text(Action::SetTtsVoice));
    window
        .global::<Preferences>()
        .on_choose_tts_engine(actions.on_index(Action::ChooseTtsEngine));
    window
        .global::<Preferences>()
        .on_set_tts_command(actions.on_text(Action::SetTtsCommand));
    window.global::<Preferences>().on_download_tts_model(
        actions.on(|| Action::DownloadSpeechModel(crate::present::SpeechModel::Kokoro)),
    );
    window.global::<Preferences>().on_remove_tts_model(
        actions.on(|| Action::RemoveSpeechModel(crate::present::SpeechModel::Kokoro)),
    );
    window.global::<Preferences>().on_set_stt_enabled({
        let actions = actions.clone();
        move |enabled| actions.send(Action::SttEnabled(enabled))
    });
    window.global::<Preferences>().on_choose_stt_language({
        let actions = actions.clone();
        move |index| {
            if let Some(&language) = usize::try_from(index)
                .ok()
                .and_then(|i| crate::tts::SpeechLanguage::ALL.get(i))
            {
                actions.send(Action::ChooseSttLanguage(language));
            }
        }
    });
    window.global::<Preferences>().on_choose_stt_domain({
        let actions = actions.clone();
        move |index| {
            if let Some(&domain) = usize::try_from(index)
                .ok()
                .and_then(|i| crate::stt::SttDomain::ALL.get(i))
            {
                actions.send(Action::ChooseSttDomain(domain));
            }
        }
    });
    window
        .global::<Preferences>()
        .on_set_stt_project_topic(actions.on_text(Action::SetSttProjectTopic));
    window
        .global::<Preferences>()
        .on_choose_stt_engine(actions.on_index(Action::ChooseSttEngine));
    window
        .global::<Preferences>()
        .on_set_stt_command(actions.on_text(Action::SetSttCommand));
    window.global::<Preferences>().on_download_stt_model(
        actions.on(|| Action::DownloadSpeechModel(crate::present::SpeechModel::Whisper)),
    );
    window.global::<Preferences>().on_remove_stt_model(
        actions.on(|| Action::RemoveSpeechModel(crate::present::SpeechModel::Whisper)),
    );
    window
        .global::<Preferences>()
        .on_load_doctor(actions.on(|| Action::LoadDoctor));
    window
        .global::<Preferences>()
        .on_open_config(actions.on(|| Action::OpenConfig));
    window
        .global::<Preferences>()
        .on_shut_down(actions.on(|| Action::ShutDown));

    let machines = window.global::<Machines>();
    machines.on_open(actions.on(|| Action::OpenMachines));
    machines.on_connect(actions.on_text(Action::ConnectMachine));
    machines.on_connect_local(actions.on(|| Action::ConnectLocalMachine));
    machines.on_rename_server({
        let actions = actions.clone();
        move |from, to| {
            actions.send(Action::RenameMachine {
                from: from.into(),
                to: to.into(),
            });
        }
    });
    machines.on_forget_server(actions.on_text(Action::ForgetMachine));
    machines.on_scan_bluetooth(actions.on(|| Action::ScanBluetooth));
    machines.on_open_bluetooth_settings(actions.on(|| Action::OpenBluetoothSettings));
    machines.on_pair_machine({
        let actions = actions.clone();
        move |target, code, name| {
            actions.send(Action::PairMachine {
                target: target.into(),
                code: code.into(),
                name: name.into(),
            });
        }
    });
    machines.on_load_devices(actions.on(|| Action::LoadDevices));
    machines.on_forget_device(actions.on_index(Action::ForgetDevice));
    machines.on_request_invite(actions.on(|| Action::RequestInvite));
    machines.on_clear_invite(actions.on(|| Action::ClearInvite));
    machines.on_copy_address(actions.on_text(Action::CopyAddress));
    machines.on_refresh(actions.on(|| Action::RefreshMachines));
    window.global::<Preferences>().on_choose_han_language({
        let actions = actions.clone();
        move |language| {
            actions.send(Action::HanLanguage(match language {
                HanLanguage::Japanese => CjkLanguage::Japanese,
                HanLanguage::SimplifiedChinese => CjkLanguage::SimplifiedChinese,
                HanLanguage::TraditionalChinese => CjkLanguage::TraditionalChinese,
                HanLanguage::Korean => CjkLanguage::Korean,
            }));
        }
    });
    session.on_zoom({
        let actions = actions.clone();
        move |direction| {
            let zoom = match direction.signum() {
                1 => Zoom::In,
                -1 => Zoom::Out,
                _ => Zoom::Reset,
            };
            actions.send(Action::Zoom(zoom));
        }
    });

    let side = window.global::<Side>();
    side.on_ask(actions.on_text(Action::AskSide));
    side.on_toggle(actions.on(|| Action::ToggleSide));
    side.on_dismiss(actions.on(|| Action::DismissSide));
    side.on_copy(actions.on_index(Action::CopySide));
    side.on_to_conversation(actions.on(|| Action::SideToConversation));
    side.on_branch(actions.on(|| Action::BranchSide));

    let peek = window.global::<Peek>();
    peek.on_follow({
        let actions = actions.clone();
        move |task| match warte_core::external::wire::TaskId::try_from(task.to_string()) {
            Ok(task) => actions.send(Action::OpenPeek(task)),
            Err(error) => tracing::warn!(%error, %task, "an unknown task to follow"),
        }
    });
    peek.on_follow_hosted({
        let actions = actions.clone();
        move |hosted| match hosted.parse::<HostedId>() {
            Ok(hosted) => actions.send(Action::OpenHostedPeek(hosted)),
            Err(error) => tracing::warn!(%error, %hosted, "an unknown child session to follow"),
        }
    });
    peek.on_open_session(actions.on(|| Action::OpenPeekedSession));
    peek.on_close(actions.on(|| Action::ClosePeek));

    let changes = window.global::<Changes>();
    changes.on_show(actions.on(|| Action::ShowChanges));
    changes.on_close(actions.on(|| Action::CloseChanges));
    changes.on_choose_scope({
        let actions = actions.clone();
        move |scope| {
            actions.send(Action::ChangesScope(match scope {
                ChangeScope::Turn => crate::changes::Scope::Turn,
                ChangeScope::SinceLooked => crate::changes::Scope::SinceLooked,
                ChangeScope::Session => crate::changes::Scope::Session,
            }));
        }
    });
    changes.on_choose_layout({
        let actions = actions.clone();
        move |layout| {
            actions.send(Action::ChangesLayout(match layout {
                ChangeLayout::Folders => crate::changes::Layout::Folders,
                ChangeLayout::Recent => crate::changes::Layout::Recent,
            }));
        }
    });
    changes.on_select(actions.on_index(Action::SelectChangedFile));
    changes.on_toggle_reviewed(actions.on(|| Action::ToggleReviewed));
    changes.on_edit_comment(actions.on_index(Action::EditLineComment));
    changes.on_set_comment(actions.on_index_text(Action::SetLineComment));
    changes.on_cancel_comment(actions.on(|| Action::CancelLineComment));
    changes.on_send_comments(actions.on(|| Action::SendLineComments));
    changes.on_preview_markdown(actions.on(|| Action::PreviewChangedMarkdown));

    let sessions = window.global::<Sessions>();
    let new_session_action = |program| {
        use crate::provider::{Backend, SignInWith};
        let (backend, sign_in) = match program {
            Program::Claude => (Backend::Claude, SignInWith::Account),
            Program::ClaudeApiKey => (Backend::Claude, SignInWith::ApiKey),
            Program::Agy => (Backend::Agy, SignInWith::Account),
            Program::Opencode => (Backend::Opencode, SignInWith::Account),
            Program::Cursor => (Backend::Cursor, SignInWith::Account),
        };
        Action::NewSession(backend, sign_in)
    };
    sessions.on_new_session({
        let actions = actions.clone();
        move |program| actions.send(new_session_action(program))
    });
    sessions.on_new_session_in_project({
        let actions = actions.clone();
        move |program| {
            use crate::provider::{Backend, SignInWith};
            let (backend, sign_in) = match program {
                Program::Claude => (Backend::Claude, SignInWith::Account),
                Program::ClaudeApiKey => (Backend::Claude, SignInWith::ApiKey),
                Program::Agy => (Backend::Agy, SignInWith::Account),
                Program::Opencode => (Backend::Opencode, SignInWith::Account),
                Program::Cursor => (Backend::Cursor, SignInWith::Account),
            };
            actions.send(Action::NewSessionInProject(backend, sign_in));
        }
    });
    sessions.on_open(actions.on_session(Action::OpenSession));
    sessions.on_open_folder(actions.on_session(Action::OpenSessionFolder));
    sessions.on_open_in_editor(actions.on_session(Action::OpenSessionInEditor));
    sessions.on_end(actions.on_session(Action::EndSession));
    sessions.on_toggle_older(actions.on(|| Action::ToggleOlderSessions));
    sessions.on_clean_up({
        let actions = actions.clone();
        move |program| {
            use crate::provider::Backend;
            let backend = match program {
                Program::Claude | Program::ClaudeApiKey => Backend::Claude,
                Program::Agy => Backend::Agy,
                Program::Opencode => Backend::Opencode,
                Program::Cursor => Backend::Cursor,
            };
            actions.send(Action::CleanUpSessions(backend));
        }
    });
    sessions.on_request_delete(actions.on_session(Action::RequestDeleteSession));
    sessions.on_confirm_delete(actions.on(|| Action::ConfirmDeleteSession));
    sessions.on_cancel_delete(actions.on(|| Action::CancelDeleteSession));
    sessions.on_continue_with({
        let actions = actions.clone();
        move |sign_in| {
            actions.send(Action::ContinueWith(Some(match sign_in {
                SignInWith::Account => crate::provider::SignInWith::Account,
                SignInWith::ApiKey => crate::provider::SignInWith::ApiKey,
            })));
        }
    });
    sessions.on_cancel_continue(actions.on(|| Action::ContinueWith(None)));
    sessions.on_new_api_key_session(
        actions.on_text(|model| {
            Action::NewApiKeySession(Some(model).filter(|model| !model.is_empty()))
        }),
    );
    let preferences = window.global::<Preferences>();
    preferences.on_store_api_key({
        let actions = actions.clone();
        move |text| {
            actions.send(Action::StoreApiKey(crate::app::PastedKey::new(
                text.as_str(),
            )));
        }
    });
    preferences.on_remove_api_key(actions.on(|| Action::RemoveApiKey));
    preferences.on_set_new_projects_in(actions.on_text(Action::SetNewProjectsIn));
    preferences.on_browse_new_projects_in(actions.on(|| Action::BrowseNewProjectsIn));
    preferences.on_load_program_defaults(actions.on(|| Action::LoadProgramDefaults));
    preferences.on_choose_default_model({
        let actions = actions.clone();
        move |program, index| {
            let Ok(index) = usize::try_from(index) else {
                return;
            };
            let backend = match program {
                Program::Claude | Program::ClaudeApiKey => crate::provider::Backend::Claude,
                Program::Agy => crate::provider::Backend::Agy,
                Program::Opencode => crate::provider::Backend::Opencode,
                Program::Cursor => crate::provider::Backend::Cursor,
            };
            actions.send(Action::SetProgramDefaultModel { backend, index });
        }
    });
    preferences.on_choose_default_mode({
        let actions = actions.clone();
        move |program, index| {
            let Ok(index) = usize::try_from(index) else {
                return;
            };
            let backend = match program {
                Program::Claude | Program::ClaudeApiKey => crate::provider::Backend::Claude,
                Program::Agy => crate::provider::Backend::Agy,
                Program::Opencode => crate::provider::Backend::Opencode,
                Program::Cursor => crate::provider::Backend::Cursor,
            };
            actions.send(Action::SetProgramDefaultMode { backend, index });
        }
    });

    let nav = window.global::<Nav>();
    nav.on_open_start(actions.on(|| Action::OpenStart));
    nav.on_open_project_page(actions.on_text(|folder| Action::EnterProject(PathBuf::from(folder))));
    nav.on_jump_to({
        let actions = actions.clone();
        // The presenter gave each item its folder, its session's id, and the daemon's id for
        // it if the daemon runs it; one whose session id doesn't read opens its project.
        move |folder, session, hosted| {
            let folder = PathBuf::from(String::from(folder));
            let Ok(session) = SessionId::try_from(String::from(session)) else {
                actions.send(Action::EnterProject(folder));
                return;
            };
            let opens = match hosted.parse::<HostedId>() {
                Ok(hosted) => SessionRef::Hosted { hosted, session },
                Err(_) => SessionRef::Session(session),
            };
            actions.send(Action::JumpTo(SessionTarget { folder, opens }));
        }
    });
    nav.on_answer_waiting({
        let actions = actions.clone();
        move |hosted, request_id, digest, decision| {
            let Ok(hosted) = hosted.parse::<HostedId>() else {
                tracing::warn!(%hosted, "an answer for an unknown hosted session");
                return;
            };
            let decision = match decision {
                ApprovalDecision::AllowOnce => crate::ipc::ApprovalDecision::AllowOnce,
                ApprovalDecision::AllowAlways => crate::ipc::ApprovalDecision::AllowAlways,
                ApprovalDecision::Reject => crate::ipc::ApprovalDecision::Reject,
            };
            let Ok(request_id) = RequestId::try_from(String::from(request_id)) else {
                tracing::warn!("an empty request id from the needs-you popover");
                return;
            };
            let Ok(digest) = String::from(digest).parse::<crate::ipc::ApprovalDigest>() else {
                tracing::warn!("an invalid approval digest from the needs-you popover");
                return;
            };
            actions.send(Action::AnswerWaiting {
                hosted,
                request_id,
                digest,
                decision,
            });
        }
    });
    nav.on_next_waiting(actions.on(|| Action::NextWaiting));
    nav.on_back(actions.on(|| Action::Back));
    nav.on_browse_new_project_parent(actions.on(|| Action::BrowseNewProjectParent));
    nav.on_create_project({
        let actions = actions.clone();
        move |parent, name| {
            actions.send(Action::CreateProject {
                parent: parent.into(),
                name: name.into(),
            });
        }
    });
    nav.on_clear_new_project_error(actions.on(|| Action::ClearNewProjectError));
    nav.on_filter_cards(|cards, query| {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return cards;
        }
        let filtered: Vec<_> = cards
            .iter()
            .filter(|card| {
                card.name.to_lowercase().contains(&needle)
                    || card.shown.to_lowercase().contains(&needle)
                    || card.last_said.to_lowercase().contains(&needle)
            })
            .collect();
        slint::ModelRc::new(slint::VecModel::from(filtered))
    });
    nav.on_filter_switcher(|items, query| {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return items;
        }
        let filtered: Vec<_> = items
            .iter()
            .filter(|item| {
                item.title.to_lowercase().contains(&needle)
                    || item.project_name.to_lowercase().contains(&needle)
                    || item.detail.to_lowercase().contains(&needle)
            })
            .collect();
        slint::ModelRc::new(slint::VecModel::from(filtered))
    });
    // Checked by the daemon, while the dialog stays open: what is wrong is said there, with the
    // path still in its field to correct (`View::set_project_problem`).
    sessions.on_open_project(actions.on_text(Action::OpenProject));
    sessions.on_browse_project(actions.on(|| Action::BrowseProject));
    sessions.on_refresh_projects(actions.on(|| Action::ListProjects));
    sessions.on_filter_edited(actions.on_text(Action::FilterSessions));

    nav.on_use_usual_look(actions.on(|| Action::UseUsualLook));
    nav.on_dismiss_notice(actions.on(|| Action::DismissNotice));
    nav.on_toggle_pin_project(
        actions.on_text(|path| Action::TogglePinProject(PathBuf::from(path))),
    );
    nav.on_toggle_hide_project(
        actions.on_text(|path| Action::ToggleHideProject(PathBuf::from(path))),
    );
    nav.on_remove_project(actions.on_text(|path| Action::RemoveProject(PathBuf::from(path))));
    nav.on_close_session(actions.on_session(Action::CloseSession));
    nav.on_set_project_sort({
        let actions = actions.clone();
        move |sort| {
            actions.send(Action::SetProjectSort(match sort {
                ProjectSort::PinnedFirst => settings::ProjectSort::PinnedFirst,
                ProjectSort::Recent => settings::ProjectSort::Recent,
            }));
        }
    });
    nav.on_toggle_show_hidden_projects(actions.on(|| Action::ToggleShowHiddenProjects));
    nav.on_toggle_show_all_projects(actions.on(|| Action::ToggleShowAllProjects));
    nav.on_start_filter_edited(actions.on_text(Action::FilterStartProjects));

    let transcript = window.global::<Transcript>();
    transcript.on_toggle(actions.on_index(Action::Toggle));
    transcript.on_toggle_group(actions.on_index(Action::ToggleRun));
    transcript.on_copy_entry(actions.on_index(Action::CopyEntry));
    transcript.on_preview_entry(actions.on_index(Action::PreviewEntry));
    transcript.on_speak_entry(actions.on_index(Action::SpeakEntry));
    transcript.on_stop_speaking(actions.on(|| Action::StopSpeaking));

    let preview = window.global::<MarkdownPreview>();
    preview.on_close(actions.on(|| Action::CloseMarkdownPreview));
    preview.on_set_layout({
        let actions = actions.clone();
        move |layout| {
            let layout = match layout {
                PreviewLayout::Popout => warte_core::present::model::PreviewLayout::Popout,
                PreviewLayout::Docked => warte_core::present::model::PreviewLayout::Docked,
                PreviewLayout::Full => warte_core::present::model::PreviewLayout::Full,
            };
            actions.send(Action::SetPreviewLayout(layout));
        }
    });
    preview.on_set_mode({
        let actions = actions.clone();
        move |mode| {
            let mode = match mode {
                PreviewMode::Rendered => warte_core::present::model::PreviewMode::Rendered,
                PreviewMode::Source => warte_core::present::model::PreviewMode::Source,
                PreviewMode::Diff => warte_core::present::model::PreviewMode::Diff,
            };
            actions.send(Action::SetPreviewMode(mode));
        }
    });
    preview.on_select_section({
        let actions = actions.clone();
        move |index, extend| {
            if let Ok(index) = usize::try_from(index) {
                actions.send(Action::SelectPreviewSection { index, extend });
            }
        }
    });
    preview.on_select_heading_section({
        let actions = actions.clone();
        move |section_index| {
            if let Ok(section_index) = usize::try_from(section_index) {
                actions.send(Action::SelectPreviewHeadingSection {
                    section_index,
                    start_kind: None,
                });
            }
        }
    });
    preview.on_annotate_heading_section({
        let actions = actions.clone();
        move |section_index, kind| {
            if let Ok(section_index) = usize::try_from(section_index) {
                actions.send(Action::SelectPreviewHeadingSection {
                    section_index,
                    start_kind: Some(annotation_kind_from_slint(kind)),
                });
            }
        }
    });
    preview.on_annotate_selection({
        let actions = actions.clone();
        move |owner, selected, kind| {
            actions.send(Action::AnnotatePreviewSelection {
                owner: owner.into(),
                selected: selected.into(),
                kind: annotation_kind_from_slint(kind),
            });
        }
    });
    preview.on_annotate_source_selection({
        let actions = actions.clone();
        move |anchor, cursor, kind| {
            if let (Ok(anchor), Ok(cursor)) = (usize::try_from(anchor), usize::try_from(cursor)) {
                actions.send(Action::AnnotatePreviewSourceSelection {
                    anchor,
                    cursor,
                    kind: annotation_kind_from_slint(kind),
                });
            }
        }
    });
    preview.on_clear_range(actions.on(|| Action::ClearPreviewRange));
    preview.on_start_annotation({
        let actions = actions.clone();
        move |index, kind| {
            let section = usize::try_from(index).ok();
            actions.send(Action::StartPreviewAnnotation {
                section,
                kind: annotation_kind_from_slint(kind),
            });
        }
    });
    preview.on_set_draft_kind({
        let actions = actions.clone();
        move |kind| {
            actions.send(Action::SetPreviewDraftKind(annotation_kind_from_slint(
                kind,
            )));
        }
    });
    preview.on_save_new_annotation(actions.on_text(Action::SaveNewPreviewAnnotation));
    preview.on_cancel_annotation(actions.on(|| Action::CancelPreviewAnnotation));
    preview.on_edit_annotation(actions.on_index(Action::EditPreviewAnnotation));
    preview.on_update_annotation({
        let actions = actions.clone();
        move |index, kind, text| {
            if let Ok(index) = usize::try_from(index) {
                actions.send(Action::UpdatePreviewAnnotation {
                    index,
                    kind: annotation_kind_from_slint(kind),
                    text: text.into(),
                });
            }
        }
    });
    preview.on_remove_annotation(actions.on_index(Action::RemovePreviewAnnotation));
    preview.on_flag_lock_violations(actions.on(|| Action::FlagPreviewLockViolations));
    preview.on_insert_comments(actions.on(|| Action::InsertPreviewComments));
    preview.on_send_comments(actions.on(|| Action::SendPreviewComments));

    let prompt = window.global::<Prompt>();
    prompt.on_allow(actions.on_request(Action::Allow));
    prompt.on_allow_always(actions.on_request(Action::AllowAlways));
    prompt.on_deny({
        let actions = actions.clone();
        move |request, feedback| match RequestId::try_from(String::from(request)) {
            Ok(request) => actions.send(Action::Deny {
                request,
                feedback: feedback.into(),
            }),
            Err(error) => tracing::warn!(%error, "an empty request id from prompt deny"),
        }
    });
    prompt.on_answer(actions.on_request(Action::AnswerQuestions));
    prompt.on_edit_comment(actions.on_index(Action::EditComment));
    prompt.on_cancel_comment(actions.on(|| Action::CancelComment));
    prompt.on_toggle_option(
        actions.on_indexes(|question, option| Action::ToggleOption { question, option }),
    );
    prompt
        .on_set_other(actions.on_index_text(|question, text| Action::SetOther { question, text }));
    prompt
        .on_set_notes(actions.on_index_text(|question, text| Action::SetNotes { question, text }));
    prompt.on_set_comment(
        actions.on_index_text(|section, text| Action::SetComment { section, text }),
    );
    prompt.on_approve_plan({
        let actions = actions.clone();
        move |request, accept_edits, overall| {
            let Ok(request) = RequestId::try_from(String::from(request)) else {
                tracing::warn!("an empty request id from plan approval");
                return;
            };
            let mode = if accept_edits {
                PermissionMode::AcceptEdits
            } else {
                PermissionMode::Default
            };
            actions.send(Action::ApprovePlan {
                request,
                mode,
                overall: overall.into(),
            });
        }
    });

    window
        .global::<Clipboard>()
        .on_copy(actions.on_text(Action::Copy));

    // An area fence sends the focus round (see `AreaFence`): from the fence it moved to, a Tab
    // (or Shift+Tab) goes on into the area, once the focus event at hand is done.
    let weak = window.as_weak();
    window.global::<Focus>().on_step(move |forward| {
        let weak = weak.clone();
        slint::Timer::single_shot(std::time::Duration::ZERO, move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            let key = if forward {
                slint::platform::Key::Tab
            } else {
                slint::platform::Key::Backtab
            };
            let text = slint::SharedString::from(key);
            window
                .window()
                .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
            window
                .window()
                .dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
            window.global::<Focus>().set_going_round(false);
        });
    });

    // Closing ends the process first (it gets a moment to tidy up), then the event loop.
    window.window().on_close_requested(move || {
        actions.send(Action::Quit);
        slint::CloseRequestResponse::HideWindow
    });
}

fn annotation_kind_from_slint(kind: PreviewAnnotationKind) -> warte_core::plan::AnnotationKind {
    match kind {
        PreviewAnnotationKind::Comment => warte_core::plan::AnnotationKind::Comment,
        PreviewAnnotationKind::Replace => warte_core::plan::AnnotationKind::Replace,
        PreviewAnnotationKind::Remove => warte_core::plan::AnnotationKind::Remove,
        PreviewAnnotationKind::Keep => warte_core::plan::AnnotationKind::Keep,
    }
}

/// Puts a line break in `text` in place of what lies between the byte offsets `from` and `to`,
/// as the text box gives them, and returns it with the caret's offset after the break. An
/// offset outside the text or inside a character moves to the boundary before it.
fn break_line(text: &str, from: i32, to: i32) -> LineBreak {
    let at = |offset: i32| text.floor_char_boundary(usize::try_from(offset).unwrap_or(0));
    let (start, end) = (at(from.min(to)), at(from.max(to)));
    let mut broken = String::with_capacity(text.len() + 1);
    broken.push_str(text.get(..start).unwrap_or(text));
    broken.push('\n');
    broken.push_str(text.get(end..).unwrap_or(""));
    LineBreak {
        text: broken.into(),
        caret: i32::try_from(start + 1).unwrap_or(i32::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn broken(text: &str, from: i32, to: i32) -> (String, i32) {
        let LineBreak { text, caret } = break_line(text, from, to);
        (text.into(), caret)
    }

    #[test]
    fn a_line_break_replaces_the_selection_at_the_caret() {
        assert_eq!(broken("ab", 1, 1), ("a\nb".to_owned(), 2));
        assert_eq!(broken("abcd", 3, 1), ("a\nd".to_owned(), 2));
        assert_eq!(broken("", 0, 0), ("\n".to_owned(), 1));
        // 今 is three bytes: an offset inside it goes before it.
        assert_eq!(broken("今日", 4, 4), ("今\n日".to_owned(), 4));
        assert_eq!(broken("今日", 2, 2), ("\n今日".to_owned(), 1));
        assert_eq!(broken("ab", 99, -5), ("\n".to_owned(), 1));
    }
}
