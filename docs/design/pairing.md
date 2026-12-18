# Pairing without carrying an address

Status: proposal, for review. Nothing here is built.

## The problem

To pair a window with wartend today, you carry an address like this from one machine to the
other:

```
bt://F8:CF:52:45:D5:D4/#join=dff1d5cf1a975557897bcaf257a3a84a&fingerprint=121de57069748d4b280c7f465fb330e5a52eedcdf667e97ec18d608505593b1d
```

That is about 140 characters. Nobody types it, and copying it between two machines needs a third
channel (a messenger, a file, email). The desktop window has no pairing screen at all: pairing
happens with `wartend --pair` on one machine and `warten --pair "…"` on the other.

## What each part of the address does

- `F8:CF:52:45:D5:D4` (or `host:port` for `https://`) says where wartend is.
- `join=` is a join code: 16 random bytes, good for one device, for 5 minutes, at most 8 waiting
  at once (`crates/host/src/net/devices.rs`).
- `fingerprint=` is the SHA-256 of wartend's certificate. The window pins it, so that nobody
  between the two machines can pose as wartend. This is why the address can't simply be
  shortened: a short fingerprint could be matched by a forged certificate.

After the join, wartend answers with the device's id and a token of its own (`Joined`), and from
then on the device proves itself with that token, bound to the protocol, its id and the
fingerprint (`Opening::Device(Auth)`).

## The proposal

Two changes take the address away, and a third puts pairing into the windows.

1. The window finds wartend rather than being told where it is.
2. A short code that wartend shows, such as `7-acorn-ember`, checked with a PAKE, replaces the
   join code and the fingerprint.
3. Both windows get pairing screens.

The long address stays as it is, for scripts, a QR code and the Android app.

### 1. Finding wartend

Over Bluetooth, the window lists the devices the operating system has paired with, and asks
each whether it offers wartend's RFCOMM service (the UUID wartend registers today). The Windows
window already asks one device for that service by id when it connects
(`crates/core/src/ipc/bluetooth.rs`); finding means asking every paired device. Pairing the two
machines in the operating system's own Bluetooth settings stays a step you do first, as now.
When the window finds no wartend, it says so and how to pair the machines. On Windows it offers
a button that opens Windows' Bluetooth settings (`ms-settings:bluetooth`). Linux has no one way
to get there across its desktops, so there the window only says what to do.

Over the network, the window doesn't find wartend: there is no mDNS announcement, as it would
tell everyone on the local network that a wartend runs there. You give the window
`host:port`, as now, and the short code.

Finding only proposes a place to connect. It is not trusted: everything that matters is decided
by the code in step 2.

### 2. A short code, checked with a PAKE

A PAKE (password-authenticated key exchange) lets two sides that share a short code agree on a
strong key, and tells each whether the other knew the code. Someone in between learns nothing
they could test codes against offline: each attempt needs a live exchange with wartend, and the
code is spent by the first attempt, right or wrong. That is what lets the code be short. Magic
Wormhole pairs the same way.

The exchange, over a line opened without a pinned certificate:

1. The window opens TLS to wartend and accepts whatever certificate it is shown, for now; TLS
   still checks the handshake is signed with that certificate's key. It sends `Opening::Pair`
   with the protocol, the code's slot, the device's name and its SPAKE2 message.
2. wartend answers with its own SPAKE2 message. Each side ends with a key `K`; the keys are equal
   only if both used the same code.
3. The window proves `K` over the fingerprint of the certificate it saw: a MAC under `K` of
   that fingerprint. wartend takes the proof only if the fingerprint is its own. A machine in
   between would have to show the window a certificate of its own, as it lacks wartend's key,
   so the proof doesn't hold even if it passes the SPAKE2 messages along.
4. If the proof holds, wartend answers with its own proof over its fingerprint and the `Joined`
   answer (device id and token). The window checks wartend's proof, so that whoever answered
   knows the code, and keeps the fingerprint it saw and the device as it keeps a pairing today.
   From then on nothing changes: the device connects with its pinned fingerprint and its token.
5. If the window's proof doesn't hold, wartend spends the code, says the code was wrong, and
   hangs up. wartend sends its proof only after the window's holds, so a wrong guess teaches
   nothing to test other codes against.

We bind to the certificate rather than to the TLS session (RFC 5705's exporter): a native window
reaches wartend over the network as a WebSocket behind axum, where the exporter isn't at hand,
and the certificate is what the window pins from then on anyway.

The code is a number for the slot and two words from the EFF's large diceware list, as
`7-acorn-ember`. The list has 7776 words; we leave out the four with a hyphen (drop-down,
felt-tip, t-shirt, yo-yo), as the code's parts are joined by hyphens. Two of the 7772 words are
about 26 bits. A guess succeeds with a chance of about one in 60 million, and only one guess is
possible per code. The list is licensed CC BY 3.0 US, and THIRD_PARTY_LICENSES.md credits it
through `about.hbs`. Codes keep today's limits: 5 minutes, single use, at most 8 waiting. An
invitation holds both codes, the long one an address carries and the short one, and either
spends both.

Failed attempts block. After 3 failed attempts in a row, wartend voids the codes waiting and
hands out no new ones for 15 minutes. A window on wartend's machine, `wartend --pair` and
`wartend tui` say so, and until when. A successful pairing resets the count.

The PAKE is SPAKE2 from RustCrypto's `spake2`, behind one small module of ours, so that another
PAKE can replace it with a `PROTOCOL` bump. See "Which PAKE" below.

This is a wire change: `Opening::Pair` and the messages of the exchange, and a new `PROTOCOL`.

### Which PAKE

CPace is what the CFRG chose in 2020 as its recommended balanced PAKE. It is simpler than
SPAKE2: one round, no fixed points `M` and `N` whose discrete logarithms must stay unknown. Its
specification is still a draft, `draft-irtf-cfrg-cpace`, at revision 21 (April 2026), not yet an
RFC.

Its Rust crates:

- `pake-cpace` by Frank Denis (ISC license): CPace on Ristretto255 with SHA-512, on
  `curve25519-dalek`. Small, and the code the audited crate below started from.
- 1Password's `cpace`, a fork of it, audited by Cure53 in 2022 "with no significant findings".
  It tracks revision 6 of the draft (2022), has one commit, and isn't published on crates.io
  under a name of its own.
- `pakery-cpace` tracks the current draft, but is young and little used.

SPAKE2 is RFC 9382 (2023). RustCrypto's `spake2` 0.4 (MIT or Apache-2.0) is maintained in
RustCrypto's PAKEs repository and used by Magic Wormhole's Rust implementation. It follows draft
10 of the specification, compatible with Magic Wormhole's Python `spake2`, not byte for byte
with the final RFC. Its README says it "has never received an independent third party audit".

We take RustCrypto's `spake2`: it comes from the people behind the rest of the Rust crypto
crates Warte builds on, rather than from a one-person crate or a company's fork. Since both
ends of the line are ours, nothing needs to match another implementation, so following draft 10
costs nothing. Its README warns that SPAKE2 must be bound to the channel it protects, or an
attacker can take over the channel after the exchange; step 3 of the exchange above does that
with the certificate's fingerprint. We pin it (`=0.4.0`). It adds `curve25519-dalek` 4, and
pulls in neither `ring` nor `aws-lc-sys`.

What reading its source found, and what `ipc::pake` does about it:

- It uses the RFC's constants M and N for Ed25519, and hashes the transcript as draft 10 does.
- It doesn't check that the other side's message is in the prime-order group, nor multiply the
  key by the cofactor as RFC 9382 has it. A point with a small-order part could tell its sender
  bits of our one-time scalar, though still allow one guess at the code. `ipc::pake` refuses
  any message that isn't torsion-free, or is the identity, before `spake2` sees it. It checks
  with `curve25519-dalek` 5, which the advisory below doesn't touch.
- It copies the password into a `Vec` it doesn't clear. Our code and key are `Zeroizing`.
- `cargo deny` flags `curve25519-dalek` 4.1.3 for RUSTSEC-2026-0620, a wrong result in its
  AVX-512 backend. 4.x picks that backend only when built on nightly; Warte builds on stable,
  which the advisory names as the workaround. No fixed 4.x exists, and `spake2` 0.5, on
  `curve25519-dalek` 5, is a pre-release.

### 3. Pairing screens

On wartend's machine, Settings → Devices gets "Pair a device". It asks wartend for a code
(`Act::Invite`, which today returns the long code) and shows the short code and how long it is
good for. Beside it are the long address, with Copy, and a QR code of it, which the Android app
scans. Only a window on wartend's own machine gets a code, as now. `wartend --pair` and
`wartend tui` show the same.

On the other machine, the window gets "Connect to another wartend". It lists the wartends it
found and the ones it is paired with already. You pick one found, type its code, and the window
pairs and connects. A long address can be pasted there too. Choosing another wartend restarts the
window connected to it; switching the line under a running window is left for later.

## What stays as it is

- The certificate, the pinned fingerprint and the device tokens. Only the way a device first gets
  them changes.
- The long address, for scripts, the QR code and the Android app, which keeps pasting or
  scanning it: on a phone, scanning a code is easier than typing words.
- Pairing the machines in the operating system's Bluetooth settings.
- Forgetting a device in Settings → Devices.

## Order of work

1. The PAKE exchange in wartend and the window, used from the command line:
   `wartend --pair` prints the short code, and `warten --pair bt://F8:CF:52:45:D5:D4 7-acorn-ember`
   pairs with it. Tests from the contract: a wrong code fails and spends the code, a relayed
   exchange fails, a right code yields a working pairing.
2. Finding wartend over Bluetooth, so `warten --pair 7-acorn-ember` needs no address.
3. Pair a device in Settings → Devices, with the QR code.
4. Connect to another wartend in the window, with the Bluetooth settings button on Windows.

## Decided

- SPAKE2, through RustCrypto's `spake2`, behind a module that lets another PAKE replace it.
- Words for the code: a number and two words from the EFF's large diceware list (7776 words).
- No mDNS announcement for now.
- The Android app keeps the long address, which it scans as a QR code; the desktop window shows
  that QR code too.
- Failed attempts block: 3 in a row stop codes for 15 minutes.
- On Windows the window opens the Bluetooth settings; on Linux it only says what to do.
