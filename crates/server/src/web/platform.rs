//! What the window does on its platform: the browser's, Android's, or nothing when rendered on
//! the server.

pub use here::*;

/// The Android app: Android's browser, notifications and clipboard, and its runtime's clock.
#[cfg(feature = "mobile")]
mod here {
    use std::convert::Infallible;

    use dioxus::prelude::ReadableExt as _;
    use edualc_core::app::Event;
    use edualc_core::decode;
    use edualc_core::ipc::{ActId, PasteFailure};
    use edualc_core::settings::{Change, ReadChanges};

    use crate::android::java;
    use crate::web::View;

    /// Opens `url` in Android's browser.
    pub fn open_url(url: &str) {
        if let Err(error) = webbrowser::open(url) {
            tracing::warn!(%error, "Android opened no browser");
        }
    }

    /// Shows Android's notification, if the user lets the app (asked as the window opens).
    pub fn notify(summary: &str, body: &str) {
        java::notify(summary.to_owned(), body.to_owned());
    }

    /// Nothing: Android's question is asked as the window opens, with the app in front.
    pub fn ask_to_notify() {}

    /// Puts `text` on Android's clipboard.
    pub fn copy(text: &str) {
        java::copy(text.to_owned());
    }

    /// Attaches the clipboard's image to the next message, read and made ready to send beside
    /// the window, which is to it what the decoder's sandbox is on Linux.
    pub fn paste_image(view: View) {
        let Some(events) = view.events.peek().clone() else {
            return;
        };
        java::clipboard_image(decode::MAX_INPUT_BYTES, move |read| {
            let pasted = match read {
                Ok(Some(bytes)) => decode::to_send(&bytes).map_err(PasteFailure::Refused),
                Ok(None) => Err(PasteFailure::NoImage),
                Err(error) => Err(PasteFailure::Clipboard(error.to_string())),
            };
            let pasted = Event::Pasted {
                request: ActId::default(),
                pasted,
            };
            if events.send_blocking(pasted).is_err() {
                tracing::debug!("the app ended");
            }
        });
    }

    /// Waits `ms` milliseconds.
    pub async fn sleep(ms: u32) {
        tokio::time::sleep(std::time::Duration::from_millis(u64::from(ms))).await;
    }

    /// Asks Android, beside the window, whether a keyboard with keys is attached, so that Enter
    /// sends. On the screen's keyboard alone, which has no Shift+Enter, Enter starts a new line.
    pub async fn keyboard_attached() -> bool {
        let (answer, answered) = async_channel::bounded(1);
        java::has_keyboard(move |has| {
            if answer.send_blocking(has).is_err() {
                tracing::debug!("the keyboard was asked of for nothing");
            }
        });
        match answered.recv().await {
            Ok(Ok(has)) => has,
            Ok(Err(error)) => {
                tracing::debug!(%error, "no keyboard known of");
                false
            }
            Err(_gone) => false,
        }
    }

    /// Returns none: the app keeps no settings of its own yet.
    pub fn kept_settings() -> Result<Option<ReadChanges>, Infallible> {
        Ok(None)
    }

    /// Keeps nothing.
    // TODO: keep them in the app's files folder, as its pairings are; until then a change
    // holds while the app runs.
    pub fn keep_setting(_view: View, change: &Change) {
        tracing::debug!(?change, "the app keeps no settings");
    }
}

/// A browser's page: a tab, the browser's notifications and clipboard, and its timers.
#[cfg(all(feature = "web", not(feature = "mobile")))]
mod here {
    use edualc_core::app::Event;
    use edualc_core::settings::{Change, KeptChanges, ReadChanges};

    use crate::web::View;

    /// Opens `url` in a new tab, which can't reach back to the page.
    pub fn open_url(url: &str) {
        if let Some(window) = web_sys::window()
            && window
                .open_with_url_and_target_and_features(url, "_blank", "noopener,noreferrer")
                .is_err()
        {
            tracing::warn!("the browser opened no tab");
        }
    }

    /// Shows a notification, if the browser lets the page (`ask_to_notify`).
    pub fn notify(summary: &str, body: &str) {
        use web_sys::{Notification, NotificationOptions, NotificationPermission};
        if Notification::permission() == NotificationPermission::Granted {
            let options = NotificationOptions::new();
            options.set_body(body);
            if Notification::new_with_options(summary, &options).is_err() {
                tracing::warn!("the browser showed no notification");
            }
        }
    }

    /// Asks the browser to let the page notify, unless it was answered already. Only from
    /// what you do (a click, a key): Firefox and Safari refuse a question asked otherwise, as
    /// one asked as a notification comes would be, and Chrome hides it.
    pub fn ask_to_notify() {
        use web_sys::{Notification, NotificationPermission};
        if Notification::permission() == NotificationPermission::Default
            && Notification::request_permission().is_err()
        {
            tracing::debug!("the browser wasn't asked to notify");
        }
    }

    /// Puts `text` on the browser's clipboard. Only a secure context (https, or the loopback)
    /// has one: elsewhere `navigator.clipboard` is undefined, and calling it would throw
    /// through the page's code.
    pub fn copy(text: &str) {
        let Some(window) = web_sys::window() else {
            return;
        };
        if !window.is_secure_context() {
            tracing::warn!("no clipboard here: the page isn't served over https or the loopback");
            return;
        }
        let written = window.navigator().clipboard().write_text(text);
        wasm_bindgen_futures::spawn_local(async move {
            if wasm_bindgen_futures::JsFuture::from(written).await.is_err() {
                tracing::warn!("the clipboard refused the text");
            }
        });
    }

    /// Nothing: a page's pasted image comes with the paste itself (see the composer).
    pub fn paste_image(_view: View) {}

    /// Waits `ms` milliseconds.
    pub async fn sleep(ms: u32) {
        gloo_timers::future::TimeoutFuture::new(ms).await;
    }

    /// Returns true: a browser's page is typed into with a keyboard with keys, so Enter sends.
    #[expect(clippy::unused_async, reason = "as the app's, which asks Android")]
    pub async fn keyboard_attached() -> bool {
        true
    }

    /// The key the page keeps the window's settings under in `localStorage`, beside its device.
    const PAGE_SETTINGS: &str = "edualc.settings";

    /// Why the browser's settings for the page weren't read or kept.
    #[derive(Debug, thiserror::Error)]
    pub enum SettingsError {
        #[error("this browser keeps nothing for the page")]
        NoStorage,
        #[error("the settings this browser kept for the page don't read: {0}")]
        Unreadable(#[source] serde_json::Error),
        #[error("the settings don't write: {0}")]
        Unwritten(#[source] serde_json::Error),
        /// What the browser said, in its words.
        #[error("the browser refused: {0}")]
        Refused(String),
    }

    fn storage() -> Result<web_sys::Storage, SettingsError> {
        web_sys::window()
            .and_then(|window| window.local_storage().ok().flatten())
            .ok_or(SettingsError::NoStorage)
    }

    fn refused(error: &web_sys::wasm_bindgen::JsValue) -> SettingsError {
        SettingsError::Refused(format!("{error:?}"))
    }

    /// Returns the window's settings this browser keeps for the page, if it keeps any.
    ///
    /// # Errors
    /// The browser keeps nothing for the page or refused to read it, or what it kept isn't a
    /// list of changes.
    pub fn kept_settings() -> Result<Option<ReadChanges>, SettingsError> {
        let read = storage()?.get_item(PAGE_SETTINGS);
        let Some(text) = read.map_err(|error| refused(&error))? else {
            return Ok(None);
        };
        KeptChanges::read(&text)
            .map(Some)
            .map_err(SettingsError::Unreadable)
    }

    /// Keeps `change`, one of the window's, in the browser's storage for the page; tells the
    /// app if it wasn't kept.
    pub fn keep_setting(view: View, change: &Change) {
        use dioxus::prelude::ReadableExt as _;
        if let Err(error) = kept_with(change)
            && let Some(events) = view.events.peek().as_ref()
            && events
                .try_send(Event::SettingsNotKept(error.to_string()))
                .is_err()
        {
            tracing::debug!("the app ended");
        }
    }

    fn kept_with(change: &Change) -> Result<(), SettingsError> {
        let storage = storage()?;
        // What didn't read was told as the page opened; this change writes over it.
        let stored = storage.get_item(PAGE_SETTINGS);
        let mut kept = match stored.map_err(|error| refused(&error))?.as_deref() {
            Some(text) => match KeptChanges::read(text) {
                Ok(read) => read.kept,
                Err(_told) => KeptChanges::default(),
            },
            None => KeptChanges::default(),
        };
        kept.keep(change.clone());
        let text = kept.written().map_err(SettingsError::Unwritten)?;
        storage
            .set_item(PAGE_SETTINGS, &text)
            .map_err(|error| refused(&error))
    }
}

/// Rendered on the server: nothing runs.
#[cfg(not(any(feature = "web", feature = "mobile")))]
mod here {
    pub fn copy(_text: &str) {}

    pub fn ask_to_notify() {}

    #[expect(clippy::unused_async, reason = "as the page's")]
    pub async fn sleep(_ms: u32) {}

    #[expect(clippy::unused_async, reason = "as the page's")]
    pub async fn keyboard_attached() -> bool {
        true
    }
}
