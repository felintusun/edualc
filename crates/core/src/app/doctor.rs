//! Settings' Doctor: what edualcd and this window find.

use super::{App, Reading};
use crate::ipc::{self, Read};
use crate::present::Frontend;

impl<F: Frontend> App<F> {
    /// Asks edualcd again, so that a program installed since shows.
    pub(super) fn load_doctor(&mut self) {
        self.view.set_doctor_loading();
        self.read(Read::Doctor, Reading::Doctor);
    }

    pub(super) fn doctor_read(&mut self, doctor: &ipc::Doctor) {
        // A window on another machine than edualcd's can't open its files.
        self.config_file = self.claude_home().and_then(|_| {
            doctor
                .files
                .as_ref()
                .and_then(|files| files.config.as_ref().ok().cloned())
        });
        self.view.set_doctor(
            doctor,
            &self.found_editors,
            &self.found_tts,
            &self.found_stt,
            self.found_recorder.as_ref(),
            self.config_file.is_some(),
        );
    }
}
