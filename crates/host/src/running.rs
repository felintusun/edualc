//! Session-local Windows mutex held while Warte or `wartend` runs, so Inno Setup's `AppMutex`
//! detects running instances during upgrades and uninstalls.

#![expect(
    unsafe_code,
    reason = "a named kernel mutex is Windows' CreateMutexW API alone"
)]

use std::os::windows::io::{FromRawHandle as _, OwnedHandle};

use windows_sys::Win32::System::Threading::CreateMutexW;

/// Why Warte's running-instance mutex couldn't be opened.
#[derive(Debug, thiserror::Error)]
#[error("couldn't hold Warte's running mutex: {0}")]
pub struct Error(#[source] std::io::Error);

/// Keeps Warte's running-instance mutex open until dropped.
#[derive(Debug)]
pub struct Running {
    _handle: OwnedHandle,
}

/// Opens or creates Warte's session-local named mutex without claiming ownership, so multiple
/// windows and daemons can hold it at once while Inno Setup sees whether any instance still runs.
///
/// # Errors
///
/// Fails if Windows refuses to open or create the named mutex.
pub fn hold() -> Result<Running, Error> {
    let name: Vec<u16> = crate::desktop::WINDOWS_MUTEX
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `name` is a NUL-terminated UTF-16 string that outlives the call; null security
    // attributes apply the process's default DACL and `bInitialOwner = 0` never claims ownership.
    let raw = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if raw.is_null() {
        return Err(Error(std::io::Error::last_os_error()));
    }
    // SAFETY: `CreateMutexW` returned a newly owned non-null kernel handle; `OwnedHandle` closes
    // it on drop.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    Ok(Running { _handle: handle })
}
