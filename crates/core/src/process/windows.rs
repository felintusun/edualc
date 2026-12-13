//! What only Windows' own API tells about a process: its exact creation time, and the machine's
//! name.

#![expect(
    unsafe_code,
    reason = "a process's creation time and the computer's name are Windows' API alone"
)]

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
use windows_sys::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// Returns when process `pid` was created, in 100 ns ticks from 1601, as Claude Code 2.1.329
/// writes `procStart` on Windows; `None` for a process Windows won't open.
pub(super) fn creation_ticks(pid: u32) -> Option<u64> {
    // SAFETY: no handle is inherited; a null handle is checked before use.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: `process` is open for limited queries, which GetProcessTimes needs, and Windows
    // writes one FILETIME to each.
    let asked = unsafe {
        GetProcessTimes(
            process,
            &raw mut created,
            &raw mut exited,
            &raw mut kernel,
            &raw mut user,
        )
    };
    // SAFETY: `process` was opened above and is closed once.
    if unsafe { CloseHandle(process) } == 0 {
        tracing::debug!(pid, "couldn't close a process handle");
    }
    (asked != 0)
        .then(|| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

/// Returns which machine this process is on, as Claude Code 2.1.329 writes `pidDomain` on
/// Windows: `win32:` and the computer's DNS host name in lower case.
pub fn pid_domain() -> Option<String> {
    let mut length = 0;
    // SAFETY: asked with no buffer, Windows only writes the length it needs to `length`.
    unsafe {
        GetComputerNameExW(
            ComputerNameDnsHostname,
            std::ptr::null_mut(),
            &raw mut length,
        )
    };
    let mut name = vec![0u16; usize::try_from(length).ok()?];
    // SAFETY: `name` holds `length` UTF-16 units, as `length` says.
    if unsafe { GetComputerNameExW(ComputerNameDnsHostname, name.as_mut_ptr(), &raw mut length) }
        == 0
    {
        return None;
    }
    name.truncate(usize::try_from(length).ok()?);
    let host = String::from_utf16(&name).ok()?.to_lowercase();
    (!host.is_empty()).then(|| format!("win32:{host}"))
}
