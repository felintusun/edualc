//! The model and mode menus.

use strum::IntoEnumIterator;

use crate::app::{Mode, Modes, PermissionMode, Status};
use crate::present::Frontend;
use crate::present::model::{MenuItem, PermissionKind};

use super::{Presenter, index_for_slint};

/// Returns the mode menu's items with their descriptions, and the one ticked.
pub(super) fn mode_menu(
    modes: &Modes,
    backend: crate::provider::Backend,
) -> (Vec<(String, String)>, usize) {
    match modes {
        Modes::Claude(current) => {
            let mut items: Vec<(String, String)> = PermissionMode::iter()
                .map(|mode| (mode.label().to_owned(), mode.description().to_owned()))
                .collect();
            let ticked = match current {
                Some(Mode::Known(mode)) => PermissionMode::iter()
                    .position(|known| known == *mode)
                    .unwrap_or_default(),
                Some(Mode::Unknown(name)) => {
                    items.push((name.clone(), "As the CLI names it".to_owned()));
                    items.len() - 1
                }
                None => 0,
            };
            (items, ticked)
        }
        // Before the program has said which modes there are: a name, not an empty menu.
        Modes::Program { offered, .. } if offered.is_empty() => (
            vec![(
                "Default mode".to_owned(),
                format!("Modes show once {} runs", backend.program()),
            )],
            0,
        ),
        Modes::Program { offered, current } => {
            let items = offered
                .iter()
                .map(|mode| (mode.name.clone(), mode.description.clone()))
                .collect();
            let ticked = current
                .as_ref()
                .and_then(|current| offered.iter().position(|mode| &mode.id == current))
                .unwrap_or_default();
            (items, ticked)
        }
    }
}

/// Returns the effort menu's items and the one ticked: the levels the model in use takes, once
/// the process has said which is in force; none before, or for a model without effort.
pub(super) fn effort_menu(status: &Status) -> (Vec<(String, String)>, usize) {
    let levels = status.effort_levels();
    let Some(current) = status.effort.as_ref().filter(|_| !levels.is_empty()) else {
        return (Vec::new(), 0);
    };
    let mut items: Vec<(String, String)> = levels
        .iter()
        .map(|level| (level.label().to_owned(), level.description().to_owned()))
        .collect();
    let ticked = levels
        .iter()
        .position(|level| level == current)
        .unwrap_or_else(|| {
            items.push((current.label().to_owned(), current.description().to_owned()));
            items.len() - 1
        });
    (items, ticked)
}

/// Which item each of the session's menus has ticked, as Slint counts them.
#[derive(Debug, Clone, Copy)]
pub(super) struct MenuChoice {
    pub(super) model: i32,
    pub(super) mode: i32,
    pub(super) effort: i32,
}

pub(super) fn menu(items: &[(String, String)]) -> Vec<MenuItem> {
    let items: Vec<MenuItem> = items
        .iter()
        .map(|(title, description)| MenuItem {
            title: title.as_str().into(),
            description: description.as_str().into(),
        })
        .collect();
    items
}

impl<F: Frontend> Presenter<F> {
    /// Opens `menu` once the next flush has told it its items.
    pub fn open_menu(&mut self, menu: crate::present::Menu) {
        self.menu_to_open = Some(menu);
    }

    /// Shows the model and mode menus, and which of each is in use.
    pub fn render_menus(&mut self, status: &Status) {
        let mut models: Vec<(String, String)> = status
            .models
            .iter()
            .map(|model| (model.display_name.clone(), model.description.clone()))
            .collect();
        let model_index = match status.model_position() {
            Some(index) => index,
            None if !status.model.is_empty() => {
                models.push((status.model.clone(), String::new()));
                models.len() - 1
            }
            // Before the program has said which models there are: a name, not a bare icon.
            None if models.is_empty() => {
                let name = status.chosen_model().unwrap_or("Default model").to_owned();
                models.push((
                    name,
                    format!(
                        "{} says which model this is once it runs",
                        status.backend.program()
                    ),
                ));
                0
            }
            None => 0,
        };
        let (modes, mode_index) = mode_menu(&status.modes, status.backend);
        let (efforts, effort_index) = effort_menu(status);
        let session = &mut self.session;
        if self.models != models {
            session.models = menu(&models);
            self.models = models;
        }
        if self.modes != modes {
            session.modes = menu(&modes);
            self.modes = modes;
        }
        if self.efforts != efforts {
            session.efforts = menu(&efforts);
            self.efforts = efforts;
        }
        self.menu_choice = Some(MenuChoice {
            model: index_for_slint(model_index),
            mode: index_for_slint(mode_index),
            effort: index_for_slint(effort_index),
        });
        self.session.mode = match &status.modes {
            Modes::Claude(Some(Mode::Known(PermissionMode::Default)) | None) => {
                PermissionKind::Default
            }
            Modes::Claude(Some(Mode::Known(PermissionMode::AcceptEdits))) => {
                PermissionKind::AcceptEdits
            }
            Modes::Claude(Some(Mode::Known(PermissionMode::Plan))) => PermissionKind::Plan,
            Modes::Claude(Some(Mode::Known(PermissionMode::Auto))) => PermissionKind::Auto,
            Modes::Claude(Some(Mode::Known(PermissionMode::BypassPermissions))) => {
                PermissionKind::Bypass
            }
            Modes::Program {
                current: Some(mode),
                ..
            } => program_permission_kind(&mode.to_string()),
            // What a program's own mode lets through is the program's to say.
            Modes::Claude(Some(Mode::Unknown(_))) | Modes::Program { current: None, .. } => {
                PermissionKind::Unknown
            }
        };
    }
}

/// Maps a program's mode id (such as agy's `default`, `accept-edits`, `auto`, `plan`) to the
/// closest composer icon and tint; unrecognized ids stay `Unknown`.
fn program_permission_kind(mode: &str) -> PermissionKind {
    match mode.to_ascii_lowercase().as_str() {
        "default" => PermissionKind::Default,
        "accept-edits" | "accept_edits" | "acceptedits" => PermissionKind::AcceptEdits,
        "auto" => PermissionKind::Auto,
        "plan" => PermissionKind::Plan,
        "bypass" | "bypass-permissions" | "bypass_permissions" | "bypasspermissions" => {
            PermissionKind::Bypass
        }
        _ => PermissionKind::Unknown,
    }
}
