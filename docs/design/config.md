# Window settings and edualcd's settings in one config.toml

Status: decided and built 2026-12-14. The Android app keeps no window settings yet.

## Where it stands

`~/.config/edualc/config.toml` holds what you might set by hand, and `~/.local/state/edualc/state.json`
what edualc keeps for itself (trusted folders, pins, recent projects, the composer's height). Only
edualcd writes either file. A window takes its settings from the edualcd it reaches, and so a
window reaching another machine shows that machine's text size and colours, and is refused a
change to them (see [remote.md](../remote.md#how-it-is-kept-safe)).

A missing key reads as its default. But a key, once written, stays written: moving from the old
`settings.json` wrote every key, and setting a value back to its default writes the default.

## What changes

One file still, `config.toml`, with the window's keys and edualcd's keys side by side. It holds
only what differs from the defaults. A machine that only reaches others has no edualcd keys in it;
one that runs only edualcd has no window keys.

- **Defaults are dropped.** Whenever edualc writes `config.toml`, it removes every key that equals
  its default. Running it again changes nothing. This also cleans the files written by the move
  from `settings.json`. There is no version key: a file without one is version 0, and one comes
  with the first change that needs a migration.
- **The window's keys belong to the window.** They are read from the machine the window runs on,
  whatever edualcd it reaches: text size, look, dark or light, send key, the language of Han text,
  notifications, speech, the editor, and how the start page sorts projects. A window reaching
  another machine ignores the window keys that edualcd sends. The page in a browser keeps them in
  the browser's `localStorage` for edualcd's address, so each browser keeps its own.
- **Each writes its own keys.** The window writes the window's keys, edualcd writes its own. Each
  reads the file again and changes only its key, under a file lock (`std::fs::File::lock`), and
  replaces the file whole, as now.
- **Changes reach every window live.** edualcd and every window watch the config folder, filtered
  by the file's name (an editor or our own writer replaces the file, so a watch on the file alone
  goes quiet). A file that doesn't parse leaves the last good settings in place until it does. A
  hand edit takes effect at once.
- **A look per machine.** A window can take a look of its own for each paired edualcd, kept in the
  window's `config.toml` and absent until chosen:

  ```toml
  look = "gruvbox"

  [servers.desktop]
  look = "nord"
  ```

- **The machine is named.** A window reaching another machine shows its name, as paired, in the
  top bar before the project, and in the window title.

## A remote window

A window reaching another machine hides what only a window on edualcd's machine may do: Trust
this folder (its trust card offers only "Start without its settings"), Trust for Claude Code, the
API key, New project, Open a folder, Open in your editor, Shut down, the devices and program
defaults. On a machine whose `config.toml` has no window keys, it starts with the defaults, as a
local window there would.

## Later

Two files, a window's and edualcd's, if one turns out to be too much to share.
