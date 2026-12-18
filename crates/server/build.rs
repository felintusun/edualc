//! Writes the Lucide icons the page's code names (`Lucide::<Icon>`) as an enum for the page, so its
//! wasm carries only those, and every one is used.

use std::fmt::Write as _;
use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("run by cargo"));
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("run by cargo"));
    let sources = manifest.join("src");
    println!("cargo:rerun-if-changed={}", sources.display());
    let mut text = String::new();
    read_sources(&sources, &mut text);
    let mut variants = String::new();
    let mut svgs = String::new();
    for icon in lucide_static_svg::Icon::all() {
        let name = icon.to_string();
        let variant: String = name
            .split('-')
            .map(|part| {
                let mut chars = part.chars();
                chars.next().map_or_else(String::new, |first| {
                    first.to_ascii_uppercase().to_string() + chars.as_str()
                })
            })
            .collect();
        if names_icon(&text, &variant) {
            let svg = std::str::from_utf8(icon.svg_bytes()).expect("an SVG is text");
            writeln!(variants, "    {variant},").expect("written to a string");
            writeln!(svgs, "            Self::{variant} => {svg:?},").expect("written to a string");
        }
    }
    let code = format!(
        "/// The Lucide icons the page's code names (`Lucide::<Icon>`), each as its SVG.\n#[derive(Debug, Clone, Copy, PartialEq, Eq)]\npub enum Lucide {{\n{variants}}}\n\nimpl Lucide {{\n    /// Its SVG.\n    pub fn svg(self) -> &'static str {{\n        match self {{\n{svgs}        }}\n    }}\n}}\n"
    );
    std::fs::write(out.join("icons.rs"), code).expect("write the icons");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_windows_resources(&manifest, &out);
    }
}

/// Embeds the app icon and `VERSIONINFO` resource into `wartend.exe` on Windows.
fn embed_windows_resources(manifest: &std::path::Path, out: &std::path::Path) {
    let icon_source = manifest.join("../../assets/io.github.felintusun.warte.ico");
    println!("cargo:rerun-if-changed={}", icon_source.display());
    std::fs::copy(&icon_source, out.join("warte.ico")).expect("copy Windows icon");

    let major = std::env::var("CARGO_PKG_VERSION_MAJOR").expect("CARGO_PKG_VERSION_MAJOR");
    let minor = std::env::var("CARGO_PKG_VERSION_MINOR").expect("CARGO_PKG_VERSION_MINOR");
    let patch = std::env::var("CARGO_PKG_VERSION_PATCH").expect("CARGO_PKG_VERSION_PATCH");
    let rc = format!(
        r#"1 ICON "warte.ico"

1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "Felin Tusun"
            VALUE "FileDescription", "Warte daemon"
            VALUE "FileVersion", "{major}.{minor}.{patch}.0"
            VALUE "InternalName", "wartend.exe"
            VALUE "LegalCopyright", "Copyright 2026 Felin Tusun"
            VALUE "OriginalFilename", "wartend.exe"
            VALUE "ProductName", "Warte"
            VALUE "ProductVersion", "{major}.{minor}.{patch}.0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 0x04b0
    END
END
"#
    );
    let rc_path = out.join("wartend.rc");
    std::fs::write(&rc_path, rc).expect("write Windows resource script");
    embed_resource::compile(&rc_path, embed_resource::NONE)
        .manifest_required()
        .expect("compile Windows resources");
}

/// Reads the text of every Rust source under `folder` into `into`.
fn read_sources(folder: &std::path::Path, into: &mut String) {
    for entry in std::fs::read_dir(folder).expect("the page's sources") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            read_sources(&path, into);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            into.push_str(&std::fs::read_to_string(&path).expect("a source"));
        }
    }
}

/// Returns whether `text` says `Lucide::<variant>` as a whole word.
fn names_icon(text: &str, variant: &str) -> bool {
    let needle = format!("Lucide::{variant}");
    text.match_indices(&needle).any(|(at, _)| {
        text[at + needle.len()..]
            .chars()
            .next()
            .is_none_or(|next| !next.is_alphanumeric() && next != '_')
    })
}
