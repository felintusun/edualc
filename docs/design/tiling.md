# Sessions side by side in one window

Status: draft, for review. Step 1 is under way.

## The problem

You work with several sessions at once. On Linux under niri, each one can have a window of its
own (Pop out), and niri lays them out as a strip of columns that you scroll through: you see two
or three sessions at once, move between them with the keyboard, and the rest wait off screen.

Windows and macOS have nothing like that. Snap layouts place a few windows in fixed halves and
quarters; nothing scrolls, and a fourth session covers one of the others. Inside Warte's window
you see one session at a time, and the others only as rows in the list, a peek of a subagent,
or a card when they wait for you.

So Warte's own window takes niri's way of laying out, for the sessions it shows. It is meant for
systems without niri or another scrolling or tiling window manager: Windows, macOS, and Linux
desktops such as GNOME or KDE. Under niri, Sway, Hyprland or i3 it is off until you turn it on
(see [Beside niri](#beside-niri-on-linux)).

## What niri does that is worth taking

- Columns in a row that is wider than the screen. Opening one never makes the others smaller;
  the row grows to the right and scrolls.
- One column has the focus. Moving the focus scrolls the row just as far as it must for that
  column to be in view.
- A column's width is a preset (a third, a half, two thirds of the window) or one you set; one
  key cycles through the presets, another gives a column the whole width.
- The keyboard does everything. The mouse can too: click to focus, drag an edge to resize,
  scroll sideways to move along the row.

What Warte doesn't take: workspaces, floating windows, windows stacked inside a column, and
anything about windows that aren't Warte's.

## A column

A column shows one session, as the window shows a session today: its top bar, the conversation,
the composer, and what waits for you there.

```
 ← Projects / proj                                    1 needs you   Usage   ⚙
 ┌ proud-moth · Claude ───┐┌ calm-otter · agy ──────┐┌ quick-wren ┄┄
 │ …                      ││ …                      ││ …
 │                        ││ ┌ Allow edit? ───────┐ ││
 │                        ││ │ Allow   Deny       │ ││
 │ ┌ Message ───────────┐ ││ └────────────────────┘ ││
 │ └────────────────────┘ ││ ┌ Message ───────────┐ ││
 └────────────────────────┘└─┴────────────────────┴─┘└ ┄┄ off screen
  focused (accent edge)
```

A session's Changes view, its plan and its Markdown preview stay in its column, over it or docked
beside its conversation, as they show today. They don't become columns of their own.

The window's top bar stays one: where you are (Projects / project), "N need you", usage and
Settings. Each column has a bar of its own with what is the session's today (its name, worktree,
mode and model, Changes, side questions). A session's side panel (side questions, a subagent you
follow) opens inside its column. The project page and the start page are what the window shows
when no column is open; opening a session from them adds a column.

## Keys and the mouse

niri's keys use the Super key, which Windows keeps for itself (Win+arrows snap windows), and
Warte already uses Alt+Left and Alt+Up to step back. The draft therefore uses Ctrl+Alt:

| Keys                         | What they do                                      |
| ---------------------------- | ------------------------------------------------- |
| Ctrl+Alt+Left / Right        | Focus the column to the left or right             |
| Ctrl+Alt+Home / End          | Focus the first or last column                    |
| Ctrl+Alt+Shift+Left / Right  | Move the focused column along the row             |
| Ctrl+Alt+R                   | Cycle the column's width through the presets      |
| Ctrl+Alt+F                   | Give the column the whole width, and back         |
| Ctrl+Alt+W                   | Close the column (the session runs on)            |
| Ctrl+K, then Enter           | Open a session in a new column right of this one  |

Clicking in a column focuses it. Dragging the gap between two columns sets the left one's width.
Shift with the wheel, or two fingers sideways on a touchpad, scrolls the row. A session that
waits for you off screen shows as a marker at that edge of the window; clicking it scrolls there.

## What changes in Warte

Today a window holds one session. `App` in `crates/core/src/app.rs` has one `chat`, one
`status`, one `process`, one attached key (`generation`), one peek, one Changes view and one
Markdown preview, and `leave` lets go of a session before another opens. The presenter writes
one `Session`, `Transcript`, `Composer` and `Prompt` model, and the Slint window reads them as
globals (about 130 reads in `ui/app.slint` alone). The page reads the same models, and it stays
one session at a time: it keeps reading the focused session's models, as it reads the one
session's now.

The daemon is ready: a line already holds several sessions, each under a key of its own
(`keys` in `crates/host/src/daemon/connection.rs`), and nothing stops a window attaching to
more than one. Pop out shows that several `App`s run fine in one process, one per window.

So the work is in the window:

1. `App` splits into what is the window's (the lists, settings, usage, devices, navigation) and
   what is a session's (conversation, status, process and key, composer, asks, peek, Changes,
   preview, comments). A window holds a row of session parts and knows which has the focus.
2. The session models stop being globals. `ui/state.slint`'s `Session`, `Transcript`,
   `Composer`, `Prompt`, `Peek`, `Changes` and `MarkdownPreview` become one struct per column,
   handed to a `SessionColumn` component as a property, and each callback names its column.
   `just present` generates them as now.
3. Each column streams its session as the one open session streams today.

## How many columns

A column starts no program. A session runs in the daemon whether a column shows it or not, so
what the programs cost is paid already today: measured on 2026-12-14, Claude Code takes about
110 MB per session, opencode's server 88 MB, and the daemon 11 MB.

What a column adds is in the window: the session's stream-json parsed into its own `Chat`, its
images decoded, its models diffed, and drawing. The window takes 104 MB today while it shows one
long session (a 4.5 MB transcript). Measured after step 1 on 2026-12-18 (Windows 11, release
build, `--standalone`): the window took 179 MB working set, 95 MB private, on a project page;
following a 3.7 MB transcript added 31 MB working set and 60 MB private, which went again as
the window opened a new session instead. A column of a long session costs about 60 MB. Drawing costs only what changes: Slint redraws the parts of the
window that changed, its list draws only the rows in view, and a column off screen draws
nothing.

The limits, in the order you meet them:

- Width. A session needs about 30rem to read and write in, more with its side panel open. That
  fits 3 columns in a 1920 px window, 4 in 2560 px and 6 in 3840 px at 100% text size.
- Attention. Past four or five sessions working at once, you no longer follow what each does;
  the off-screen markers and the waiting card carry that.
- The window's memory, which grows with each column's conversation and images.
- Your plan's usage limits, and the programs' own memory, which come with each running session,
  in a column or not.

So the row keeps live models only for the columns in view and one on either side. A column
farther away is parked: it keeps its key and its status, so it still says when it waits for you,
and drops its conversation until you scroll to it, which then loads as opening a session does
today. The window's cost then follows the screen's width, not the number of columns.

A setting caps the row, 10 by default (2 to 16). Opening one more asks to close the column you
looked at longest ago; its session runs on.

## What stays out

- Warte is not a window manager. It lays out its own sessions and nothing else.
- Rows only: no splitting in two dimensions, no columns stacked inside a column, at first.
- No workspaces of its own. The projects are already how sessions are grouped.
- No terminals or editors inside columns.
- Pop out stays. A column can still go to a window of its own, and under niri that's what you
  may prefer.

## Beside niri on Linux

Under niri you already get this layout with real windows, one per session, and niri's keys work
across Warte and your terminals and browser. The row inside the window doesn't replace that.

A setting, "Sessions side by side in this window", turns the row on. It is on by default, and
off by default when Warte finds a scrolling or tiling window manager: niri (`NIRI_SOCKET`), Sway
(`SWAYSOCK`), Hyprland (`HYPRLAND_INSTANCE_SIGNATURE`) or i3 (`I3SOCK`). Off, opening a session
replaces the one shown, as today, and Pop out gives it a window of its own. "Go to its window"
still focuses a popped-out one.

## Order of work

1. Split `App` into the window's part and one session part, with no change you can see. The
   tests stay as they are.
   Measure what one session's part costs the window.
2. Make the session models per column in the presenter and `ui/state.slint`, still showing one
   column. The page keeps reading the focused column's.
3. Several columns, behind the setting: open a session in a new column, focus moving with keys
   and clicks, closing a column. Widths are fixed halves.
4. Width presets, Ctrl+Alt+F, dragging the gap, and the off-screen markers for waiting sessions.
5. Parking the columns far from the focus, and the cap.
6. The row kept per window across restarts, in `state.json`.

A smaller first step is possible: a row where only the focused column is a full session and the
others show its latest steps read only, as Peek does, with Allow and Deny (`AnswerHosted`).
Moving the focus would attach the session and detach the last one. It needs no split of `App`,
but each move replays a transcript, and the read-only columns would be thrown away later.

## Decided

- The row is for systems without a scrolling or tiling window manager; under niri it is opt-in.
- Changes, plan and the Markdown preview stay in their session's column.
- The page stays one session at a time.
- The work starts with the split of `App`, not the read-only row.
- A window gives its processes keys from one counter, so two columns never share one with the
  daemon. A column keeps no key but its process's.
- Each program's plan is the window's: its limits, its name and its `/usage`. A session's own
  usage and what fills its context are its column's.
- Opening a session puts a fresh column in place. Only the window's things carry over: the
  model picked for a program, the composer's pasted images, the command line's prompt and Claude
  Code's sign-in.
- While the window has one column, the session's folder stays in the window's location, held
  once. It moves into the column with step 3, when a column is made for each session it shows.

## Open questions

- Ctrl+Alt with arrows, or another modifier? Some Linux desktops and graphics drivers take
  Ctrl+Alt+arrows. On Windows, Ctrl+Alt is also AltGr, which some keyboard layouts use to type
  characters.
- Is a cap of 10, with columns parked beyond one either side of the view, right?
