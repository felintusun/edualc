//! edualc's native window, drawn with Slint; built for the browser, the demo.

// A release build on Windows is a window, not a console program: started from Explorer, it
// opens no console beside it. What it prints, its help among it, then goes nowhere.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

// The app's modules, under the names this crate's modules know them by.
use edualc_core::*;

mod appearance;
mod colourist;
#[cfg(not(target_arch = "wasm32"))]
mod connect;
mod highlight;
mod mermaid;
#[cfg(not(target_arch = "wasm32"))]
mod seat;
#[cfg(not(target_arch = "wasm32"))]
mod start;
#[cfg(windows)]
mod toast;
#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(not(target_arch = "wasm32"))]
mod windows;

/// The UI Slint compiles from `ui/app.slint` (see `build.rs`).
// Slint's code, not ours: it indexes and discards results as it likes. Only what it trips is let
// off, and only here.
#[allow(
    clippy::indexing_slicing,
    clippy::let_underscore_must_use,
    clippy::let_underscore_untyped,
    reason = "Slint's generated code"
)]
mod generated {
    include!(concat!(env!("OUT_DIR"), "/window.rs"));
}
mod ui;

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<std::process::ExitCode, slint::PlatformError> {
    start::main()
}

/// Starts the demo as the page loads it.
#[cfg(target_arch = "wasm32")]
fn main() {
    web::main();
}
