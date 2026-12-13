# In a browser, or from another machine

edualcd, the daemon the window starts, can also serve windows that aren't on this machine: a web
page that is the same window, and an Android app. How it does that safely is
[below](#how-it-is-kept-safe).

## Serving the page

1. Run `systemctl --user enable --now edualcd`. It listens on the loopback address.
2. Run `edualcd --pair`. It prints an address that opens the page, or pairs a window or the app.
   The address holds a join code, good for one of them, within 5 minutes. Run it again for the
   next.

`edualcd tui`, or `edualcd rat`, shows in the terminal what the edualcd that runs serves and the
devices that joined it. Its Pair view shows the address as a QR code for a phone to scan, and a
new one once a device joined with it or it expired. It changes nothing but the join codes it
asks for.

To reach edualcd from other machines, see the comments in `edualcd.service`. `edualcd --demo`
serves the page to anyone, with a script in place of Claude Code, on a demo project.

## Over Bluetooth (Linux or Windows host, Windows window)

When two machines aren't on the same Wi-Fi, `edualcd` on Linux or Windows can also accept windows
over Bluetooth Classic RFCOMM, with the same pinned TLS certificate and the same devices inside
the Bluetooth stream:

1. Pair the two machines once in your OS Bluetooth settings. (Note: if a machine dual-boots Linux
   and Windows on the same Bluetooth adapter, re-pairing in one OS invalidates the link key in
   the other.)
2. On the machine that runs your sessions, run `edualcd --bluetooth` (alone, or alongside
   `--listen`).
3. Print the pairing address with `edualcd --pair`: it prints one for each way edualcd serves,
   and `bt://AA:BB:CC:DD:EE:FF/#join=…&fingerprint=…` for Bluetooth.
4. On Windows, pair with `edualc --pair "bt://…"`, then connect with `edualc --server <name>`.
   `https://…` addresses pair the same way.

## On Android

The app lists the edualcds it's paired with, and pairs with another by the address
`edualcd --pair` prints. When it starts, it reaches the one it reached last and opens the session
it showed last there. A demo's address (`http://host:port/`) works too, and the window says its
connection isn't encrypted. "Choose another edualcd" in the settings goes back to the list. The
app keeps its pairings out of Android's backups.

Links open in Android's browser, notifications are Android's (it asks the first time the window
opens), and the composer's image button pastes the clipboard's image. On the screen's keyboard,
Enter starts a new line and the send button sends; on a keyboard with keys, Enter sends.

The app keeps its connection only while it's on screen. Android stops an app in the background;
the app reaches edualcd again when it comes back, so you hear of a session waiting for you only
then. It draws images on the window's thread, which many large ones slow down.

## How it is kept safe

A window on this machine still uses the Unix socket, with its checks. `edualcd --listen ADDRESS`
also accepts connections at `/api/line` over TLS, each one more window of the same daemon.

On its first start, edualcd makes a certificate for itself and keeps it in
`$XDG_STATE_HOME/edualcd`, a folder that is yours alone. A window trusts exactly the certificate
it paired with, by its SHA-256, whatever it names or is signed by.

Each window that isn't on this machine (the page in a browser, the app, a window elsewhere) is a
device of its own, with a token of its own:

- `edualcd --pair` asks the edualcd that runs for a join code, and prints
  `https://host:port/#join=…&fingerprint=…`. The code is in the fragment, which is never sent to
  a server. edualcd keeps it in memory alone; it lets one device join, once, within 5 minutes,
  and only the 8 newest are taken.
- A device joins by showing the code, with a name: its host's for a window, "Android" for the
  app, the browser's platform for the page. edualcd answers with the device's id and a new token,
  and keeps them in `devices.json` in its folder. The window keeps them with the edualcds it
  paired with, the app in its own files, the page in the browser's storage for that address.
- From then on a device shows, in its first frame, an HMAC-SHA256 under its token of the
  protocol, its id and the certificate's SHA-256, of at most 1 KiB and within 5 seconds, or is
  closed with nothing else read. The token isn't sent; the proof is compared in constant time,
  and is never in an address, since proxies and servers log those.
- Tokens and codes are held in memory that is cleared when they go, and logs never show them.
- Settings in edualc's window on this machine lists the devices; forgetting one cuts its open
  connections and lets it in no more. Only a window on this machine lists, invites or forgets
  devices.

A connection that speaks another protocol is refused before the WebSocket opens. A connection is
pinged every 15 seconds and dropped after 45 seconds in which nothing came from it.

## Building the page and the app

`just release-build` builds the window and edualcd with its page; it needs
[dioxus-cli](https://dioxuslabs.com) (`cargo install --locked dioxus-cli`). `cargo edualcd
--release` builds edualcd without its page.

There is no release of the Android app yet. dx builds it too. It needs the Android SDK and NDK
(`ANDROID_HOME`, `ANDROID_NDK_HOME`), a JDK 17 or later as `JAVA_HOME`, and the Rust target:

```sh
dx build --android -p edualc-server --features mobile --target aarch64-linux-android
```

Use `x86_64-linux-android` for the emulator. `dx serve` with the same arguments installs and
starts it on a running emulator or a connected phone. In the emulator, the machine it runs on is
`10.0.2.2`, so `edualcd --demo` there is `http://10.0.2.2:7878/`.

`just android-testbox` needs only Podman and `/dev/kvm`. It builds the app and an emulator in an
image (`testbox/android`), starts an edualcd of its own, and checks that the app joins it with a
join code, reaches it again as the same device once started again, and is refused the code once
spent.
