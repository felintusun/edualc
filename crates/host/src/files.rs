//! What the daemon reads and watches for the windows: the programs' files and Warte's
//! settings.

mod catalog;
mod claude_trust;
mod confined;
mod defaults;
mod read;
mod watch;

use std::ffi::OsStr;
use std::path::Path;

use tokio::sync::mpsc;

pub(crate) use catalog::invalidate_catalog;
pub use catalog::{Catalog, keep_catalog};
pub(crate) use claude_trust::{ClaudeTrustError, trust_for_claude_code, trusted_for_claude_code};
pub(crate) use defaults::{
    DefaultChange, agy_startup_mode, keep_program_defaults, read_program_defaults,
};
pub use read::answer;
pub(crate) use read::{Reach, reached_changes, reached_place, typed_folder, worked_in};
pub use watch::{Order, watch, watch_file};

use crate::ipc::FromDaemon;
use crate::settings;

/// Where what is told to a window goes.
type Outbox = mpsc::Sender<FromDaemon>;

/// Writes `name` in `folder` whole or not at all, readable by this user alone, as Claude Code
/// writes its own.
pub(crate) fn write_atomically(folder: &Path, name: &OsStr, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let staged = folder.join(format!(".warte-{}.tmp", uuid::Uuid::new_v4()));
    #[cfg(unix)]
    let mut file = {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(&staged)?
    };
    // A folder of Claude Code's on Windows may let others in, as one under `CLAUDE_CONFIG_DIR`
    // inherits what its parent allows. The rename keeps the file's own rights.
    #[cfg(windows)]
    let mut file = crate::private::create_new_file(&staged)?;
    let written = file.write_all(bytes);
    // Close before renaming or removing: Windows refuses both on an open handle.
    drop(file);
    let moved = written.and_then(|()| std::fs::rename(&staged, folder.join(name)));
    if moved.is_err() {
        remove(&staged);
    }
    moved
}

/// Removes a file Warte wrote, if it is there; one that stays is logged.
pub(crate) fn remove(path: &Path) {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::debug!(%error, path = %path.display(), "a file of Warte's stays");
    }
}

/// Reads the settings anew each time `config` changes, and sends what was read to `read` until
/// it closes.
pub(crate) async fn reread_settings(
    config: std::path::PathBuf,
    read: mpsc::Sender<Result<settings::Settings, String>>,
) {
    let (changed, mut told) = mpsc::channel(1);
    let mut watching = std::pin::pin!(watch_file(config, changed));
    loop {
        tokio::select! {
            () = read.closed() => return,
            () = &mut watching => return,
            Some(()) = told.recv() => {
                let settings = match tokio::task::spawn_blocking(settings::load).await {
                    Ok(loaded) => loaded.map_err(|error| error.to_string()),
                    Err(error) => Err(error.to_string()),
                };
                if read.send(settings).await.is_err() {
                    return;
                }
            }
        }
    }
}

/// A window's change to the settings, and where to say if it wasn't kept.
#[derive(Debug)]
pub struct SettingsChange {
    pub change: settings::Change,
    pub outbox: Outbox,
}

/// Owns the settings files: applies each window's change in turn to what the files hold, and
/// tells a window when its change couldn't be kept.
pub async fn keep_settings(mut changes: mpsc::Receiver<SettingsChange>) {
    while let Some(SettingsChange { change, outbox }) = changes.recv().await {
        let changed = tokio::task::spawn_blocking(move || settings::change(change)).await;
        let why = match changed {
            Ok(Ok(_)) => continue,
            Ok(Err(error)) => {
                tracing::warn!(%error, "couldn't keep the settings");
                error.to_string()
            }
            Err(error) => {
                tracing::error!(%error, "keeping the settings failed");
                error.to_string()
            }
        };
        if outbox.send(FromDaemon::SettingsNotKept(why)).await.is_err() {
            tracing::debug!("the window that changed the settings is gone");
        }
    }
}
