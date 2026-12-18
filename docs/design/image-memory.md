# Keeping a conversation's images decoded only while they are shown

Status: draft, not built.

## The problem

The window decodes every image of the conversation shown as it opens, and keeps each one
decoded, as an RGBA buffer in `Drawing.images` (`crates/slint/src/ui.rs`) and in each row's
`ShownImage.image`, for as long as the session is shown. The graphics driver keeps a texture of
each one drawn. Images are scaled to `SHOWN_SIDE_PX` (960 px) first, so one costs up to 3.7 MB,
but a session with many screenshots holds all of them.

Measured on 2026-12-18 (Windows 11, `--standalone`, a dhat build): a fresh window's Rust heap is
6.3 MB on the start page; showing a 3.7 MB transcript with about ten screenshots took it to a
35.7 MB peak, 21 MB of it in `warten::ui::slint_image`. The rest of the window's 150 MB private
memory is outside the Rust heap: the Intel OpenGL driver, fonts and thread stacks.

A window that had run for 2.5 days held 950 MB private and 402 MB of the driver's shared
sections, against about 145 MB and 59 MB for a fresh one. That growth wasn't reproduced in five
rounds of opening and leaving a session; images are the likeliest cause, not a proven one.

## The change

1. A row holds the image's key, not its pixels: `ShownImage.image: image` becomes a key in
   `ui/types.slint`, and the image element asks for its picture with a pure callback,
   `Transcript.image-of(key, Transcript.images-shown)`, evaluated only while the row is on
   screen. `images-shown` is bumped as pictures come or go, so bindings ask again.
2. `Drawing.images` becomes a cache with a budget of about 32 MB, the least recently asked for
   going first. A key not in it is asked of the app (`Action::ImageWanted`) and drawn empty
   until its picture comes.
3. The app still decodes each image once as it arrives, so the row knows its size, and keeps
   the image's bytes (`app/images.rs`) to decode it again when it is wanted after being
   dropped. `keep` drops the bytes of images the conversation no longer has.
4. The lightbox holds the picture it shows while it is open, as now.

A texture is freed once neither a row on screen nor the cache holds its picture.

## To check

- Memory with a screenshot-heavy session before and after, private and the driver's shared
  sections, as in the measurement above.
- Scrolling back to an image dropped from the cache shows it again, with no jump in layout.
- A long-running window: whether its memory still grows without images.
