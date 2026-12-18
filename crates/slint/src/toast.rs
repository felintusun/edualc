//! Notifications on Windows: toasts from an app id Warte registers for you.

#![expect(
    unsafe_code,
    reason = "the app id is registered in the registry, which is Windows' API alone"
)]

use ::windows::Data::Xml::Dom::XmlDocument;
use ::windows::UI::Notifications::{
    ToastNotification, ToastNotificationManager, ToastTemplateType,
};
use ::windows::Win32::Foundation::ERROR_SUCCESS;
use ::windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
use ::windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use ::windows::core::{HSTRING, PCWSTR};

use crate::desktop;

/// Where Windows looks up an app id that no installed shortcut carries: its name above the
/// toasts, and in Settings > System > Notifications.
const REGISTERED: &str = r"Software\Classes\AppUserModelId\";

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("couldn't register Warte's app id for toasts: {0}")]
    Register(#[source] ::windows::core::Error),
    #[error("Warte's name is too long for the registry")]
    NameTooLong,
    #[error("couldn't show the toast: {0}")]
    Show(#[source] ::windows::core::Error),
}

/// Binds this process to Warte's AppUserModelID before the first window is created so the
/// taskbar groups running windows with the Start Menu shortcut.
pub(crate) fn bind_process_app_id() {
    let id = HSTRING::from(desktop::APP_ID);
    // SAFETY: `id` is a NUL-terminated wide string that outlives the call.
    if let Err(error) = unsafe { SetCurrentProcessExplicitAppUserModelID(PCWSTR(id.as_ptr())) } {
        tracing::warn!(%error, "couldn't set Warte's Windows AppUserModelID");
    }
}

/// Registers Warte's app id for you, so its toasts are shown as Warte's. A toast from an app
/// id Windows doesn't know is dropped without a word.
///
/// # Errors
/// [`Error::Register`] if the registry refused the value.
pub(crate) fn register() -> Result<(), Error> {
    let key = HSTRING::from(format!("{REGISTERED}{}", desktop::APP_ID));
    let name: Vec<u16> = desktop::APP_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let name_bytes = u32::try_from(std::mem::size_of_val(name.as_slice()))
        .map_err(|_too_long| Error::NameTooLong)?;
    // SAFETY: `key` and the value's name are NUL-terminated wide strings that outlive the call,
    // and `name` is `name_bytes` long, its NUL included, as a REG_SZ value must be.
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            ::windows::core::w!("DisplayName"),
            REG_SZ.0,
            Some(name.as_ptr().cast()),
            name_bytes,
        )
    };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(Error::Register(status.into()))
    }
}

/// Shows `summary` over `body` as a toast, both as plain text.
///
/// # Errors
/// [`Error::Show`] if Windows refused the toast, as it does while notifications are off for
/// Warte.
pub(crate) fn show(summary: &str, body: &str) -> Result<(), Error> {
    let toast = toast(summary, body).map_err(Error::Show)?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(desktop::APP_ID))
        .and_then(|notifier| notifier.Show(&toast))
        .map_err(Error::Show)
}

/// Makes the toast: the two-line text template, filled with text nodes, so nothing in the
/// texts is read as markup.
fn toast(summary: &str, body: &str) -> ::windows::core::Result<ToastNotification> {
    let content: XmlDocument =
        ToastNotificationManager::GetTemplateContent(ToastTemplateType::ToastText02)?;
    let lines = content.GetElementsByTagName(&HSTRING::from("text"))?;
    for (index, text) in (0_u32..).zip([summary, body]) {
        let line = lines.Item(index)?;
        line.AppendChild(&content.CreateTextNode(&HSTRING::from(text))?)?;
    }
    ToastNotification::CreateToastNotification(&content)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Windows keeps a toast it accepted in the app's history, registered or not: whether it
    // pops up, and under Warte's name, is seen on the desktop alone.
    #[test]
    #[ignore = "shows a toast on your desktop; run it with --ignored to see notifications work"]
    fn a_toast_is_taken_as_wartes() {
        register().expect("the app id is registered");
        let tag = HSTRING::from("warte-test");
        let toast = toast("A session needs you", r"C:\work\<app> & co").expect("a toast");
        toast.SetTag(&tag).expect("tagged");
        toast.SetGroup(&tag).expect("grouped");
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(desktop::APP_ID))
            .and_then(|notifier| notifier.Show(&toast))
            .expect("Windows shows it");
        let history = ToastNotificationManager::History().expect("the history");
        let shown = history
            .GetHistoryWithId(&HSTRING::from(desktop::APP_ID))
            .expect("Warte's toasts");
        let found = (0..shown.Size().expect("a count")).any(|index| {
            shown
                .GetAt(index)
                .and_then(|toast| toast.Tag())
                .is_ok_and(|shown_tag| shown_tag == tag)
        });
        history
            .RemoveGroupedTagWithId(&tag, &tag, &HSTRING::from(desktop::APP_ID))
            .expect("taken back");
        assert!(found, "the toast is in Warte's history");
    }
}
