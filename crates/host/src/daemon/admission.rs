//! What edualcd takes from a window: anything from a window on its own machine; from a device,
//! the agents' work in the projects its machine has worked in, and nothing else.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use crate::ipc::{Act, Asked, Generation, Local, Place, Read, Refused, Target, ToDaemon};
use crate::provider::{FolderConfiguration, Launch};
use crate::sessions::ClaudeHome;
use crate::{files, settings, trust};

use super::Caller;

/// What edualcd's machine offers a window to name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Offered {
    /// To a window on this machine: anything it asks.
    Everything,
    /// To a device: the projects this machine worked in, and of those the ones it trusts.
    Projects {
        worked_in: BTreeSet<PathBuf>,
        trusted: BTreeSet<PathBuf>,
    },
    /// To a device, when the projects couldn't be listed: no folder.
    Unlisted,
}

/// A request edualcd took; only [`admit`] makes one.
#[derive(Debug)]
pub(super) struct Admitted(ToDaemon);

impl Admitted {
    pub(super) fn into_request(self) -> ToDaemon {
        self.0
    }
}

/// A request edualcd didn't take, as the window is told.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    /// A session's start, refused as its failure.
    Start { key: Generation, why: Refused },
    /// Anything else, refused as `FromDaemon::Refused`.
    Asked { asked: Asked, why: Refused },
}

/// How a request is refused.
#[derive(Debug, Clone, Copy)]
enum Told {
    Start(Generation),
    Asked(Asked),
}

impl Told {
    fn because(self, why: Refused) -> Refusal {
        match self {
            Self::Start(key) => Refusal::Start { key, why },
            Self::Asked(asked) => Refusal::Asked { asked, why },
        }
    }
}

/// The folders a request names, the one a session would start in, and how refusing it is told.
#[derive(Debug)]
struct Named<'request> {
    told: Told,
    folders: Vec<&'request Path>,
    launch: Option<&'request Path>,
}

impl<'request> Named<'request> {
    fn folders(told: Told, folders: impl IntoIterator<Item = &'request Path>) -> Option<Self> {
        Some(Self {
            told,
            folders: folders.into_iter().collect(),
            launch: None,
        })
    }

    fn launch(told: Told, cwd: &'request Path) -> Option<Self> {
        Some(Self {
            told,
            folders: vec![cwd],
            launch: Some(cwd),
        })
    }
}

/// Reads what edualcd's machine offers the window that sent `request`. Only a device's request
/// that names a folder reads the disk.
pub(super) async fn offered_to(
    caller: &Caller,
    request: &ToDaemon,
    claude: &ClaudeHome,
    catalog: &files::Catalog,
) -> Offered {
    let launch = match caller {
        Caller::ThisMachine => return Offered::Everything,
        Caller::Device(_) | Caller::Demo => match named(request) {
            Ok(Some(named)) => named.launch.map(Path::to_path_buf),
            // Nothing to look up: what it asks is taken, or refused, whatever is offered.
            Ok(None) | Err(_) => {
                return Offered::Projects {
                    worked_in: BTreeSet::new(),
                    trusted: BTreeSet::new(),
                };
            }
        },
    };
    let worked_in = match files::worked_in(claude.clone(), catalog).await {
        Ok(worked_in) => worked_in,
        Err(error) => {
            tracing::error!(%error, "listing the projects for a device failed");
            return Offered::Unlisted;
        }
    };
    let trusted = match launch {
        Some(folder) if worked_in.contains(&folder) => {
            let home = claude.clone();
            let read =
                tokio::task::spawn_blocking(move || trusted_here(&home, &folder).then_some(folder))
                    .await;
            match read {
                Ok(trusted) => trusted.into_iter().collect(),
                Err(error) => {
                    // Read as untrusted: the session starts without the folder's settings.
                    tracing::error!(%error, "reading a folder's trust for a device failed");
                    BTreeSet::new()
                }
            }
        }
        Some(_) | None => BTreeSet::new(),
    };
    Offered::Projects { worked_in, trusted }
}

/// Returns whether this machine trusts `folder`: in edualc, or in Claude Code's own dialog.
fn trusted_here(claude: &ClaudeHome, folder: &Path) -> bool {
    let in_edualc = match settings::load() {
        Ok(settings) => trust::trusted_in_edualc(folder, &settings),
        Err(error) => {
            // Read as untrusted: the session starts without the folder's settings.
            tracing::warn!(%error, "edualc's settings unread for a device's start");
            false
        }
    };
    in_edualc || trust::accepted_in_terminal(claude, folder)
}

/// Takes `request` if what it asks, and every folder it names, is offered. A device's session
/// starts without the folder's settings unless this machine trusts the folder.
///
/// # Errors
///
/// Refuses a device anything only a window on this machine may ask, a transcript named by its
/// path, a file outside the folder it is read from, any folder not offered, and a session in a
/// folder this machine doesn't trust whose program can't leave the folder's settings out.
pub(super) fn admit(mut request: ToDaemon, offered: &Offered) -> Result<Admitted, Refusal> {
    let (worked_in, trusted) = match offered {
        Offered::Everything => return Ok(Admitted(request)),
        Offered::Projects { worked_in, trusted } => (worked_in, trusted),
        Offered::Unlisted => {
            return match named(&request)? {
                Some(named) if !named.folders.is_empty() => {
                    Err(named.told.because(Refused::ProjectsUnlisted))
                }
                Some(_) | None => Ok(Admitted(request)),
            };
        }
    };
    if let Some(named) = named(&request)?
        && !named
            .folders
            .iter()
            .all(|folder| worked_in.contains(*folder))
    {
        return Err(named.told.because(Refused::FolderNotOffered));
    }
    if let ToDaemon::Start { key, launch } = &mut request {
        untrusted_left_out(launch, trusted, Told::Start(*key))?;
    }
    if let ToDaemon::Spawn {
        request: asked,
        launch,
        ..
    } = &mut request
    {
        untrusted_left_out(launch, trusted, Told::Asked(Asked::Request(*asked)))?;
    }
    Ok(Admitted(request))
}

/// Has a device's session in a folder this machine doesn't trust start without the folder's
/// settings.
///
/// # Errors
///
/// Refuses it if its program reads them whatever it is told.
fn untrusted_left_out(
    launch: &mut Launch,
    trusted: &BTreeSet<PathBuf>,
    told: Told,
) -> Result<(), Refusal> {
    if trusted.contains(&launch.cwd) {
        return Ok(());
    }
    if !launch.backend.skips_folder_settings() {
        return Err(told.because(Refused::FolderNotTrusted));
    }
    launch.folder_configuration = FolderConfiguration::Skipped;
    Ok(())
}

/// Returns the folders `request` names, as a device has them checked, or `None` if it names
/// none.
///
/// # Errors
///
/// Refuses what a device may never ask, whatever is offered.
fn named(request: &ToDaemon) -> Result<Option<Named<'_>>, Refusal> {
    Ok(match request {
        ToDaemon::Local(local) => {
            let asked = match local {
                Local::ShutDown => Asked::ShutDown,
                Local::ChangeSettings(_) => Asked::Settings,
                Local::Act { request, .. } | Local::Read { request, .. } => {
                    Asked::Request(*request)
                }
            };
            return Err(Told::Asked(asked).because(Refused::NotThisMachine));
        }
        ToDaemon::Start { key, launch } => Named::launch(Told::Start(*key), &launch.cwd),
        ToDaemon::Spawn {
            request, launch, ..
        } => Named::launch(Told::Asked(Asked::Request(*request)), &launch.cwd),
        ToDaemon::Read { request, read } => {
            let told = Told::Asked(Asked::Request(*request));
            match read {
                Read::Sessions { cwd, .. }
                | Read::WorktreeOf { cwd, .. }
                | Read::LinkedWorktree { cwd }
                | Read::Folder(cwd)
                | Read::Diff { root: cwd, .. }
                | Read::ProviderUsage { cwd: Some(cwd), .. } => {
                    Named::folders(told, [cwd.as_path()])
                }
                Read::Transcript { place, .. } => Named::folders(
                    told,
                    [place_folder(place).ok_or(told.because(Refused::TranscriptByPath))?],
                ),
                Read::MarkdownFile { root, path } => {
                    if !stays_in(root, path) {
                        return Err(told.because(Refused::FolderNotOffered));
                    }
                    Named::folders(told, [root.as_path()])
                }
                Read::Overview { open } => {
                    Named::folders(told, open.iter().map(|session| session.folder.as_path()))
                }
                Read::Live
                | Read::Projects
                | Read::Changes { .. }
                | Read::ProviderUsage { cwd: None, .. }
                | Read::ProgramDefaults { .. }
                | Read::Saved(_)
                | Read::Doctor
                | Read::Serving => None,
            }
        }
        ToDaemon::Act { request, act } => match act {
            Act::CheckTrust { folder } | Act::CheckClaudeTrust { folder } => {
                Named::folders(Told::Asked(Asked::Request(*request)), [folder.as_path()])
            }
            Act::CheckApiKey
            | Act::ChangesLooked { .. }
            | Act::MarkReviewed { .. }
            | Act::UnmarkReviewed { .. } => None,
        },
        ToDaemon::Watch { watched, target } => match target {
            Target::Transcript(place) => {
                let told = Told::Asked(Asked::Watch(*watched));
                Named::folders(
                    told,
                    [place_folder(place).ok_or(told.because(Refused::TranscriptByPath))?],
                )
            }
            Target::Records => None,
        },
        ToDaemon::Hello { .. }
        | ToDaemon::Command { .. }
        | ToDaemon::End { .. }
        | ToDaemon::Attach { .. }
        | ToDaemon::Detach { .. }
        | ToDaemon::EndHosted { .. }
        | ToDaemon::AnswerHosted { .. }
        | ToDaemon::PeekHosted { .. }
        | ToDaemon::Identify { .. }
        | ToDaemon::Unwatch(_)
        | ToDaemon::Wake { .. } => None,
    })
}

/// Returns the project a transcript is named by, or `None` for one named by its path, a
/// subagent's task with a separator among it too.
fn place_folder(place: &Place) -> Option<&Path> {
    match place {
        Place::Session { cwd, .. } => Some(cwd),
        Place::Subagent { cwd, task, .. } => task.is_plain().then_some(cwd.as_path()),
        Place::Path(_) => None,
    }
}

/// Returns whether `path`, relative to `root` or absolute, stays inside `root` by its names. The
/// read resolves links, and refuses a file they lead out of `root` to.
fn stays_in(root: &Path, path: &Path) -> bool {
    let rest = if path.is_absolute() {
        match path.strip_prefix(root) {
            Ok(rest) => rest,
            Err(_) => return false,
        }
    } else {
        path
    };
    rest.components()
        .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
}

#[cfg(test)]
mod tests;
