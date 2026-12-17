# In a browser, or from another machine

wartend, the daemon the window starts, can also serve windows that aren't on this machine: a web
page that is the same window, and an Android app. How it does that safely is
[below](#how-it-is-kept-safe).

## Serving the page

1. Run `systemctl --user enable --now wartend`. It listens on the loopback address.
2. Run `wartend --pair`. It prints an address that opens the page, or pairs a window or the app.
   The address holds a join code, good for one of them, within 5 minutes. Run it again for the
   next.

`wartend tui`, or `wartend rat`, shows in the terminal what the wartend that runs serves and the
devices that joined it. Its Pair view shows the address as a QR code for a phone to scan, and a
new one once a device joined with it or it expired. It changes nothing but the join codes it
asks for.

To reach wartend from other machines, see the comments in `wartend.service`. `wartend --demo`
serves the page to anyone, with a script in place of Claude Code, on a demo project.

## Over Bluetooth (Linux or Windows host, Windows window)

When two machines aren't on the same Wi-Fi, `wartend` on Linux or Windows can also accept windows
over Bluetooth Classic RFCOMM, with the same pinned TLS certificate and the same devices inside
the Bluetooth stream:

1. Pair the two machines once in your OS Bluetooth settings. (Note: if a machine dual-boots Linux
   and Windows on the same Bluetooth adapter, re-pairing in one OS invalidates the link key in
   the other.)
2. On the machine that runs your sessions, run `wartend --bluetooth` (alone, or alongside
   `--listen`).
3. Run `wartend --pair`. It prints an address for each way wartend serves, as
   `bt://AA:BB:CC:DD:EE:FF/#join=…&fingerprint=…` for Bluetooth, and a short code to type, as
   `7-acorn-ember`, with the command that pairs with it.
4. On the other machine, pair with `warten --pair bt://AA:BB:CC:DD:EE:FF 7-acorn-ember`, or with
   `warten --pair "bt://…#join=…"`, then connect with `warten --server <name>`. Over the network,
   `host:port` takes the place of `bt://…`.

## On Android

The app lists the wartends it's paired with, and pairs with another by the address
`wartend --pair` prints. When it starts, it reaches the one it reached last and opens the session
it showed last there. A demo's address (`http://host:port/`) works too, and the window says its
connection isn't encrypted. "Choose another wartend" in the settings goes back to the list. The
app keeps its pairings out of Android's backups.

Links open in Android's browser, notifications are Android's (it asks the first time the window
opens), and the composer's image button pastes the clipboard's image. On the screen's keyboard,
Enter starts a new line and the send button sends; on a keyboard with keys, Enter sends.

The app keeps its connection only while it's on screen. Android stops an app in the background;
the app reaches wartend again when it comes back, so you hear of a session waiting for you only
then. It draws images on the window's thread, which many large ones slow down.

## How it is kept safe

A window on this machine still uses the Unix socket, with its checks. `wartend --listen ADDRESS`
also accepts connections at `/api/line` over TLS, each one more window of the same daemon.

On its first start, wartend makes a certificate for itself and keeps it in
`$XDG_STATE_HOME/wartend`, a folder that is yours alone. A window trusts exactly the certificate
it paired with, by its SHA-256, whatever it names or is signed by.

Each window that isn't on this machine (the page in a browser, the app, a window elsewhere) is a
device of its own, with a token of its own:

- `wartend --pair` asks the wartend that runs for a join code, and prints
  `https://host:port/#join=…&fingerprint=…`. The code is in the fragment, which is never sent to
  a server. wartend keeps it in memory alone; it lets one device join, once, within 5 minutes,
  and only the 8 newest are taken.
- It prints a short code too, a number and two words from the EFF's large word list, for a
  window to pair with where typing the address is too much. The window and wartend check it with
  SPAKE2, which shows neither side the code: each then proves the key it gave over the
  certificate the window saw, so no one between them can pass the exchange along, and the
  window pins that certificate. One device at a time pairs with a code. A wrong code is spent,
  and so is a code whose device goes away before its proof; after 3 of these in a row, wartend
  voids every code, makes none for 15 minutes, and checks no proof meanwhile. Either code of one
  `--pair` is taken once.
- A device joins by showing the code, with a name: its host's for a window, "Android" for the
  app, the browser's platform for the page. wartend answers with the device's id and a new token,
  and keeps them in `devices.json` in its folder. The window keeps them with the wartends it
  paired with, the app in its own files, the page in the browser's storage for that address.
- From then on a device shows, in its first frame, an HMAC-SHA256 under its token of the
  protocol, its id and the certificate's SHA-256, of at most 1 KiB and within 5 seconds, or is
  closed with nothing else read. The token isn't sent; the proof is compared in constant time,
  and is never in an address, since proxies and servers log those.
- Tokens and codes are held in memory that is cleared when they go, and logs never show them.
- Settings in Warte's window on this machine lists the devices; forgetting one cuts its open
  connections and lets it in no more.

A device drives the agents; it doesn't run this machine. wartend takes from it only what names
a project this machine has worked in: starting and resuming sessions there, reading their
transcripts by session, their changes and their Markdown files. It refuses a device a
transcript named by its path, a file outside its project, and any other folder. A device sees
the running sessions of those projects only, and reads, answers or ends a session by its id
only if the session is in one of them. Its Doctor page lists which programs this machine has,
not where they or wartend's files are. What wartend refuses a window shows a moment in the
window's top bar. Only a window on
this machine changes Warte's settings, trusts a folder, stores the API key, makes a project,
deletes a session, changes a program's defaults, manages the devices or stops wartend. A
session a device starts is your own, never one another session started, and in a folder this
machine hasn't trusted it starts without the folder's own settings. What an agent does on this machine once it runs is still up to the agent and its
program's own permissions.

A connection that speaks another protocol is refused before the WebSocket opens. A connection is
pinged every 15 seconds and dropped after 45 seconds in which nothing came from it.

## Building the page and the app

`just release-build` builds the window and wartend with its page; it needs
[dioxus-cli](https://dioxuslabs.com) (`cargo install --locked dioxus-cli`) and patchelf. `cargo wartend
--release` builds wartend without its page.

There is no release of the Android app yet. dx builds it too. It needs the Android SDK and NDK
(`ANDROID_HOME`, `ANDROID_NDK_HOME`), a JDK 17 or later as `JAVA_HOME`, and the Rust target:

```sh
dx build --android -p warte-server --features mobile --target aarch64-linux-android
```

Use `x86_64-linux-android` for the emulator. `dx serve` with the same arguments installs and
starts it on a running emulator or a connected phone. In the emulator, the machine it runs on is
`10.0.2.2`, so `wartend --demo` there is `http://10.0.2.2:7878/`.

`just android-testbox` needs only Podman and `/dev/kvm`. It builds the app and an emulator in an
image (`testbox/android`), starts a wartend of its own, and checks that the app joins it with a
join code, reaches it again as the same device once started again, and is refused the code once
spent.
