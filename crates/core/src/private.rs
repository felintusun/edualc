//! Files and pipes on Windows that only this user may open, whatever the folder they are in
//! hands down.

#![expect(
    unsafe_code,
    reason = "an object's security descriptor, given as it is made, is Windows' API alone"
)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::FromRawHandle as _;
use std::path::Path;

use sysinfo::Uid;
use windows_sys::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE,
};

use crate::process::owner;

/// Creates a file at `path` for writing that only this user may open; there must be none yet.
///
/// # Errors
///
/// [`std::io::ErrorKind::AlreadyExists`] where a file is there already, or what Windows
/// says otherwise.
pub fn create_new_file(path: &Path) -> std::io::Result<std::fs::File> {
    let user = owner(std::process::id())
        .ok_or_else(|| std::io::Error::other("this process's user is unknown"))?
        .user;
    let descriptor = Descriptor::users_alone(&user)?;
    let mut attributes = descriptor.attributes()?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `wide` is NUL-terminated, and `attributes` a whole SECURITY_ATTRIBUTES pointing to
    // `descriptor`'s descriptor; both outlive the call.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_NONE,
            &raw mut attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `handle` is a file's, just opened, and the `File` its one owner.
    Ok(unsafe { std::fs::File::from_raw_handle(handle) })
}

/// A security descriptor Windows made from SDDL, freed as it goes.
pub(crate) struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    /// Returns a descriptor that lets `user` alone in, with all access, and inherits nothing
    /// (`P`, protected).
    pub(crate) fn users_alone(user: &Uid) -> std::io::Result<Self> {
        Self::from_sddl(&format!("D:P(A;;GA;;;{})", **user))
    }

    fn from_sddl(sddl: &str) -> std::io::Result<Self> {
        let wide: Vec<u16> = OsStr::new(sddl).encode_wide().chain([0]).collect();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated and outlives the call. Windows writes a descriptor of
        // its own allocation to `descriptor`, which `Drop` frees; no size is asked for.
        let made = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &raw mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if made == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(descriptor))
    }

    /// Returns the attributes that give an object this descriptor as it is made, not inherited
    /// by child processes. They point into `self`, which must outlive their use.
    pub(crate) fn attributes(&self) -> std::io::Result<SECURITY_ATTRIBUTES> {
        Ok(SECURITY_ATTRIBUTES {
            nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>())
                .map_err(std::io::Error::other)?,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        })
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: the descriptor is LocalAlloc's, as ConvertStringSecurityDescriptorToSecurity-
        // DescriptorW made it, and nothing else frees it. What LocalFree returns is null, or the
        // descriptor where it couldn't free it, which nothing could be done about.
        let not_freed = unsafe { LocalFree(self.0) };
        if !not_freed.is_null() {
            tracing::debug!("couldn't free a security descriptor");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// .NET's view of a file: whether its rules are protected from inheritance, and each rule's
    /// account and kind. Not `Get-Acl`: its module doesn't load in a Windows PowerShell started
    /// from PowerShell 7, whose module path it inherits.
    const LOOK_AT_THE_FILE: &str = r"
$security = New-Object System.Security.AccessControl.FileSecurity($args[0], [System.Security.AccessControl.AccessControlSections]::Access)
$rules = $security.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier])
$each = $rules | ForEach-Object { $_.IdentityReference.Value + ' ' + $_.AccessControlType }
[Console]::Out.WriteLine([string]$security.AreAccessRulesProtected + ' ' + ($each -join ';'))
";

    #[test]
    fn a_new_file_is_the_users_alone_and_not_made_twice() {
        let folder = std::env::temp_dir().join(format!("edualc-private-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        let path = folder.join("secret");
        let mut file = create_new_file(&path).expect("made");
        std::io::Write::write_all(&mut file, b"token").expect("written");
        drop(file);
        assert_eq!(std::fs::read(&path).expect("read back"), b"token");
        assert_eq!(
            create_new_file(&path)
                .map(drop)
                .map_err(|error| error.kind()),
            Err(std::io::ErrorKind::AlreadyExists)
        );

        let script = folder.join("look.ps1");
        std::fs::write(&script, LOOK_AT_THE_FILE).expect("a script");
        let seen = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&script)
            .arg(&path)
            .output()
            .expect("PowerShell runs");
        let user = owner(std::process::id()).expect("our owner").user;
        assert_eq!(
            String::from_utf8_lossy(&seen.stdout).trim(),
            format!("True {} Allow", *user)
        );
        std::fs::remove_dir_all(&folder).expect("the scratch folder goes");
    }
}
