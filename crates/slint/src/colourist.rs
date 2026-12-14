//! Code coloured, and Mermaid diagrams drawn, on a thread of its own, so the window never
//! waits for them; the browser demo, which has no threads, colours on the page's.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

use crate::app::Event;
use crate::generated::SyntaxColours;
use crate::highlight::{DiffLineInput, Highlighter, Progress};
use crate::mermaid::DiagramPalette;

/// The least time between two wakes of the window, its code redrawn on each; and so the most
/// colouring is done before the window has some.
const MIN_WAKE: Duration = Duration::from_millis(16);

/// What the window takes to lay out a line of code, about: a block's text is laid out whole
/// each time it changes. Measured on Slint 1.19's femtovg renderer, on a desktop, at 3000 lines of
/// Rust: about 0.07 ms a line (0.055 ms plain), against 9 ms in all to parse its Markdown.
const LAYOUT_PER_LINE: Duration = Duration::from_micros(70);

/// How many blocks keep their [`Progress`]: those growing now, a few.
const KEPT_PROGRESS: usize = 8;

/// Where a block of code is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Place {
    /// Block `block` of the transcript's row `row`.
    Entry { row: usize, block: usize },
    /// Block `block` of the side panel's exchange `exchange`.
    Side { exchange: usize, block: usize },
    /// The plan's section `section`.
    Plan { section: usize },
    /// The Markdown review workbench's section `section`.
    Preview { section: usize },
}

/// A block of code to colour, as it is now at `place`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Job {
    /// The frontend's places and colours as they were when ordered: an order or a result of an
    /// earlier generation is of rows or colours gone.
    pub generation: u64,
    pub place: Place,
    pub lang: String,
    pub raw: String,
}

/// A diff to colour for the Changes view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffJob {
    pub generation: u64,
    pub path: String,
    pub lines: Vec<DiffLineInput>,
}

/// What the frontend asks of the thread.
pub(crate) enum Order {
    Colour(Job),
    /// A file's diff in the Changes view; replaces any earlier queued diff.
    ColourDiff(DiffJob),
    /// The look's colours changed: what is coloured or drawn from now is in these.
    Colours {
        generation: u64,
        colours: SyntaxColours,
        palette: DiagramPalette,
    },
}

/// A block of code coloured, as it was ordered.
#[derive(Debug, Clone)]
pub(crate) struct ColouredBlock {
    pub job: Job,
    pub text: slint::StyledText,
    /// The diagram drawn, if the code is Mermaid that draws.
    pub diagram_svg: Option<String>,
}

/// What the thread colours code and draws diagrams with.
pub(crate) struct Painter {
    highlighter: Highlighter,
    palette: DiagramPalette,
}

impl Painter {
    pub(crate) fn new(colours: &SyntaxColours, palette: DiagramPalette) -> Self {
        Self {
            highlighter: Highlighter::new(colours),
            palette,
        }
    }

    fn set(&mut self, colours: &SyntaxColours, palette: DiagramPalette) {
        self.highlighter.set_colours(colours);
        self.palette = palette;
    }

    /// Colours `job`'s code, carrying on from `progress`, and draws it if it is a diagram.
    fn block(&self, job: Job, progress: &mut Option<Progress>) -> ColouredBlock {
        let text = self.highlighter.code(&job.lang, &job.raw, progress);
        let diagram_svg = is_diagram(&job.lang)
            .then(|| crate::mermaid::render_svg_safe(&job.raw, self.palette))
            .flatten();
        ColouredBlock {
            job,
            text,
            diagram_svg,
        }
    }
}

/// Returns whether code in `lang` is drawn as a diagram.
pub(crate) fn is_diagram(lang: &str) -> bool {
    // mermaid-rs-renderer 0.3.1 times every layout with `std::time::Instant`, which panics on
    // wasm32-unknown-unknown: the browser demo shows Mermaid as code.
    cfg!(not(target_arch = "wasm32")) && lang.eq_ignore_ascii_case("mermaid")
}

/// A file's diff coloured, one styled line per diff row.
#[derive(Debug, Clone)]
pub(crate) struct ColouredDiff {
    pub generation: u64,
    pub path: String,
    pub rows: Vec<slint::StyledText>,
}

/// What the thread sends back to the frontend.
#[derive(Debug, Clone)]
pub(crate) enum Coloured {
    Code(ColouredBlock),
    Diff(ColouredDiff),
}

/// Where the frontend orders code coloured.
pub(crate) struct Orders {
    orders: Sender<Order>,
    /// In the browser demo, what wakes the window to colour what it ordered.
    #[cfg(target_arch = "wasm32")]
    events: async_channel::Sender<Event>,
}

impl Orders {
    pub(crate) fn send(&self, order: Order) {
        if self.orders.send(order).is_err() {
            tracing::debug!("code's thread is gone: code is shown plain");
        }
        #[cfg(target_arch = "wasm32")]
        if self.events.try_send(Event::CodeColoured).is_err() {
            tracing::debug!("the window is gone: code is shown plain");
        }
    }
}

/// Where the frontend takes what is coloured, when it is woken.
pub(crate) struct Colourist {
    coloured: Receiver<Coloured>,
    /// In the browser demo, the colouring itself, done as the frontend takes what is coloured.
    #[cfg(target_arch = "wasm32")]
    inline: Inline,
}

impl Colourist {
    /// Takes what was coloured since the frontend last took it, in the order it was coloured.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn take(&self) -> Vec<Coloured> {
        self.coloured.try_iter().collect()
    }

    /// Colours what was sent now, on the page's one thread, and takes it.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn take(&mut self) -> Vec<Coloured> {
        self.inline.colour();
        self.coloured.try_iter().collect()
    }
}

/// Starts the thread, the window woken through `events` when it has coloured code: the orders
/// go by [`Orders`], and the results come by [`Colourist`]. The thread ends with the frontend,
/// as the orders' sender is dropped. If it can't start, code stays plain.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn spawn(
    colours: &SyntaxColours,
    palette: DiagramPalette,
    events: async_channel::Sender<Event>,
) -> (Orders, Colourist) {
    let (orders, ordered) = std::sync::mpsc::channel();
    let (done, coloured) = std::sync::mpsc::channel();
    let colours = colours.clone();
    let started = std::thread::Builder::new()
        .name("colourist".into())
        .spawn(move || {
            run(
                &mut Painter::new(&colours, palette),
                &ordered,
                &done,
                || events.send_blocking(Event::CodeColoured).is_ok(),
            );
        });
    if let Err(error) = started {
        tracing::warn!(%error, "code will be shown plain: its thread didn't start");
    }
    (Orders { orders }, Colourist { coloured })
}

/// Starts the browser demo's colourist, which colours what was sent when the frontend takes
/// it.
#[cfg(target_arch = "wasm32")]
pub(crate) fn spawn(
    colours: &SyntaxColours,
    palette: DiagramPalette,
    events: async_channel::Sender<Event>,
) -> (Orders, Colourist) {
    let (orders, ordered) = std::sync::mpsc::channel();
    let (done, coloured) = std::sync::mpsc::channel();
    let inline = Inline {
        painter: Painter::new(colours, palette),
        ordered,
        done,
        queue: Queue::default(),
        kept: Kept::default(),
    };
    (Orders { orders, events }, Colourist { coloured, inline })
}

/// The colouring, on the page's one thread.
#[cfg(target_arch = "wasm32")]
struct Inline {
    painter: Painter,
    ordered: Receiver<Order>,
    done: Sender<Coloured>,
    queue: Queue,
    kept: Kept,
}

#[cfg(target_arch = "wasm32")]
impl Inline {
    /// Colours all that is ordered, the last order of each block.
    fn colour(&mut self) {
        while let Ok(order) = self.ordered.try_recv() {
            self.queue.take(order, &mut self.painter, &mut self.kept);
        }
        while let Some(next) = self.queue.next() {
            match next {
                NextJob::Code(job) => {
                    let mut progress = self.kept.take(job.place);
                    let place = job.place;
                    let block = self.painter.block(job, &mut progress);
                    self.kept.keep(place, progress);
                    if self.done.send(Coloured::Code(block)).is_err() {
                        return;
                    }
                }
                NextJob::Diff(diff) => {
                    if let Some(rows) = self.painter.highlighter.diff(&diff.path, &diff.lines)
                        && self
                            .done
                            .send(Coloured::Diff(ColouredDiff {
                                generation: diff.generation,
                                path: diff.path,
                                rows,
                            }))
                            .is_err()
                    {
                        return;
                    }
                }
            }
        }
    }
}

/// Colours what is ordered until the orders end, or `wake` says no one is woken any more.
#[cfg(not(target_arch = "wasm32"))]
fn run(
    painter: &mut Painter,
    orders: &Receiver<Order>,
    done: &Sender<Coloured>,
    mut wake: impl FnMut() -> bool,
) {
    let mut queue = Queue::default();
    let mut kept = Kept::default();
    let mut last_wake: Option<Instant> = None;
    let mut pause = MIN_WAKE;
    loop {
        if queue.is_empty() {
            match orders.recv() {
                Ok(order) => queue.take(order, painter, &mut kept),
                Err(_) => return,
            }
        }
        // Ended, the orders already taken are coloured still: their results are sent while
        // someone takes them.
        while let Ok(order) = orders.try_recv() {
            queue.take(order, painter, &mut kept);
        }
        let began = Instant::now();
        let mut longest = 0;
        while let Some(next) = queue.next() {
            match next {
                NextJob::Code(job) => {
                    let mut progress = kept.take(job.place);
                    let place = job.place;
                    let lines = job.raw.lines().count();
                    let _span = tracing::debug_span!("colour", lang = %job.lang, lines).entered();
                    let block = painter.block(job, &mut progress);
                    kept.keep(place, progress);
                    longest = longest.max(lines);
                    if done.send(Coloured::Code(block)).is_err() {
                        return;
                    }
                }
                NextJob::Diff(diff) => {
                    let lines = diff.lines.len();
                    let _span =
                        tracing::debug_span!("colour_diff", path = %diff.path, lines).entered();
                    if let Some(rows) = painter.highlighter.diff(&diff.path, &diff.lines) {
                        longest = longest.max(lines);
                        if done
                            .send(Coloured::Diff(ColouredDiff {
                                generation: diff.generation,
                                path: diff.path,
                                rows,
                            }))
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            }
            if began.elapsed() >= MIN_WAKE {
                break;
            }
        }
        if let Some(since) = last_wake.map(|last| last.elapsed())
            && since < pause
        {
            // What is ordered meanwhile waits in the channel, the last of each block taken.
            std::thread::sleep(pause.saturating_sub(since));
        }
        if !wake() {
            return;
        }
        last_wake = Some(Instant::now());
        pause = pause_after(longest);
    }
}

/// Returns how long to leave the window be after waking it with code of `lines` lines at most.
/// It lays them out for about a third of that time, so that it is busy with code at most a
/// third of the time while a long block streams in. Short code waits a frame.
#[cfg(not(target_arch = "wasm32"))]
fn pause_after(lines: usize) -> Duration {
    let lines = u32::try_from(lines).unwrap_or(u32::MAX);
    MIN_WAKE.max(LAYOUT_PER_LINE.saturating_mul(lines).saturating_mul(3))
}

enum NextJob {
    Code(Job),
    Diff(DiffJob),
}

/// The jobs waiting, in the order they were first ordered; one for each place, the last.
#[derive(Default)]
struct Queue {
    generation: u64,
    jobs: Vec<Option<Job>>,
    /// Where each place's job is in `jobs`.
    at: HashMap<Place, usize>,
    /// How many of `jobs` are taken.
    next: usize,
    /// The Changes diff waiting to be coloured; only the latest selected file is kept.
    diff: Option<DiffJob>,
}

impl Queue {
    fn is_empty(&self) -> bool {
        self.diff.is_none() && self.next >= self.jobs.len()
    }

    fn take(&mut self, order: Order, painter: &mut Painter, kept: &mut Kept) {
        match order {
            Order::Colours {
                generation,
                colours,
                palette,
            } => {
                if generation < self.generation {
                    return;
                }
                painter.set(&colours, palette);
                // Each block's progress is in the colours gone.
                *kept = Kept::default();
                self.renew(generation);
            }
            Order::ColourDiff(job) => {
                if job.generation < self.generation {
                    return;
                }
                if job.generation > self.generation {
                    *kept = Kept::default();
                    self.renew(job.generation);
                }
                self.diff = Some(job);
            }
            Order::Colour(job) => {
                if job.generation < self.generation {
                    return;
                }
                if job.generation > self.generation {
                    // The rows are others: what was known of their places is of no use.
                    *kept = Kept::default();
                    self.renew(job.generation);
                }
                match self.at.get(&job.place) {
                    Some(&index) if index >= self.next => {
                        if let Some(waiting) = self.jobs.get_mut(index) {
                            *waiting = Some(job);
                        }
                    }
                    Some(_) | None => {
                        self.at.insert(job.place, self.jobs.len());
                        self.jobs.push(Some(job));
                    }
                }
            }
        }
    }

    /// Takes only jobs of `generation` from now, dropping those waiting.
    fn renew(&mut self, generation: u64) {
        self.generation = generation;
        self.jobs.clear();
        self.at.clear();
        self.next = 0;
        self.diff = None;
    }

    fn next(&mut self) -> Option<NextJob> {
        if let Some(diff) = self.diff.take() {
            return Some(NextJob::Diff(diff));
        }
        while let Some(slot) = self.jobs.get_mut(self.next) {
            self.next += 1;
            if let Some(job) = slot.take() {
                self.at.remove(&job.place);
                if self.next >= self.jobs.len() {
                    self.jobs.clear();
                    self.next = 0;
                }
                return Some(NextJob::Code(job));
            }
        }
        None
    }
}

/// How far the blocks coloured last are coloured, to carry on from as they grow.
#[derive(Default)]
struct Kept {
    /// The least recently coloured first.
    blocks: Vec<(Place, Progress)>,
}

impl Kept {
    fn take(&mut self, place: Place) -> Option<Progress> {
        let index = self.blocks.iter().position(|(kept, _)| *kept == place)?;
        Some(self.blocks.remove(index).1)
    }

    fn keep(&mut self, place: Place, progress: Option<Progress>) {
        if let Some(progress) = progress {
            self.blocks.push((place, progress));
        }
        if self.blocks.len() > KEPT_PROGRESS {
            self.blocks.remove(0);
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    fn colours() -> SyntaxColours {
        SyntaxColours {
            comment: slint::Color::from_rgb_u8(0x95, 0x86, 0x76),
            keyword: slint::Color::from_rgb_u8(0xfb, 0x49, 0x34),
            string: slint::Color::from_rgb_u8(0xb8, 0xbb, 0x26),
            constant: slint::Color::from_rgb_u8(0xd3, 0x86, 0x9b),
            type_name: slint::Color::from_rgb_u8(0xfa, 0xbd, 0x2f),
            function: slint::Color::from_rgb_u8(0x8e, 0xc0, 0x7c),
            inserted: slint::Color::from_rgb_u8(0xb8, 0xbb, 0x26),
            deleted: slint::Color::from_rgb_u8(0xfb, 0x58, 0x41),
        }
    }

    fn job(generation: u64, place: Place, lang: &str, raw: &str) -> Order {
        Order::Colour(Job {
            generation,
            place,
            lang: lang.into(),
            raw: raw.into(),
        })
    }

    const FIRST: Place = Place::Entry { row: 0, block: 0 };
    const SECOND: Place = Place::Entry { row: 1, block: 0 };

    /// Runs the thread's loop on `orders`, ended as they end: what it coloured.
    fn colour_all(orders: Vec<Order>) -> Vec<Coloured> {
        let (send, ordered) = std::sync::mpsc::channel();
        let (done, coloured) = std::sync::mpsc::channel();
        for order in orders {
            send.send(order).expect("the receiver is here");
        }
        drop(send);
        run(
            &mut Painter::new(&colours(), DiagramPalette::default()),
            &ordered,
            &done,
            || true,
        );
        coloured.try_iter().collect()
    }

    fn debug(text: &slint::StyledText) -> String {
        format!("{text:?}")
    }

    #[test]
    fn what_is_coloured_can_be_sent() {
        fn sendable<T: Send>() {}
        sendable::<Coloured>();
        sendable::<Order>();
    }

    #[test]
    fn the_last_order_for_a_block_is_coloured() {
        let coloured = colour_all(vec![
            job(0, FIRST, "rust", "fn"),
            job(0, SECOND, "py", "x = 1"),
            job(0, FIRST, "rust", "fn f"),
            job(0, FIRST, "rust", "fn f() {}"),
        ]);
        let made: Vec<_> = coloured
            .iter()
            .filter_map(|done| match done {
                Coloured::Code(block) => Some((block.job.place, block.job.raw.as_str())),
                Coloured::Diff(_) => None,
            })
            .collect();
        assert_eq!(made, vec![(FIRST, "fn f() {}"), (SECOND, "x = 1")]);
    }

    #[test]
    fn orders_of_an_earlier_generation_are_dropped() {
        let coloured = colour_all(vec![
            job(1, FIRST, "rust", "fn a"),
            job(2, SECOND, "rust", "fn b"),
            job(1, FIRST, "rust", "fn c"),
        ]);
        let made: Vec<_> = coloured
            .iter()
            .filter_map(|done| match done {
                Coloured::Code(block) => Some(block.job.raw.as_str()),
                Coloured::Diff(_) => None,
            })
            .collect();
        assert_eq!(made, vec!["fn b"]);
    }

    #[test]
    fn new_colours_colour_what_follows() {
        let mut other = colours();
        other.keyword = slint::Color::from_rgb_u8(0x01, 0x02, 0x03);
        let coloured = colour_all(vec![
            job(0, FIRST, "rust", "fn a"),
            Order::Colours {
                generation: 1,
                colours: other.clone(),
                palette: DiagramPalette::default(),
            },
            job(1, FIRST, "rust", "fn a"),
        ]);
        let [Coloured::Code(done)] = coloured.as_slice() else {
            panic!("one block coloured: {coloured:?}");
        };
        let expected = Highlighter::new(&other).code("rust", "fn a", &mut None);
        assert_eq!(debug(&done.text), debug(&expected));
    }

    #[test]
    fn mermaid_comes_drawn_in_the_palette_of_its_time() {
        const DIAGRAM: &str = "flowchart TD\n    Ask[Ask] --> Answer[Answer]";
        let drawn = |coloured: &[Coloured]| -> Vec<(Place, Option<String>)> {
            coloured
                .iter()
                .filter_map(|done| match done {
                    Coloured::Code(block) => Some((block.job.place, block.diagram_svg.clone())),
                    Coloured::Diff(_) => None,
                })
                .collect()
        };
        let third = Place::Entry { row: 2, block: 0 };
        let first_round = drawn(&colour_all(vec![
            job(0, FIRST, "mermaid", DIAGRAM),
            job(0, SECOND, "rust", "fn a"),
            job(0, third, "mermaid", "flowchart TD\n    Ask -->"),
        ]));
        let [(FIRST, Some(svg)), (SECOND, None), (place, None)] = first_round.as_slice() else {
            panic!("only the whole diagram is drawn: {first_round:?}");
        };
        assert_eq!(*place, third);
        assert!(svg.contains("Answer"), "{svg}");

        let card = [0x12, 0x34, 0x56];
        let palette = DiagramPalette {
            card,
            ..DiagramPalette::default()
        };
        let second_round = drawn(&colour_all(vec![
            Order::Colours {
                generation: 1,
                colours: colours(),
                palette,
            },
            job(1, FIRST, "Mermaid", DIAGRAM),
        ]));
        let [(FIRST, Some(svg))] = second_round.as_slice() else {
            panic!("the diagram is drawn again: {second_round:?}");
        };
        assert!(svg.contains("#123456"), "{svg}");
        assert_eq!(
            Some(svg.clone()),
            crate::mermaid::render_svg_safe(DIAGRAM, palette)
        );
    }

    #[test]
    fn rapid_diff_orders_keep_only_the_latest_file() {
        let line = |text: &str| DiffLineInput {
            kind: crate::highlight::DiffLineKind::Added,
            text: text.to_owned(),
        };
        let coloured = colour_all(vec![
            Order::ColourDiff(DiffJob {
                generation: 0,
                path: "first.rs".to_owned(),
                lines: vec![line("fn first() {}")],
            }),
            Order::ColourDiff(DiffJob {
                generation: 0,
                path: "second.rs".to_owned(),
                lines: vec![line("fn second() {}")],
            }),
        ]);
        let [Coloured::Diff(done)] = coloured.as_slice() else {
            panic!("one diff coloured: {coloured:?}");
        };
        assert_eq!(done.path, "second.rs");
        assert_eq!(done.rows.len(), 1);
    }

    #[test]
    fn a_streamed_block_ends_as_a_whole_one() {
        let code = "/* a\n   long comment */\nfn f() -> u8 {\n    1\n}\n";
        let (send, ordered) = std::sync::mpsc::channel();
        let (done, coloured) = std::sync::mpsc::channel();
        let mut last = None;
        std::thread::scope(|scope| {
            scope.spawn(move || {
                run(
                    &mut Painter::new(&colours(), DiagramPalette::default()),
                    &ordered,
                    &done,
                    || true,
                );
            });
            for end in (4..=code.len()).step_by(4).chain([code.len()]) {
                let piece = code.get(..end).expect("the code is ASCII");
                send.send(job(0, FIRST, "rust", piece))
                    .expect("the thread runs");
                last = Some(coloured.recv().expect("the thread colours it"));
            }
            drop(send);
        });
        let Some(Coloured::Code(last)) = last else {
            panic!("pieces were sent");
        };
        assert_eq!(last.job.raw, code);
        let whole = Highlighter::new(&colours()).code("rust", code, &mut None);
        assert_eq!(debug(&last.text), debug(&whole));
    }

    #[test]
    fn long_code_lets_the_window_be_longer() {
        assert_eq!(pause_after(0), MIN_WAKE);
        assert_eq!(pause_after(50), MIN_WAKE);
        assert_eq!(pause_after(1000), Duration::from_millis(210));
        assert!(pause_after(usize::MAX) >= Duration::from_secs(1));
    }

    #[test]
    fn the_window_is_woken_at_most_once_a_frame() {
        let (send, ordered) = std::sync::mpsc::channel();
        let (done, _coloured) = std::sync::mpsc::channel();
        let mut wakes = Vec::new();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for line in 0..20 {
                    let code = "x = 1\n".repeat(line + 1);
                    send.send(job(0, FIRST, "py", &code))
                        .expect("the thread runs");
                    std::thread::sleep(Duration::from_millis(2));
                }
                drop(send);
            });
            run(
                &mut Painter::new(&colours(), DiagramPalette::default()),
                &ordered,
                &done,
                || {
                    wakes.push(Instant::now());
                    true
                },
            );
        });
        for pair in wakes.windows(2) {
            let [earlier, later] = pair else { continue };
            assert!(later.duration_since(*earlier) >= MIN_WAKE, "{wakes:?}");
        }
        assert!(wakes.len() < 20, "{} wakes", wakes.len());
    }
}
