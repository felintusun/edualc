# Warte

<img src="assets/io.github.felintusun.warte.svg" alt="" width="72" align="right">

A desktop app for coding agents.

Warte uses the programs you already have installed, so your login, settings and sessions stay
with them. Sessions keep running after you close the window.

![A conversation: Claude explains why GPS noise inflates the elevation gain, its edits folded into one line](docs/screenshots/fixed.webp)

There is an [in-browser demo](https://felintusun.github.io/warte/) with a scripted Claude.

## Install

Linux (Wayland) and Windows are supported. On macOS, Warte builds from source; there is no
package yet.

The [latest release](https://github.com/felintusun/warte/releases/latest) has packages for
Debian and Ubuntu (`.deb`), Fedora (`.rpm`), other Linux (`.tar.gz`) and Windows (`-setup.exe`
or `.zip`). On Arch, run `makepkg -si` in [`dist/aur/warte`](dist/aur/warte), or in
[`dist/aur/warte-git`](dist/aur/warte-git) for main. On Windows, Scoop installs it too:

```sh
scoop bucket add warte https://github.com/felintusun/warte
scoop install warte
```

Otherwise, build main from source:

```sh
cargo install --locked --git https://github.com/felintusun/warte warten
```

To paste images on Linux, install `wl-clipboard`. For remote access from a browser or Android
phone, install `wartend` too (see [docs/remote.md](docs/remote.md)).

## CLI usage

```sh
warten [DIR] [PROMPT]
warten --resume SESSION
warten --backend agy DIR
warten --standalone DIR
```

`--standalone` runs the sessions inside the window's process instead of the daemon. Nothing
listens on a socket or the network, and the sessions end when you close the window.

The config file is `~/.config/warte/config.toml` on Linux,
`~/Library/Application Support/warte/config.toml` on macOS, and `%APPDATA%\warte\config.toml` on
Windows.

## Features

[docs/features.md](docs/features.md) describes each feature, and [docs/remote.md](docs/remote.md)
how to reach the daemon from a browser or an Android phone.

## Limits

- Switching to the terminal window of another session only works under niri.
- On Windows image decoding isn't sandboxed.
- No `@` file mentions yet. Images can be pasted, not dropped.
- opencode doesn't report usage.
- Slint is built from a fork until the changes Warte needs are released.

## Dev and Build

`just run` builds and starts the app and its daemon.
Run `just` to see the other recipes.

## License

GPL-3.0-or-later.
