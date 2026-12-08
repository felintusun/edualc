//! Finding a program on PATH as the system's shell would.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Returns the first program called `name` in the folders of this process's `PATH`.
pub fn find(name: &OsStr) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| find_in(&path, name))
}

/// Returns the first program called `name` in `path`'s folders, `path` being a value of `PATH`.
pub fn find_in(path: &OsStr, name: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path).find_map(|folder| runnable_in(&folder, name))
}

#[cfg(unix)]
fn runnable_in(folder: &Path, name: &OsStr) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;

    let candidate = folder.join(name);
    let meta = std::fs::metadata(&candidate).ok()?;
    (meta.is_file() && meta.permissions().mode() & 0o111 != 0).then_some(candidate)
}

/// Windows finds a program named without its ending by trying the endings in `PATHEXT`; we try
/// the three programs install with: `agy.exe`, npm's `opencode.cmd`, an IDE's `idea.bat`.
#[cfg(windows)]
fn runnable_in(folder: &Path, name: &OsStr) -> Option<PathBuf> {
    let named = folder.join(name);
    if named.extension().is_some() && named.is_file() {
        return Some(named);
    }
    ["exe", "cmd", "bat"]
        .into_iter()
        .map(|ending| {
            let mut file = named.clone().into_os_string();
            file.push(".");
            file.push(ending);
            PathBuf::from(file)
        })
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_found_as_the_shell_finds_it() {
        let folder = std::env::temp_dir().join(format!("edualc-on-path-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        #[cfg(windows)]
        let [opencode, agy] = ["opencode.cmd", "agy.exe"];
        #[cfg(unix)]
        let [opencode, agy] = ["opencode", "agy"];
        for file in [opencode, agy, "notes.txt"] {
            std::fs::write(folder.join(file), "").expect("a file");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for file in [opencode, agy] {
                std::fs::set_permissions(folder.join(file), std::fs::Permissions::from_mode(0o755))
                    .expect("executable");
            }
            // A non-executable file named `claude` in PATH is skipped.
            std::fs::write(folder.join("claude"), "").expect("a non-executable file");
        }
        let path = std::env::join_paths([&folder]).expect("a PATH value");
        assert_eq!(
            find_in(&path, OsStr::new("opencode")),
            Some(folder.join(opencode))
        );
        assert_eq!(find_in(&path, OsStr::new("agy")), Some(folder.join(agy)));
        assert_eq!(find_in(&path, OsStr::new("notes")), None);
        assert_eq!(find_in(&path, OsStr::new("claude")), None);
        std::fs::remove_dir_all(&folder).expect("cleaned up");
    }
}
