//! The editor or IDE a session's folder opens in.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// An editor or IDE, started with a folder as its one argument.
#[cfg_attr(test, derive(bolero::TypeGenerator))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Editor {
    #[serde(rename = "vscode")]
    VsCode,
    Cursor,
    Zed,
    SublimeText,
    /// IntelliJ IDEA.
    Idea,
    #[serde(rename = "rustrover")]
    RustRover,
    /// A program named in `config.toml`, by its path or by its name on PATH.
    Other(#[cfg_attr(test, generator(crate::ipc::generate::path()))] PathBuf),
}

impl Editor {
    /// The editors looked for on PATH, in the order they are offered.
    pub const KNOWN: [Self; 6] = [
        Self::VsCode,
        Self::Cursor,
        Self::Zed,
        Self::SublimeText,
        Self::Idea,
        Self::RustRover,
    ];

    /// Returns its name as its makers write it; another program's file name.
    pub fn name(&self) -> String {
        match self {
            Self::VsCode => "VS Code".to_owned(),
            Self::Cursor => "Cursor".to_owned(),
            Self::Zed => "Zed".to_owned(),
            Self::SublimeText => "Sublime Text".to_owned(),
            Self::Idea => "IntelliJ IDEA".to_owned(),
            Self::RustRover => "RustRover".to_owned(),
            Self::Other(program) => program.file_stem().map_or_else(
                || program.display().to_string(),
                |stem| stem.to_string_lossy().into_owned(),
            ),
        }
    }

    /// Returns the names its command-line launcher goes by.
    #[cfg(not(target_arch = "wasm32"))]
    fn launchers(&self) -> &'static [&'static str] {
        match self {
            Self::VsCode => &["code"],
            Self::Cursor => &["cursor"],
            // Arch's and Fedora's packages name Zed's `zeditor`.
            Self::Zed => &["zed", "zeditor"],
            Self::SublimeText => &["subl"],
            // JetBrains' Toolbox makes `idea`; an IDE's own `bin` folder has `idea64`.
            Self::Idea => &["idea", "idea64"],
            Self::RustRover => &["rustrover", "rustrover64"],
            Self::Other(_) => &[],
        }
    }

    /// Returns the program that starts it: found on `path`, the value of a `PATH` variable, or
    /// where `config.toml` names it.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn program_on(&self, path: &std::ffi::OsStr) -> Option<PathBuf> {
        if let Self::Other(program) = self {
            if program.components().count() > 1 {
                return program.is_file().then(|| program.clone());
            }
            return find_on(path, program.as_os_str());
        }
        self.launchers()
            .iter()
            .find_map(|launcher| find_on(path, std::ffi::OsStr::new(launcher)))
    }

    /// Returns the known editors on `path`, the value of a `PATH` variable.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn found_on(path: &std::ffi::OsStr) -> Vec<Self> {
        Self::KNOWN
            .into_iter()
            .filter(|editor| editor.program_on(path).is_some())
            .collect()
    }
}

/// Returns the first program called `name` in `path`'s folders.
#[cfg(not(target_arch = "wasm32"))]
fn find_on(path: &std::ffi::OsStr, name: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path).find_map(|folder| runnable_in(&folder, name))
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
fn runnable_in(folder: &std::path::Path, name: &std::ffi::OsStr) -> Option<PathBuf> {
    let candidate = folder.join(name);
    candidate.is_file().then_some(candidate)
}

/// Windows finds a program named without its ending by trying the endings in `PATHEXT`; we try
/// the three editors' launchers have: `subl.exe`, `code.cmd`, an IDE's `idea.bat`.
#[cfg(windows)]
fn runnable_in(folder: &std::path::Path, name: &std::ffi::OsStr) -> Option<PathBuf> {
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// A folder of the test's own with these files in it, and it as a `PATH` value.
    fn folder_with(label: &str, files: &[&str]) -> (PathBuf, std::ffi::OsString) {
        let folder = std::env::temp_dir().join(format!("edualc-{label}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        for file in files {
            std::fs::write(folder.join(file), "").expect("a launcher");
        }
        let path = std::env::join_paths([&folder]).expect("a PATH value");
        (folder, path)
    }

    #[test]
    fn editors_are_found_by_their_launchers() {
        #[cfg(windows)]
        let files = ["code.cmd", "zed.exe", "idea64.exe", "notes.txt"];
        #[cfg(unix)]
        let files = ["code", "zeditor", "idea64", "notes.txt"];
        let (folder, path) = folder_with("editors-found", &files);
        assert_eq!(
            Editor::found_on(&path),
            [Editor::VsCode, Editor::Zed, Editor::Idea]
        );
        std::fs::remove_dir_all(&folder).expect("cleaned up");
    }

    #[test]
    fn another_program_is_found_by_name_or_path() {
        #[cfg(windows)]
        let (launcher, named) = ("kate.exe", "kate");
        #[cfg(unix)]
        let (launcher, named) = ("kate", "kate");
        let (folder, path) = folder_with("editor-other", &[launcher]);
        let by_name = Editor::Other(PathBuf::from(named));
        assert_eq!(by_name.program_on(&path), Some(folder.join(launcher)));
        let by_path = Editor::Other(folder.join(launcher));
        assert_eq!(
            by_path.program_on(std::ffi::OsStr::new("")),
            Some(folder.join(launcher))
        );
        let gone = Editor::Other(folder.join("gone"));
        assert_eq!(gone.program_on(&path), None);
        assert_eq!(by_name.name(), "kate");
        std::fs::remove_dir_all(&folder).expect("cleaned up");
    }
}
