//! The program's process: starting it, signing in, stopping and restarting it, and what is
//! written to it.

use crate::agent::{self, Agent};
use crate::external::wire::ControlRequest;
use crate::ipc::{Act, Generation, Hosted, Runs, Target, ToDaemon};
use crate::link;
use crate::present::Frontend;
use crate::provider::{FolderConfiguration, Launch, Resume};
use crate::sessions::LiveSession;
use crate::trust;

use super::{App, Doing, INITIALIZE, LimitWait, Location, Refresh, Request, SentPrompt, TrustGate};

/// What is known of Claude Code's sign-in. Behind a pipe it offers no `/login`, and a session
/// signed in with a token handed over names no account, so this comes from how turns end.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SignIn {
    /// Nothing has told yet.
    #[default]
    Unknown,
    /// It named an account, or a model answered.
    SignedIn,
    /// A turn failed for want of a sign-in; the prompt it failed on goes again with "Try again".
    Refused { failed: Option<SentPrompt> },
    /// The user asked with `/login`, and is shown how, whatever the state before.
    Asked,
}

impl SignIn {
    /// Returns whether you are being shown how to sign in.
    pub fn waits_for_user(&self) -> bool {
        matches!(self, Self::Refused { .. } | Self::Asked)
    }
}

impl<F: Frontend> App<F> {
    /// Starts a process in the working directory once it is trusted: here, or in the terminal,
    /// which the daemon is asked about.
    pub(super) fn start(&mut self, resume: Option<Resume>) {
        let Location::Session(cwd) = &self.location else {
            return;
        };
        let cwd = cwd.clone();
        // What a folder configures is for providers that read folder trust (Claude Code); others
        // read none of it.
        let checks_folder_trust = self.column.status.capabilities().folder_trust;
        if !checks_folder_trust
            || trust::trusted_in_warte(&cwd, &self.settings)
            || self.accepted_in_terminal.contains(&cwd)
        {
            // Trusted here: is it for Claude Code too, unless you said not to?
            let claude_code = match self.column.status.backend {
                crate::provider::Backend::Claude => true,
                crate::provider::Backend::Agy
                | crate::provider::Backend::Opencode
                | crate::provider::Backend::Cursor => false,
            };
            // Only a window on wartend's machine may trust a folder for Claude Code: another
            // isn't asked.
            if claude_code
                && matches!(self.reached, super::Reached::ThisMachine(_))
                && trust::trusted_in_warte(&cwd, &self.settings)
                && !self.settings.not_for_claude_code.contains(&cwd)
            {
                self.check_claude_trust(cwd);
            }
            self.launch(resume, FolderConfiguration::Read);
            return;
        }
        self.last_act = self.last_act.next();
        let request = self.last_act;
        let check = ToDaemon::Act {
            request,
            act: Act::CheckTrust { folder: cwd },
        };
        self.column.trust_gate = if link::send(&self.link, check).is_ok() {
            TrustGate::Checking {
                request,
                resume,
                held: None,
            }
        } else {
            TrustGate::Asking {
                resume,
                runs: vec![Runs::Unreadable {
                    file: "its settings".to_owned(),
                    reason: "the Warte daemon couldn't be asked".to_owned(),
                }],
            }
        };
    }

    /// Starts a process in the working directory: trusted, or without the folder's configuration.
    pub(super) fn launch(
        &mut self,
        resume: Option<Resume>,
        folder_configuration: FolderConfiguration,
    ) {
        let Location::Session(cwd) = &self.location else {
            return;
        };
        let cwd = cwd.clone();
        self.column.trust_gate = TrustGate::Open;
        self.column.log.clear();
        if self.column.status.worktree.is_none() {
            self.read_linked_worktree(cwd.clone(), false);
        }
        let launch = Launch {
            backend: self.column.status.backend,
            cwd,
            conversation: Resume::conversation(resume),
            model: self.column.status.chosen_model().map(str::to_owned),
            folder_configuration,
            sign_in: self.column.status.sign_in_with,
            origin: crate::provider::Origin::User,
            reply_language: self.settings.tts_reply_language(),
        };
        let key = self.next_key();
        match Agent::start(&self.link, key, launch) {
            Ok(process) => self.column.process = Some(process),
            Err(error) => {
                self.fail(error.to_string());
                return;
            }
        }
        self.request(INITIALIZE, Request::Initialize);
        if let Some(mode) = self.column.status.mode_choice.clone() {
            self.request(mode.request(), Request::Mode(mode));
        }
        // The new process says its effort itself; the one picked for the session goes to it.
        self.column.status.effort = None;
        match self.column.status.effort_choice.clone() {
            Some(level) if self.column.status.capabilities().effort => self.set_effort(level),
            Some(_) | None => self.ask_effort(),
        }
    }

    /// Ends the process, if any, and drops a start held back for trust: it was the session's
    /// being left, perhaps in another folder.
    pub(super) fn stop(&mut self) {
        self.column.process = None;
        self.column.trust_gate = TrustGate::Open;
        self.column.restart_waits = false;
        self.forget_process();
    }

    /// "Try again": Claude Code reads the sign-in as it starts, so it starts again, and what
    /// failed goes again, leaving anything written in the composer since. With something under
    /// way that a start would cut short, it waits for that, and what failed goes back to the
    /// user to send.
    pub(super) fn try_sign_in_again(&mut self) {
        let failed = match std::mem::take(&mut self.column.status.sign_in) {
            SignIn::Refused { failed } => failed,
            SignIn::Asked => None,
            other @ (SignIn::Unknown | SignIn::SignedIn) => {
                self.column.status.sign_in = other;
                return;
            }
        };
        if self.under_way() {
            self.column.restart_waits = true;
            if let Some(failed) = failed {
                self.column.attached = failed.images;
                self.view.render_attached(&self.column.attached);
                self.put_draft(&failed.text);
            }
            return;
        }
        self.stop();
        let Some(failed) = failed else {
            self.ensure_process();
            return;
        };
        let written = self.view.draft();
        self.column.attached = failed.images;
        self.view.render_attached(&self.column.attached);
        self.send(&failed.text);
        if !written.trim().is_empty() {
            self.put_draft(&written);
        }
        self.view.focus_composer();
    }

    /// Starts the process again under the settings as they are now, continuing the session.
    pub(super) fn restart(&mut self) {
        let resume = self.column.status.session_id.clone().map(Resume::Continue);
        self.stop();
        self.start(resume);
    }

    /// Drops what the process had under way, as it is gone: nothing waits for its answers. What
    /// it still says isn't taken, as no process holds its key.
    pub(super) fn forget_process(&mut self) {
        self.column.asks.clear();
        self.column.requests.clear();
        self.column.status.turns.clear();
        self.column.status.stop_asked = false;
        self.column.status.doing = Doing::Nothing;
        // They ran in the process.
        self.column.status.tasks.clear();
        self.column.status.tasks_left_running = false;
        self.redraw.tasks = true;
        self.column.chat.stop_shells();
        self.usage.clear_waiting();
        self.side_lost();
        self.redraw.prompt = true;
        self.redraw.usage = true;
    }

    /// Starts a process for the session shown, unless one runs, the session runs elsewhere or
    /// a start waits for the folder's trust. Whether one runs now.
    pub(super) fn ensure_process(&mut self) -> bool {
        if self.column.process.is_none()
            && self.column.watch.is_none()
            && matches!(self.column.trust_gate, TrustGate::Open)
        {
            let resume = self.column.status.session_id.clone().map(Resume::Continue);
            self.start(resume);
        }
        self.column.process.is_some()
    }

    /// Returns whether the session shown has something under way that ending its process would
    /// cut short: a turn from its prompt being written on, a `!` command, a request waiting for
    /// you, or a background task (a subagent, a shell, a monitor), which a stopped turn leaves
    /// running.
    pub(super) fn under_way(&self) -> bool {
        self.column.status.in_turn()
            || self.column.chat.shell_running()
            || !self.column.asks.is_empty()
            || self
                .column
                .status
                .tasks
                .running()
                .any(|running| !running.task.ambient)
    }

    /// Writes to the process; says so in the transcript if that fails.
    pub(super) fn write(&mut self, action: impl FnOnce(&mut Agent) -> Result<(), agent::Error>) {
        let Some(process) = self.column.process.as_mut() else {
            return;
        };
        if let Err(error) = action(process) {
            tracing::warn!(%error, backend = %self.column.status.backend.program(), "lost session process");
            self.fail(format!(
                "Lost {}: {error}",
                self.column.status.backend.program()
            ));
        }
    }

    /// Returns a key no process of this window had.
    pub(super) fn next_key(&mut self) -> Generation {
        self.last_key = self.last_key.next();
        self.last_key
    }

    /// Sends a control request, remembering what it was for. Whether it went out.
    pub(super) fn request(&mut self, request: ControlRequest, purpose: Request) -> bool {
        let Some(process) = self.column.process.as_mut() else {
            return false;
        };
        match process.request(request) {
            Ok(id) => {
                self.column.requests.insert(id, purpose);
                true
            }
            Err(error) => {
                tracing::warn!(%error, "couldn't send a control request");
                false
            }
        }
    }

    /// Stops Claude's turn, and the `!` command running: an interrupt stops both.
    pub(super) fn interrupt(&mut self) {
        if self.column.status.limit_wait != LimitWait::Idle && !self.column.status.turns.under_way()
        {
            self.cancel_limit_wait();
            return;
        }
        if self.column.status.turns.under_way() || self.column.chat.shell_running() {
            self.column.status.stop_asked = self.column.status.turns.under_way();
            self.request(ControlRequest::Interrupt, Request::Interrupt);
        }
    }

    /// Picks up again once the line to wartend is back: watches again what was watched, and
    /// opens the session shown from its transcript, which has what was said meanwhile. A
    /// session this window ran was let go of as the window came back (see the daemon's hub),
    /// and is attached to again.
    pub(super) fn reconnected(&mut self, hosted: Vec<Hosted>, live: Vec<LiveSession>) {
        self.view.set_running_sessions(hosted.len());
        self.hosted = hosted;
        self.live = live;
        // A listing asked on the lost line, or while it was lost (dropped unsent), is answered
        // never: waiting on it, the running sessions would be listed no more.
        self.listing_live = Refresh::Idle;
        self.redraw.sessions = true;
        self.records = self.watch(Target::Records);
        match self.column.status.session_id.take() {
            Some(id) => {
                self.column.watch = None;
                self.open_session(id);
            }
            // A new session not started yet starts again; a page (the projects, a project's
            // sessions) stays the page, not a session begun in its folder.
            None if matches!(self.location, Location::Session(_)) => {
                self.new_session(self.column.status.backend, self.column.status.sign_in_with);
            }
            None => {}
        }
        self.load_sessions();
        self.render();
    }
}
