//! Each program's own default model and mode in Settings, read from and written to its own
//! settings file through the daemon.

use crate::ipc::{
    ActFailure, DefaultOption, LocalAct, ProgramDefaultChange, ProgramDefaults, Read,
};
use crate::present::Frontend;
use crate::provider::Backend;

use super::{Acting, App, Reading};

/// One program's state in the Programs tab of Settings.
#[derive(Debug, Clone)]
pub(crate) struct ProgramDefaultState {
    pub backend: Backend,
    pub available: bool,
    /// Whether a choice is written to the program's file (see [`ProgramDefaults::writable`]).
    pub writable: bool,
    pub loading: bool,
    pub model: Option<String>,
    pub models: Vec<DefaultOption>,
    pub mode: Option<String>,
    pub modes: Vec<DefaultOption>,
    pub note: Option<String>,
}

impl ProgramDefaultState {
    fn new(backend: Backend, available: bool) -> Self {
        Self {
            backend,
            available,
            writable: false,
            loading: false,
            model: None,
            models: Vec::new(),
            mode: None,
            modes: Vec::new(),
            note: None,
        }
    }

    /// Returns the index in the presented picker (`0` for program default, `1..` for options,
    /// or the appended custom item if a saved value isn't in `options`).
    pub(crate) fn selected_index(current: Option<&str>, options: &[DefaultOption]) -> usize {
        let Some(current) = current.filter(|value| !value.is_empty()) else {
            return 0;
        };
        if let Some(position) = options
            .iter()
            .position(|option| option.value == current || option.detail == current)
        {
            return position + 1;
        }
        options.len() + 1
    }
}

/// All programs' default settings shown on the Programs tab of Settings.
#[derive(Debug, Clone)]
pub(crate) struct ProgramDefaultsPanel {
    pub entries: Vec<ProgramDefaultState>,
}

impl ProgramDefaultsPanel {
    pub(crate) fn new(available: &[Backend]) -> Self {
        Self {
            entries: Backend::ALL
                .into_iter()
                .map(|backend| ProgramDefaultState::new(backend, available.contains(&backend)))
                .collect(),
        }
    }

    pub(crate) fn for_backend_mut(&mut self, backend: Backend) -> Option<&mut ProgramDefaultState> {
        self.entries
            .iter_mut()
            .find(|entry| entry.backend == backend)
    }
}

impl<F: Frontend> App<F> {
    /// Asks the daemon for each program's saved default model and mode and its runtime choices.
    pub(super) fn load_program_defaults(&mut self) {
        for backend in Backend::ALL {
            let available = self.available_backends.contains(&backend);
            if let Some(entry) = self.program_defaults.for_backend_mut(backend) {
                entry.available = available;
                entry.loading = available;
                entry.note = None;
            }
            if available {
                self.read(Read::ProgramDefaults { backend }, Reading::ProgramDefaults);
            }
        }
        self.view
            .set_program_defaults(&self.program_defaults.entries);
    }

    pub(super) fn program_defaults_read(&mut self, defaults: ProgramDefaults) {
        if let Some(entry) = self.program_defaults.for_backend_mut(defaults.backend) {
            entry.available = defaults.available;
            entry.writable = defaults.writable;
            entry.loading = false;
            entry.model = defaults.model;
            entry.models = defaults.models;
            entry.mode = defaults.mode;
            entry.modes = defaults.modes;
            entry.note = defaults.note;
        }
        self.view
            .set_program_defaults(&self.program_defaults.entries);
    }

    pub(super) fn set_program_default_model(&mut self, backend: Backend, index: usize) {
        let Some(entry) = self
            .program_defaults
            .for_backend_mut(backend)
            .filter(|entry| entry.writable)
        else {
            return;
        };
        let next = if index == 0 {
            None
        } else if let Some(option) = entry.models.get(index - 1) {
            Some(option.value.clone())
        } else {
            // Re-selecting the appended custom value changes nothing.
            return;
        };
        entry.model.clone_from(&next);
        entry.note = None;
        self.view
            .set_program_defaults(&self.program_defaults.entries);
        self.ask_daemon_here(
            LocalAct::SetProgramDefault {
                backend,
                change: ProgramDefaultChange::Model(next),
            },
            Acting::ProgramDefault(backend),
        );
    }

    pub(super) fn set_program_default_mode(&mut self, backend: Backend, index: usize) {
        let Some(entry) = self
            .program_defaults
            .for_backend_mut(backend)
            .filter(|entry| entry.writable)
        else {
            return;
        };
        let next = if index == 0 {
            None
        } else if let Some(option) = entry.modes.get(index - 1) {
            Some(option.value.clone())
        } else {
            return;
        };
        entry.mode.clone_from(&next);
        entry.note = None;
        self.view
            .set_program_defaults(&self.program_defaults.entries);
        self.ask_daemon_here(
            LocalAct::SetProgramDefault {
                backend,
                change: ProgramDefaultChange::Mode(next),
            },
            Acting::ProgramDefault(backend),
        );
    }

    pub(super) fn program_default_saved(
        &mut self,
        backend: Backend,
        result: Result<(), ActFailure>,
    ) {
        match result {
            Ok(()) => {
                if let Some(entry) = self.program_defaults.for_backend_mut(backend) {
                    entry.note = None;
                }
            }
            Err(failure) => {
                if let Some(entry) = self.program_defaults.for_backend_mut(backend) {
                    entry.note = Some(failure.to_string());
                }
                // Re-read the program's file so the picker reflects what is actually saved.
                self.read(Read::ProgramDefaults { backend }, Reading::ProgramDefaults);
            }
        }
        self.view
            .set_program_defaults(&self.program_defaults.entries);
    }
}
