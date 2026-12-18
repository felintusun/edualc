//! Compiles the UI and writes the Lucide icons it uses.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("run by cargo"));
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("run by cargo"));
    let icons = write_icons(&out);
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .with_library_paths(HashMap::from([("lucide".to_owned(), icons.clone())]));
    let input = manifest.join("../../ui/app.slint");
    let dependencies = slint_build::compile_with_output_path(&input, out.join("window.rs"), config)
        .unwrap_or_else(|error| panic!("failed to compile {}: {error}", input.display()));
    for path in dependencies {
        if !path.starts_with(&icons) {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_windows_resources(&manifest, &out);
    }
}

/// Embeds the app icon and `VERSIONINFO` resource into `warten.exe` on Windows.
fn embed_windows_resources(manifest: &Path, out: &Path) {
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
            VALUE "FileDescription", "Warte"
            VALUE "FileVersion", "{major}.{minor}.{patch}.0"
            VALUE "InternalName", "warten.exe"
            VALUE "LegalCopyright", "Copyright 2026 Felin Tusun"
            VALUE "OriginalFilename", "warten.exe"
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
    let rc_path = out.join("warten.rc");
    std::fs::write(&rc_path, rc).expect("write Windows resource script");
    embed_resource::compile(&rc_path, embed_resource::NONE)
        .manifest_required()
        .expect("compile Windows resources");
}

/// Writes every Lucide icon to `$OUT_DIR/lucide/<name>.svg`; Slint embeds only those used.
fn write_icons(out: &Path) -> PathBuf {
    let dir = out.join("lucide");
    std::fs::create_dir_all(&dir).expect("create the icon directory");
    for icon in lucide_static_svg::Icon::all() {
        std::fs::write(dir.join(format!("{icon}.svg")), icon.svg_bytes()).expect("write an icon");
    }
    dir
}
