//! Opening a session's folder in your editor.

use std::path::PathBuf;

use super::{App, Reached};
use crate::editor::{Editor, Found};
use crate::ids::SessionId;
use crate::present::{Frontend, Seat};
use crate::settings;

/// The editors Settings offers, and the one folders open in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Choices {
    pub(super) offered: Vec<Editor>,
    /// Its place in `offered`.
    pub(super) chosen: Option<usize>,
}

impl Choices {
    /// Offers the editors `found`, and the one `kept` in the settings if it isn't among them.
    /// Folders open in the one kept, else in the first found.
    pub(super) fn of(found: &[Found], kept: Option<&Editor>) -> Self {
        let mut offered: Vec<Editor> = found.iter().map(|found| found.editor.clone()).collect();
        if let Some(kept) = kept
            && !offered.contains(kept)
        {
            offered.push(kept.clone());
        }
        let chosen = match kept {
            Some(kept) => offered.iter().position(|editor| editor == kept),
            None => (!offered.is_empty()).then_some(0),
        };
        Self { offered, chosen }
    }

    /// Offers the editors `found` where the window shares wartend's machine, and none where a
    /// session's folder is on another machine.
    pub(super) fn reached(found: &[Found], kept: Option<&Editor>, reached: &Reached) -> Self {
        match reached {
            Reached::ThisMachine(_) => Self::of(found, kept),
            Reached::Paired(_) => Self {
                offered: Vec::new(),
                chosen: None,
            },
        }
    }

    fn chosen(&self) -> Option<&Editor> {
        self.chosen.and_then(|index| self.offered.get(index))
    }
}

impl<F: Frontend> App<F> {
    fn editor_choices(&self) -> Choices {
        Choices::reached(
            &self.found_editors,
            self.settings.editor.as_ref(),
            &self.reached,
        )
    }

    pub(super) fn choose_editor(&mut self, index: usize) {
        let Some(editor) = self.editor_choices().offered.get(index).cloned() else {
            return;
        };
        self.change_settings(settings::Change::Editor(editor));
        let choices = self.editor_choices();
        self.view.set_editors(&choices.offered, choices.chosen);
    }

    pub(super) fn open_session_in_editor(&mut self, id: &SessionId) {
        if let Some(folder) = self.session_folder(id) {
            self.open_path_in_editor(folder);
        }
    }

    pub(super) fn open_in_editor(&mut self) {
        let folder = match self.column.status.session_id.clone() {
            Some(id) => self.session_folder(&id),
            None => self.location.cwd().map(std::path::Path::to_path_buf),
        };
        if let Some(folder) = folder {
            self.open_path_in_editor(folder);
        }
    }

    /// Opens a folder or a file in the editor chosen, if there is one.
    pub(super) fn open_path_in_editor(&mut self, path: PathBuf) {
        if let Some(editor) = self.editor_choices().chosen().cloned() {
            self.view.seat(Seat::OpenInEditor { editor, path });
        }
    }
}
