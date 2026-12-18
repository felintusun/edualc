//! The composer: sending a draft or a shell command, slash commands, and stepping through
//! earlier prompts.

use crate::chat::Body;
use crate::decode::Picture;
use crate::external::wire;
use crate::ids::PromptId;
use crate::present::{Command, Frontend, Menu};

use super::{App, Doing, LimitWait, SentPrompt, SignIn, TrustGate};

/// Where the composer is among the session's prompts, as Up and Down step through them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) enum Recall {
    /// The draft is the user's own.
    #[default]
    Writing,
    /// The draft is prompt `index` of the session's, oldest first; `draft` is what was
    /// written before, given back once Down steps past the newest.
    Recalled { index: usize, draft: String },
}

/// What Down puts in the draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Recalled {
    /// The session's prompt at this index.
    Prompt(usize),
    /// What was being written before Up.
    Draft(String),
}

impl Recall {
    /// Steps back among `count` prompts, with `draft` in the composer, and returns the prompt to
    /// show if there is an older one.
    pub(super) fn older(&mut self, count: usize, draft: &str) -> Option<usize> {
        let (index, kept) = match self {
            Self::Writing => (count.checked_sub(1)?, draft.to_owned()),
            Self::Recalled { index, draft } => (index.checked_sub(1)?, draft.clone()),
        };
        *self = Self::Recalled { index, draft: kept };
        Some(index)
    }

    /// Steps forward among `count` prompts and returns the next one, or past the newest the
    /// draft from before; `None` unless a prompt is recalled.
    pub(super) fn newer(&mut self, count: usize) -> Option<Recalled> {
        let Self::Recalled { index, draft } = std::mem::take(self) else {
            return None;
        };
        let next = index.saturating_add(1);
        if next < count {
            *self = Self::Recalled { index: next, draft };
            Some(Recalled::Prompt(next))
        } else {
            Some(Recalled::Draft(draft))
        }
    }

    /// Returns whether Up has an older prompt to bring, among `count`.
    pub(super) fn has_older(&self, count: usize) -> bool {
        match self {
            Self::Writing => count > 0,
            Self::Recalled { index, .. } => *index > 0,
        }
    }
}

impl<F: Frontend> App<F> {
    pub(super) fn send(&mut self, text: &str) {
        let text = normalized(text.trim());
        let text = text.as_ref();
        if text.is_empty() && self.column.attached.is_empty() {
            return;
        }
        // Nothing runs before the folder is trusted: the prompt waits in the composer.
        if !matches!(self.column.trust_gate, TrustGate::Open) {
            self.wait_for_trust(text);
            return;
        }
        // In the terminal these start over; the CLI behind a pipe doesn't.
        if matches!(text, "/clear" | "/new") {
            self.put_draft("");
            self.new_session(self.column.status.backend, self.column.status.sign_in_with);
            return;
        }
        // Claude Code asks for this, but only its terminal has it.
        if text == "/login" {
            self.put_draft("");
            self.column.status.sign_in = SignIn::Asked;
            return;
        }
        // The terminal's `/btw` takes over the input; here it asks beside the conversation.
        if let Some(question) = text.strip_prefix("/btw")
            && (question.is_empty() || question.starts_with(char::is_whitespace))
        {
            self.put_draft("");
            self.ask_side(question);
            return;
        }
        if self.column.watch.is_some() {
            return;
        }
        // Named here, so the window's lists take the name at once.
        if let Some(title) = text.strip_prefix("/rename")
            && (title.is_empty() || title.starts_with(char::is_whitespace))
            && self.column.status.capabilities().rename
        {
            self.put_draft("");
            if title.trim().is_empty() {
                self.view.command(Command::AskRename);
            } else {
                self.rename_session(title);
            }
            return;
        }
        // Behind a pipe these print their usage; the terminal opens a picker, as the menus do.
        if text == "/model" {
            self.put_draft("");
            self.view.open_menu(Menu::Model);
            return;
        }
        if let Some(argument) = text.strip_prefix("/effort")
            && (argument.is_empty() || argument.starts_with(char::is_whitespace))
            && self.column.status.capabilities().effort
        {
            let argument = argument.trim();
            if argument.is_empty() {
                self.put_draft("");
                self.open_effort_menu();
                return;
            }
            let offered = self
                .column
                .status
                .effort_levels()
                .iter()
                .find(|level| level.to_string().eq_ignore_ascii_case(argument))
                .cloned();
            if let Some(level) = offered {
                self.put_draft("");
                self.set_effort(level);
                return;
            }
            // `/effort auto` and others the menu doesn't offer: Claude Code sets them itself.
            self.column.status.effort_stale = true;
        }
        // The window empties the composer as it sends, so a prompt that isn't sent goes back
        // into it.
        if !self.column.asks.is_empty() {
            self.put_draft(text);
            self.column.chat.info("Answer the question above first.");
            self.view.scroll_to_end();
            return;
        }
        if let Some(command) = shell_command(text) {
            if !self.column.status.capabilities().inline_shell {
                self.put_draft(text);
                self.column.chat.info(format!(
                    "{} doesn't run shell commands.",
                    self.column.status.backend.agent()
                ));
                self.view.scroll_to_end();
                return;
            }
            self.put_draft("");
            self.run_shell(text, command.trim());
            return;
        }
        self.put_draft("");
        // Sent past the card on how to sign in: the process running can't take up a new sign-in.
        if self.column.status.sign_in.waits_for_user() && !self.under_way() {
            self.column.status.sign_in = SignIn::Unknown;
            self.stop();
        }
        // A process starts if none runs; while one can't yet (its folder's trust is still read,
        // or asked about), the prompt waits in the composer.
        if !self.ensure_process() {
            self.wait_for_trust(text);
            return;
        }
        let images = std::mem::take(&mut self.column.attached);
        self.view.render_attached(&self.column.attached);
        let prompt = PromptId::new_random();
        let queued = self.under_way();
        if queued {
            self.column.chat.queue_user(prompt, text, images.clone());
        } else {
            self.column.chat.user_images(&images);
            if !text.is_empty() {
                self.column.chat.send_user(prompt, text);
                self.show_recall();
            }
        }
        self.column.last_prompt = Some(SentPrompt {
            text: text.to_owned(),
            images: images.clone(),
        });
        // Until Claude Code names the session, its first prompt does.
        if self.column.status.title.is_none()
            && let Some(title) = provisional_title(text)
        {
            self.column.status.title = Some(title.to_owned());
        }
        self.start_turn(prompt, &images, text, !queued);
    }

    /// Hands a prompt to the running process, which starts a turn with it.
    pub(super) fn start_turn(
        &mut self,
        prompt: PromptId,
        images: &[Picture],
        text: &str,
        scroll: bool,
    ) {
        // The user goes on themselves, or the wait is over.
        self.column.status.limit_wait = LimitWait::Idle;
        self.column.status.turns.sent(prompt);
        self.column.status.doing = Doing::Starting;
        if std::mem::take(&mut self.column.status.tasks_left_running) {
            self.redraw.tasks = true;
        }
        self.start_listening();
        let shell_rows = std::mem::take(&mut self.column.shell_rows);
        self.write(|process| process.prompt(prompt, &shell_rows, images, text));
        self.keep_open();
        if scroll {
            self.view.scroll_to_end();
        }
    }

    /// Opens inline editing for a queued ACP prompt.
    pub(super) fn edit_queued_prompt(&mut self, prompt: PromptId) {
        if self.column.watch.is_some() || !self.column.status.capabilities().editable_queue {
            return;
        }
        self.column.chat.start_edit_queued(prompt);
    }

    /// Opens inline editing for the newest editable queued ACP prompt, if any.
    pub(super) fn edit_last_queued_prompt(&mut self) {
        if self.column.watch.is_some() || !self.column.status.capabilities().editable_queue {
            return;
        }
        if let Some(prompt) = self.column.chat.last_editable_queued() {
            self.column.chat.start_edit_queued(prompt);
        }
    }

    /// Closes inline editing for a queued ACP prompt without changing it and returns focus to
    /// the composer.
    pub(super) fn cancel_edit_queued_prompt(&mut self) {
        if self.column.chat.cancel_edit_queued() {
            self.view.focus_composer();
        }
    }

    /// Sends an edit for a queued ACP prompt; the dock updates once the ACP adapter confirms it
    /// was still queued.
    pub(super) fn save_queued_prompt(&mut self, prompt: PromptId, text: &str) {
        if self.column.watch.is_some() || !self.column.status.capabilities().editable_queue {
            self.cancel_edit_queued_prompt();
            return;
        }
        let trimmed = normalized(text.trim());
        let trimmed = trimmed.as_ref();
        if trimmed.is_empty() {
            self.cancel_queued_prompt(prompt);
            return;
        }
        let Some(current) = self.column.chat.editable_queued(prompt) else {
            self.cancel_edit_queued_prompt();
            return;
        };
        if trimmed == current {
            self.cancel_edit_queued_prompt();
            return;
        }
        let updated = trimmed.to_owned();
        self.cancel_edit_queued_prompt();
        self.write(|process| process.edit_queued(prompt, updated));
    }

    /// Cancels a queued ACP prompt before the agent picks it up, or dismisses a not-sent item.
    pub(super) fn cancel_queued_prompt(&mut self, prompt: PromptId) {
        if self.column.watch.is_some() {
            return;
        }
        let was_editing = self.column.chat.editing_queued == Some(prompt);
        let is_pending = self.column.chat.editable_queued(prompt).is_some();
        if is_pending && !self.column.status.capabilities().editable_queue {
            return;
        }
        let send_cancel = self.column.chat.begin_cancel_queued(prompt);
        if was_editing {
            self.view.focus_composer();
        }
        if send_cancel {
            self.write(|process| process.cancel_queued(prompt));
        }
    }

    /// Moves a not-sent prompt (or a cancellable ACP queued prompt) and its attached images back
    /// into the composer draft.
    pub(super) fn restore_queued_prompt(&mut self, prompt: PromptId) {
        if self.column.watch.is_some() {
            return;
        }
        let is_pending = self.column.chat.editable_queued(prompt).is_some();
        if is_pending && !self.column.status.capabilities().editable_queue {
            return;
        }
        let Some((text, images, send_cancel)) = self.column.chat.take_for_restore(prompt) else {
            return;
        };
        if !images.is_empty() {
            self.column.attached.extend(images);
            self.view.render_attached(&self.column.attached);
        }
        if !text.is_empty() {
            let draft = self.view.draft();
            let merged = if draft.trim().is_empty() {
                text
            } else {
                format!("{draft}\n{text}")
            };
            self.put_draft(&merged);
        }
        self.view.focus_composer();
        if send_cancel {
            self.write(|process| process.cancel_queued(prompt));
        }
    }

    /// Runs a `!` command, as in the terminal. Claude Code runs it beside the conversation and
    /// replays its echo and then its output, which the conversation shows as they come. Images
    /// attached stay for the next prompt.
    pub(super) fn run_shell(&mut self, written: &str, command: &str) {
        if command.is_empty() {
            return;
        }
        // Claude Code runs one at a time and would refuse this; it waits in the composer.
        if self.column.chat.shell_running() {
            self.put_draft(written);
            self.column.chat.info("A shell command is still running.");
            self.view.scroll_to_end();
            return;
        }
        if !self.ensure_process() {
            self.put_draft(written);
            return;
        }
        self.write(|process| process.run_shell(command));
        self.keep_open();
        self.view.scroll_to_end();
    }

    /// Lists the slash commands the draft could become.
    pub(super) fn draft_edited(&mut self, draft: &str) {
        // An edit makes the draft the user's own, a recalled prompt changed too.
        self.column.recall = Recall::Writing;
        self.show_recall();
        let draft = normalized(draft);
        self.view.set_shell_mode(shell_command(&draft).is_some());
        self.view
            .set_argument_hint(argument_hint(&draft, &self.column.status.commands));
        let matches: Vec<usize> = match draft.strip_prefix('/') {
            Some(typed) if !typed.contains(char::is_whitespace) => self
                .column
                .status
                .commands
                .iter()
                .enumerate()
                .filter(|(_, command)| command.name.starts_with(typed) && command.name != typed)
                .take(8)
                .map(|(index, _)| index)
                .collect(),
            _ => Vec::new(),
        };
        if self.column.command_matches == matches {
            return;
        }
        let shown: Vec<&wire::CommandInfo> = matches
            .iter()
            .filter_map(|index| self.column.status.commands.get(*index))
            .collect();
        self.view.render_commands(&shown);
        self.column.command_matches = matches;
    }

    /// Returns the command at `index` in the list matching the draft.
    pub(super) fn matching_command(&self, index: usize) -> Option<&wire::CommandInfo> {
        self.column
            .command_matches
            .get(index)
            .and_then(|at| self.column.status.commands.get(*at))
    }

    /// Puts the command in the draft, with a space after it if it takes an argument.
    pub(super) fn pick_command(&mut self, index: usize) {
        let Some(command) = self.matching_command(index) else {
            return;
        };
        let picked = if command.argument_hint.is_empty() {
            format!("/{}", command.name)
        } else {
            format!("/{} ", command.name)
        };
        self.put_draft(&picked);
        self.view.focus_composer();
    }

    pub(super) fn run_command(&mut self, index: usize) {
        let Some(command) = self.matching_command(index) else {
            return;
        };
        let sent = format!("/{}", command.name);
        self.send(&sent);
    }

    /// Puts `text` in the composer and reads it as an edit, for the command list and the shell
    /// mode.
    pub(super) fn put_draft(&mut self, text: &str) {
        self.view.set_draft(text);
        self.draft_edited(text);
    }

    /// Returns the session's prompts as the conversation shows them, oldest first, including
    /// those of a resumed session's transcript, whichever window or terminal sent them.
    pub(super) fn prompts(&self) -> Vec<String> {
        self.column
            .chat
            .entries
            .iter()
            .filter_map(|entry| {
                if let Body::User { text, .. } = &entry.body {
                    Some(text.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    /// Tells the composer whether Up has an older prompt to bring, and whether one is shown.
    pub(super) fn show_recall(&mut self) {
        let count = self
            .column
            .chat
            .entries
            .iter()
            .filter(|entry| matches!(entry.body, Body::User { .. }))
            .count();
        let recalling = matches!(self.column.recall, Recall::Recalled { .. });
        self.view
            .set_recall(self.column.recall.has_older(count), recalling);
    }

    /// Shows the prompt before the one shown, or the newest, keeping the draft to come back to.
    pub(super) fn recall_older(&mut self) {
        let prompts = self.prompts();
        let mut recall = self.column.recall.clone();
        let Some(text) = recall
            .older(prompts.len(), &self.view.draft())
            .and_then(|index| prompts.get(index))
        else {
            return;
        };
        // Put in the draft as an edit is, which makes it the user's own: the step is kept after.
        self.put_draft(text);
        self.column.recall = recall;
        self.show_recall();
        self.view.focus_composer();
    }

    /// Shows the prompt after the one shown, or past the newest the draft as it was.
    pub(super) fn recall_newer(&mut self) {
        let prompts = self.prompts();
        let mut recall = self.column.recall.clone();
        let text = match recall.newer(prompts.len()) {
            Some(Recalled::Prompt(index)) => prompts.get(index).cloned().unwrap_or_default(),
            Some(Recalled::Draft(draft)) => draft,
            None => return,
        };
        self.put_draft(&text);
        self.column.recall = recall;
        self.show_recall();
        self.view.focus_composer();
    }

    /// Puts `!` in front of the draft or takes it away, for the `>_` button.
    pub(super) fn toggle_shell(&mut self) {
        let draft = self.view.draft();
        let toggled = match shell_command(&normalized(&draft)) {
            Some(command) => command.trim_start().to_owned(),
            None => format!("! {}", draft.trim_start()),
        };
        self.put_draft(&toggled);
        self.view.focus_composer();
    }
}

/// Reads the full-width `！` and `／` that input methods type in Japanese or Chinese mode as
/// `!` and `/` at a draft's start.
pub(super) fn normalized(draft: &str) -> std::borrow::Cow<'_, str> {
    if let Some(rest) = draft.strip_prefix('！') {
        format!("!{rest}").into()
    } else if let Some(rest) = draft.strip_prefix('／') {
        format!("/{rest}").into()
    } else {
        draft.into()
    }
}

/// Returns the command a normalized draft runs with `!`, if it is one and not a Markdown image
/// (`![…](…)`), which a pasted text may start with.
pub(super) fn shell_command(draft: &str) -> Option<&str> {
    draft
        .strip_prefix('!')
        .filter(|command| !command.starts_with('['))
}

/// Returns what the command in a normalized draft takes, to hint after it, while the draft is
/// the command and a space alone; empty otherwise.
pub(super) fn argument_hint<'a>(draft: &str, commands: &'a [wire::CommandInfo]) -> &'a str {
    draft
        .strip_prefix('/')
        .and_then(|typed| typed.strip_suffix(' '))
        .filter(|name| !name.contains(char::is_whitespace))
        .and_then(|name| commands.iter().find(|command| command.name == name))
        .map_or("", |command| command.argument_hint.as_str())
}

/// Returns the name a session goes by until Claude Code names it: the prompt's first line
/// with text. A slash command names nothing.
pub(super) fn provisional_title(prompt: &str) -> Option<&str> {
    prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .filter(|line| !normalized(line).starts_with('/'))
}
