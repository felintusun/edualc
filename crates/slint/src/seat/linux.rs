//! Linux desktop integration: XDG portals, D-Bus notifications, `wl-paste`, and niri.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use tokio::io::AsyncReadExt;

use crate::decode::{self, Refusal};
use crate::desktop;
use crate::ipc::{PasteFailure, Pasted};

use super::decoded;

/// How long the clipboard's owner gets to hand over what it holds.
const CLIPBOARD: Duration = Duration::from_secs(5);
/// The most of the clipboard's list of types we read: a few dozen names.
const MAX_CLIPBOARD_TYPES_BYTES: usize = 64 * 1024;

pub(super) fn init() {}

/// Returns whether other programs' windows can be found from here: only niri is asked.
pub(super) fn finds_windows() -> bool {
    std::env::var_os("NIRI_SOCKET").is_some()
}

/// Opens a folder in the desktop's file manager through its portal.
pub(super) async fn open_folder(folder: &Path) -> Result<(), String> {
    let shown = folder.display();
    let opened =
        std::fs::File::open(folder).map_err(|error| format!("couldn't open {shown}: {error}"))?;
    ashpd::desktop::open_uri::OpenFileRequest::default()
        .send_file(&opened)
        .await
        .map(drop)
        .map_err(|error| format!("couldn't open {shown}: {error}"))
}

/// Opens a link checked to be a web page's or mail through the desktop's portal.
pub(super) async fn open_web_link(link: &str) -> Result<(), String> {
    let uri = ashpd::Uri::parse(link).map_err(|error| format!("couldn't open {link}: {error}"))?;
    ashpd::desktop::open_uri::OpenFileRequest::default()
        .send_uri(&uri)
        .await
        .map(drop)
        .map_err(|error| format!("couldn't open {link}: {error}"))
}

/// Shows a notification through the desktop's notification service.
pub(super) async fn notify(summary: &str, body: &str) -> zbus::Result<()> {
    // The body may hold markup for servers that take it; we show other sessions' words as text.
    let mut escaped = String::new();
    pulldown_cmark_escape::escape_html(&mut escaped, body)
        .map_err(|_error| zbus::Error::Failure("the body couldn't be escaped".to_owned()))?;
    let hints = HashMap::from([("desktop-entry", zbus::Variant::from(desktop::APP_ID))]);
    let actions: &[&str] = &[];
    let arguments = (
        desktop::APP_NAME,
        0_u32,
        desktop::APP_ID,
        summary,
        escaped.as_str(),
        actions,
        hints,
        -1_i32,
    );
    zbus::Connection::session()
        .await?
        .call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &arguments,
        )
        .await
        .map(drop)
}

/// Reads the clipboard's image with `wl-paste` and has the confined helper decode it.
pub(super) async fn paste_image() -> Pasted {
    let listed = clipboard(&["--list-types"], MAX_CLIPBOARD_TYPES_BYTES).await?;
    let format = String::from_utf8_lossy(&listed)
        .lines()
        .find_map(|line| line.trim().parse::<decode::Format>().ok())
        .ok_or(PasteFailure::NoImage)?;
    let limit = decode::MAX_INPUT_BYTES + 1;
    let bytes = clipboard(&["--no-newline", "--type", format.as_ref()], limit).await?;
    if bytes.len() > decode::MAX_INPUT_BYTES {
        return Err(PasteFailure::Refused(Refusal::TooManyBytes));
    }
    decoded(&bytes).await
}

/// Runs `wl-paste` with `args` and reads what it gives, up to `limit` bytes.
async fn clipboard(args: &[&str], limit: usize) -> Result<Vec<u8>, PasteFailure> {
    let failed = |error: std::io::Error| PasteFailure::Clipboard(error.to_string());
    let mut child = tokio::process::Command::new("wl-paste")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(failed)?;
    let Some(output) = child.stdout.take() else {
        return Err(PasteFailure::Clipboard("wl-paste has no output".to_owned()));
    };
    let reading = async {
        let mut bytes = Vec::new();
        let cap = u64::try_from(limit).unwrap_or(u64::MAX);
        output
            .take(cap)
            .read_to_end(&mut bytes)
            .await
            .map_err(failed)?;
        if bytes.len() >= limit {
            return Ok(bytes);
        }
        let status = child.wait().await.map_err(failed)?;
        if status.success() {
            Ok(bytes)
        } else {
            Err(PasteFailure::NoImage)
        }
    };
    tokio::time::timeout(CLIPBOARD, reading)
        .await
        .map_err(|_elapsed| {
            PasteFailure::Clipboard("the clipboard's owner didn't hand it over in time".to_owned())
        })?
}
