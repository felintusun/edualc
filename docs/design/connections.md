# Machines: pairing, and reaching more than one edualcd

Status: draft, for review. Nothing here is built. It takes up steps 2 to 4 of
[pairing.md](pairing.md)'s order of work and says what the window shows for them.

## Where it stands

The window reaches one edualcd, chosen when it starts: this machine's, or a paired one with
`edualc --server NAME`. Pairing is on the command line (`edualcd --pair` on one machine,
`edualc --pair` on the other), and the pairings are kept in `pairings.json` in edualc's state
folder (`crates/slint/src/start.rs`). The window doesn't say which edualcd it reached.

The Android app already has the screen the desktop lacks: "Your edualcds", a list you reach one
from, forget one in, and pair another from by its address (`crates/server/src/android.rs`).

On edualcd's machine, Settings → Daemon lists the devices paired with it, each with "Connected"
or not and when it paired, and a Forget button. It has no way to pair one: the list says to run
`edualcd --pair`. Settings has seven tabs and no room for more.

A window on Linux can't reach an edualcd over Bluetooth yet: `ipc::bluetooth::connect` is built
for Windows only and returns `Unsupported` elsewhere. edualcd serves Bluetooth on both Linux and
Windows. So today a Windows window pairs over Bluetooth, and a Linux window only over the network.

## The proposal

A page of its own, Machines, for both sides: the edualcds this window reaches, and, on edualcd's
own machine, the devices that reach it. The top bar names the edualcd the window shows, and
clicking the name opens the page.

One window shows one edualcd at a time. Switching to another is one click, and replaces what the
window shows.

### Which edualcds the window knows

This machine's edualcd comes first, then each paired one, by the name it was paired as. A row
says how the window reaches it and whether it does now:

- This machine: always there; the window starts its edualcd if none runs.
- Network, `host:port`: reached now, or not reached, and when it was last reached.
- Bluetooth, the device's name as the system has it: the same. On Linux the row says the window
  can't reach it over Bluetooth yet, rather than trying.

The window learns "reached now" only for the edualcd it shows. For the others it shows when it
last reached them, which it keeps beside the pairing. It doesn't try each one in the background
to light a dot: over Bluetooth that wakes the radio and takes seconds per device.

A row's menu: Connect, Rename, Forget. Forget asks first, and says the token goes with it and the
device stays listed on the other machine until it is forgotten there too, as the Android app
says now.

### One edualcd at a time, or several in one window

Several in one window would show every machine's projects on the start page, and the "N need
you" list across all of them. That is the appeal: you see a session on the notebook
waiting while you work on the desktop.

Against it:

- Every part of the window that speaks to edualcd assumes one: the line, `Settings`, trust,
  usage, the start page's projects, messages between sessions (which can't cross edualcds), the
  Changes view. Each would need a "which edualcd" added, and each answer merged.
- A folder is a folder on one machine. A start page of projects from several machines needs the
  machine in every row, and a new session needs it chosen.
- Over Bluetooth, a line is slow and one per pair of machines is what the radio does well.

So one edualcd per window, and switching is fast: the window drops its line, reaches the other
edualcd, and opens its start page, without restarting the program. More than one at once is a
second window: `edualc --server notebook` beside your local one, which niri or Windows places as
any window.

Attention across machines can come later without merging everything: a small line per paired
edualcd that asks only how many sessions wait for you, shown as a count on its row and in the
top bar. That is a step of its own, after this one.

### Pairing a new edualcd

"Pair with another machine" on the Machines page opens a short flow:

1. Found over Bluetooth (Windows, and Linux once it dials): the machines the system has paired
   with that offer edualcd's service, as pairing step 2 finds them. Each row is the system's
   name for the machine. If none is found, the page says to pair the two machines in the
   system's Bluetooth settings first. On Windows a button opens them (`ms-settings:bluetooth`);
   on Linux the page says it in words, as there is no one way to open them across desktops.
2. Or by address: a field that takes `host:port`, or a whole address (`https://…#join=…`,
   `bt://…#join=…`), pasted.
3. The code: once a machine is chosen or `host:port` typed, a field for the short code
   (`7-acorn-ember`). A pasted whole address needs none.
4. A name, filled with the machine's name and changeable.

Pairing then connects to it. A wrong code says so and that it is spent, so you ask for another
on the other machine. If the other machine paused pairing after three wrong codes, the window
says until when.

On Linux, step 1 is replaced by one line: "Bluetooth from this machine isn't there yet: use the
network, or pair from a Windows machine." It goes once a Linux window dials Bluetooth (see the
order of work).

### Devices that reach this machine

On the edualcd's own machine, the page has a second part: the devices paired with it.

Each device row: its name, how it reached edualcd last (network or Bluetooth), whether it is
connected now, and when it was last seen. Forget asks first, cuts its open lines, and lets it in
no more, as now. Today edualcd keeps only when a device joined and how many lines it has open;
the transport and when it was last seen are new, kept in `devices.json`, and change the wire
(`Device` gains two fields, `PROTOCOL` goes up).

"Pair a device" asks edualcd for a code (`Act::Invite`) and shows:

- the short code, large, and how long it is good for, counting down;
- the long address with Copy, and as a QR code, for the Android app;
- which ways edualcd serves now (network at `host:port`, Bluetooth at its address), as the address
  differs for each;
- once a device joins with it: its name, and a new code is asked for only if you press again.

If edualcd serves neither the network nor Bluetooth, the panel says so and how to turn one on,
instead of a code no device could use. If pairing is paused after three wrong codes in a row,
it says until when (edualcd answers `DevicesRefused::Blocked { until }`), and no code is shown.

Only a window on edualcd's machine sees this part, as Settings → Daemon's list is today. A window
reaching another edualcd sees only the first part.

### Where it lives

A page of its own, not a tab in Settings. Settings is for how this window and its programs
behave; machines and devices are places and the connections between them, and they grow (found
devices, a QR code, a flow of steps) past what a settings row holds. A page also opens from the
top bar's name and from the start page, where you look for "which machine am I on". Settings →
Daemon keeps "Shut down", and its Devices list moves to the page.

## Mock-ups

The top bar, reaching a paired notebook:

```
┌──────────────────────────────────────────────────────────────────────────────┐
│ ◧  edualc   ▸ notebook (Bluetooth) ▾                     usage 42%   ⚙       │
└──────────────────────────────────────────────────────────────────────────────┘
```

Machines, on the desktop that runs an edualcd and has paired with the notebook:

```
┌ Machines ───────────────────────────────────────────────────────────────────┐
│                                                                             │
│  This window shows                                                          │
│  ● This machine (kibou)                       shown now                     │
│  ○ notebook        Bluetooth · last reached 2 hours ago      Connect   ⋯    │
│  ○ build-box       192.168.1.20:7878 · not reached since 3 Dec  Connect ⋯   │
│                                                                             │
│  [ Pair with another machine ]                                              │
│                                                                             │
│  Devices that reach this machine                                            │
│  Pixel 8 (Android)      network · connected now                  Forget     │
│  PAE-NB-34RGXMI6        Bluetooth · last seen yesterday          Forget     │
│                                                                             │
│  [ Pair a device ]                                                          │
└─────────────────────────────────────────────────────────────────────────────┘
```

Pair a device:

```
┌ Pair a device ──────────────────────────────────────────────────────────────┐
│                                                                             │
│      Type this on the other machine            ┌─────────────┐              │
│                                                │ ▄▄▄ ▄ ▄ ▄▄▄ │              │
│          7-acorn-ember                         │ █ █ ▄█▄ █ █ │   Scan with  │
│                                                │ ▀▀▀ ▀ █ ▀▀▀ │   the app    │
│      Good for 4:12. Taken once.                └─────────────┘              │
│                                                                             │
│  Bluetooth   bt://AC:F2:3C:35:36:1A/#join=…             Copy                │
│  Network     https://kibou:7878/#join=…                 Copy                │
│                                                                             │
│                                                          Done               │
└─────────────────────────────────────────────────────────────────────────────┘
```

Pair a device, paused:

```
│  Pairing is paused until 15:42, after 3 wrong codes in a row.               │
```

Pair with another machine, on Windows:

```
┌ Pair with another machine ──────────────────────────────────────────────────┐
│                                                                             │
│  Found over Bluetooth                                                       │
│  ○ kibou                                                                    │
│  ○ KIBOU-WIN                                                                │
│  Not listed? Pair the machines in Windows first.  [ Bluetooth settings ]    │
│                                                                             │
│  Or by address   [ host:port, or a whole address                       ]    │
│                                                                             │
│  Code            [ 7-acorn-ember        ]                                   │
│  Name            [ kibou                ]                                   │
│                                                                             │
│                                                       Cancel    Pair        │
└─────────────────────────────────────────────────────────────────────────────┘
```

On Linux the "Found over Bluetooth" part is the one line about Bluetooth not being there yet.

## Order of work

These follow pairing.md's steps 2 to 4, with what the page needs added.

1. The top bar names the edualcd the window shows; the window switches to another without
   restarting. This is where "one at a time" is built, before any page lists more than one.
2. Pairing step 2, finding over Bluetooth, on Windows: list the system's paired devices, ask each
   for edualcd's service, and `edualc --pair 7-acorn-ember` alone tries the ones found.
3. A Linux window dials Bluetooth: an RFCOMM socket to the address and the channel BlueZ's SDP
   record names, and finding by the `UUIDs` BlueZ keeps for each paired device. Until it lands,
   Linux shows the line above.
4. Pairing step 3, the Machines page's second part: devices with transport and last seen (a
   `PROTOCOL` bump), Pair a device with the QR code, the pause shown. Settings → Daemon's list
   moves here.
5. Pairing step 4, the page's first part: the edualcds known, Connect, Rename, Forget, Pair with
   another machine with the Bluetooth settings button on Windows.
6. Later, and on its own: a count of sessions waiting on each paired edualcd.

## Open questions

- The page's name: Machines, Connections, or edualcds as the Android app says?
- Is one edualcd per window right for you, with a second window for a second machine, or do you
  want sessions from several in one window despite the cost?
- Should switching edualcd keep the window's place (the project, if the other machine has it), or
  always open the start page?
- Is a background count of waiting sessions per paired edualcd worth a line to each, and over
  Bluetooth too?
- Should a device's name be editable on edualcd's side ("my phone" rather than "Android")?
- Does the Android app get the same page layout, or keep its own start screen?
