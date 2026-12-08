# edualc

<img src="assets/io.github.felintusun.edualc.svg" alt="" width="72" align="right">

A desktop app for the coding agents Claude Code, Antigravity CLI (agy) and opencode.

edualc starts the CLI you already have installed, so your login, settings and sessions stay where
that CLI keeps them. A small daemon keeps sessions running after you close the window.

Before a session starts in a folder, edualc shows what the folder would run (hooks, MCP servers,
environment variables) and asks whether you trust it. The daemon only listens on the network if
you tell it to.

![A conversation: Claude explains why GPS noise inflates the elevation gain, its edits folded into one line](docs/screenshots/fixed.webp)

There is an [in-browser demo](https://felintusun.github.io/edualc/) with a scripted Claude.

## Install

Linux (Wayland) and Windows are supported. On Windows only Claude Code works for now. macOS is in
progress ([#17](https://github.com/felintusun/edualc/pull/17)). You need at least one of the three
CLIs, logged in.

There are no releases yet. On Arch, run `makepkg -si` in
[`dist/aur/edualc-git`](dist/aur/edualc-git). Otherwise:

```sh
cargo install --locked --git https://github.com/felintusun/edualc edualc
cargo install --locked --git https://github.com/felintusun/edualc edualc-server --features server
```

To paste images on Linux, install `wl-clipboard`. On Windows, keep `edualc.exe` and `edualcd.exe`
in the same folder, which is where `cargo install` puts them. `edualc.exe --standalone` works
without `edualcd.exe`; built from a checkout (where `.cargo/config.toml` applies), it also needs no
Visual C++ runtime.

## Use

```sh
edualc [DIR] [PROMPT]
edualc --resume SESSION
edualc --backend agy DIR
edualc --standalone DIR
```

`--standalone` runs the sessions inside the window's process instead of the daemon. Nothing
listens on a socket or the network, and the sessions end when you close the window.

The config file is `~/.config/edualc/config.toml`, or `%APPDATA%\edualc\config.toml` on Windows.
The daemon can also serve the app to a browser or an Android phone, see
[docs/remote.md](docs/remote.md). [docs/features.md](docs/features.md) describes each feature in
detail.

## Limits

- Switching to the terminal window of another session only works under niri.
- On Windows there is no agy or opencode, and image decoding isn't sandboxed.
- No `@` file mentions yet. Images can be pasted, not dropped.
- opencode doesn't report usage.
- Slint is built from a fork until the changes edualc needs are released.

## Building

`just run` builds and starts the app and its daemon. Run `just` to see the other recipes.

## License

GPL-3.0-or-later.
