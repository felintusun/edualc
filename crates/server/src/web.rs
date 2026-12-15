//! The page: edualc's window drawn by Dioxus, running the same app as the native window.

use dioxus::prelude::*;

mod components;
pub mod dom;
pub mod platform;
pub mod text;
pub mod view;
pub mod widgets;

pub use view::View;

#[cfg(feature = "web")]
use crate::line::Error as LineError;

const STYLE: Asset = asset!("/assets/edualc.css");
/// Fira Sans and Fira Code, as the native window draws its text (SIL Open Font License).
const SANS: Asset = asset!("/assets/fonts/FiraSans-Regular.ttf");
const SANS_SEMIBOLD: Asset = asset!("/assets/fonts/FiraSans-SemiBold.ttf");
const SANS_ITALIC: Asset = asset!("/assets/fonts/FiraSans-Italic.ttf");
const MONO: Asset = asset!("/assets/fonts/FiraCode-Regular.ttf");

/// The page.
#[component]
pub fn App() -> Element {
    let view = use_hook(View::new);
    use_context_provider(|| view);
    // The line opens in the browser only: the server renders the page as it is before. The
    // hook is there in both, so the page's hooks are the same ones, in the same order.
    use_hook(move || {
        #[cfg(feature = "web")]
        {
            spawn(run(view));
            spawn(follow_address());
        }
    });
    rsx! {
        Shell {}
    }
}

/// What everything the page shows is drawn in: the look and the text size chosen, the
/// stylesheet and the fonts. The window draws in it, and the app's start screen.
#[component]
pub fn Frame(children: Element) -> Element {
    let view = use_context::<View>();
    let page = view.page.read();
    let theme = match page.look {
        edualc_core::present::Look::Gruvbox => "gruvbox",
        edualc_core::present::Look::Plain => "plain",
        edualc_core::present::Look::Catppuccin => "catppuccin",
        edualc_core::present::Look::TokyoNight => "tokyo-night",
        edualc_core::present::Look::RosePine => "rose-pine",
        edualc_core::present::Look::Everforest => "everforest",
        edualc_core::present::Look::Nord => "nord",
        edualc_core::present::Look::Modus => "modus",
        edualc_core::present::Look::ModusColorblind => "modus-colorblind",
        edualc_core::present::Look::BlueTui => "blue-tui",
        edualc_core::present::Look::AmberCrt => "amber-crt",
        edualc_core::present::Look::Classic95 => "classic-95",
    };
    let appearance = match page.appearance {
        edualc_core::present::Appearance::Auto => "mode-auto",
        edualc_core::present::Appearance::Dark => "mode-dark",
        edualc_core::present::Appearance::Light => "mode-light",
    };
    let style = format!("--base-size: {}px;", page.text_size);
    // Asked from the first thing you do in the window, which a browser takes the question from.
    let mut asked = use_signal(|| false);
    let mut ask = move || {
        if !asked() {
            asked.set(true);
            platform::ask_to_notify();
        }
    };
    rsx! {
        document::Stylesheet { href: STYLE }
        Fonts {}
        document::Title { "edualc" }
        div {
            class: "window {theme} {appearance}",
            style,
            onclick: move |_| ask(),
            onkeydown: move |_| ask(),
            {children}
        }
    }
}

/// The window, and what keeps it from working, if anything does.
#[component]
pub fn Shell() -> Element {
    let view = use_context::<View>();
    let page = view.page.read();
    rsx! {
        Frame {
            Stylesheets {}
            if let Some(lost) = &page.lost {
                div { class: "lost", role: "alert", "{lost}" }
            } else if page.closed && cfg!(not(feature = "mobile")) {
                div { class: "lost", "This window was closed. Reload the page to open it again." }
            }
            components::Window {}
        }
    }
}

/// Every part's stylesheet, linked here, from the start, rather than by each part: a link is
/// put in the page by an effect of the part that names it first, and only once, so a part shown
/// and hidden in the same moment would leave its stylesheet out for good. A part's new
/// stylesheet goes in this list.
#[component]
fn Stylesheets() -> Element {
    rsx! {
        document::Stylesheet { href: asset!("/assets/sessions.css") }
        document::Stylesheet { href: asset!("/assets/header.css") }
        document::Stylesheet { href: asset!("/assets/transcript.css") }
        document::Stylesheet { href: asset!("/assets/prompt.css") }
        document::Stylesheet { href: asset!("/assets/bars.css") }
        document::Stylesheet { href: asset!("/assets/composer.css") }
        document::Stylesheet { href: asset!("/assets/panels.css") }
        document::Stylesheet { href: asset!("/assets/pages.css") }
        document::Stylesheet { href: asset!("/assets/changes.css") }
    }
}

/// The fonts' faces, declared once: their own component, so the page's changes don't touch
/// them.
#[component]
pub fn Fonts() -> Element {
    rsx! {
        document::Style {
            "@font-face {{ font-family: 'Fira Sans'; src: url({SANS}); font-weight: 400; }}
            @font-face {{ font-family: 'Fira Sans'; src: url({SANS_SEMIBOLD}); font-weight: 600; }}
            @font-face {{ font-family: 'Fira Sans'; src: url({SANS_ITALIC}); font-style: italic; }}
            @font-face {{ font-family: 'Fira Code'; src: url({MONO}); }}"
        }
    }
}

/// What the page's address holds (`#join=…&fingerprint=…&dir=…`).
#[cfg(feature = "web")]
struct PageAddress {
    /// A join code, and the certificate of the edualcd it is for, to join with once.
    invitation: Option<PageInvitation>,
    /// The folder the page is to open.
    dir: Option<String>,
}

#[cfg(feature = "web")]
struct PageInvitation {
    code: edualc_core::ipc::JoinCode,
    fingerprint: edualc_core::ipc::pairing::Fingerprint,
}

/// The device the page joined edualcd as, kept in the browser's storage for this address.
#[cfg(feature = "web")]
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PageDevice {
    device: edualc_core::ipc::DeviceId,
    token: edualc_core::ipc::Token,
    fingerprint: edualc_core::ipc::pairing::Fingerprint,
}

/// The key the page keeps its device under in `localStorage`.
#[cfg(feature = "web")]
const PAGE_DEVICE: &str = "edualc.device";

/// Reads the page's address.
#[cfg(feature = "web")]
fn address() -> PageAddress {
    use edualc_core::ipc::pairing::decoded;
    let hash = web_sys::window()
        .and_then(|window| window.location().hash().ok())
        .unwrap_or_default();
    let mut code = None;
    let mut fingerprint = None;
    let mut dir = None;
    for pair in hash.trim_start_matches('#').split('&') {
        match pair.split_once('=') {
            // As the browser keeps it: what a URL may not hold (a space, say) `%`-escaped.
            Some(("join", value)) => code = Some(edualc_core::ipc::JoinCode::new(decoded(value))),
            Some(("fingerprint", value)) => fingerprint = decoded(value).parse().ok(),
            Some(("dir", value)) => dir = Some(decoded(value)),
            Some(_) | None => {}
        }
    }
    let invitation = code
        .zip(fingerprint)
        .map(|(code, fingerprint)| PageInvitation { code, fingerprint });
    PageAddress { invitation, dir }
}

/// Returns the device the page joined as, if it has.
#[cfg(feature = "web")]
fn page_device() -> Option<PageDevice> {
    let storage = web_sys::window()?.local_storage().ok()??;
    let kept = storage.get_item(PAGE_DEVICE).ok()??;
    serde_json::from_str(&kept).ok()
}

/// Why the page didn't join.
#[cfg(feature = "web")]
#[derive(Debug, thiserror::Error)]
enum JoinError {
    #[error(transparent)]
    Line(#[from] LineError),
    #[error("the page has no window")]
    NoWindow,
    #[error("this browser keeps nothing for the page")]
    NoStorage,
    #[error(transparent)]
    Name(#[from] edualc_core::ipc::NotADeviceName),
    #[error("the page's device doesn't write: {0}")]
    Unwritten(#[source] serde_json::Error),
    /// What the browser said, in its words.
    #[error("the browser didn't keep the page's device: {0}")]
    NotKept(String),
}

/// Joins edualcd with the address's join code, keeps the device in the browser's storage, and
/// takes the used code out of the address. The storage is found first: a code is spent only
/// where the device it makes can be kept.
#[cfg(feature = "web")]
async fn join_page(invitation: PageInvitation) -> Result<PageDevice, JoinError> {
    use edualc_core::ipc::{DeviceName, Join, PROTOCOL};
    let window = web_sys::window().ok_or(JoinError::NoWindow)?;
    let storage = window
        .local_storage()
        .ok()
        .flatten()
        .ok_or(JoinError::NoStorage)?;
    let platform = window.navigator().platform().unwrap_or_default();
    let name = DeviceName::parse(&format!("A browser on {platform}"))
        .or_else(|_too_long| DeviceName::parse("A browser"))?;
    let join = Join {
        protocol: PROTOCOL,
        code: invitation.code,
        name,
    };
    let joined = crate::line::join(join).await?;
    let device = PageDevice {
        device: joined.device,
        token: joined.token,
        fingerprint: invitation.fingerprint,
    };
    let kept = serde_json::to_string(&device).map_err(JoinError::Unwritten)?;
    storage
        .set_item(PAGE_DEVICE, &kept)
        .map_err(|error| JoinError::NotKept(format!("{error:?}")))?;
    forget_code(&window);
    Ok(device)
}

/// Loads the page again once its address comes to hold a join code: a join address pasted over
/// the open page changes only what follows `#`, which the browser doesn't load the page for.
#[cfg(feature = "web")]
async fn follow_address() {
    let mut changes = document::eval(ADDRESS_CHANGES);
    while changes.recv::<()>().await.is_ok() {
        if address().invitation.is_some()
            && let Some(window) = web_sys::window()
            && let Err(error) = window.location().reload()
        {
            tracing::warn!(?error, "the page didn't load again for the join code");
        }
    }
}

/// Tells the page each change to what follows `#` in its address, by the one listener there
/// is (a hot reload runs it again).
#[cfg(feature = "web")]
const ADDRESS_CHANGES: &str = r#"window.edualcAddress?.abort();
const listening = new AbortController();
window.edualcAddress = listening;
window.addEventListener("hashchange", () => dioxus.send(null), { signal: listening.signal });"#;

/// Takes the join code and the fingerprint out of the page's address, which a reload or a
/// bookmark would otherwise show again.
#[cfg(feature = "web")]
fn forget_code(window: &web_sys::Window) {
    let location = window.location();
    let hash = location.hash().unwrap_or_default();
    let kept: Vec<&str> = hash
        .trim_start_matches('#')
        .split('&')
        .filter(|pair| !pair.starts_with("join=") && !pair.starts_with("fingerprint="))
        .filter(|pair| !pair.is_empty())
        .collect();
    let path = location.pathname().unwrap_or_default();
    let address = if kept.is_empty() {
        path
    } else {
        format!("{path}#{}", kept.join("&"))
    };
    let replaced = window.history().and_then(|history| {
        history.replace_state_with_url(&js_sys::JsString::from("").into(), "", Some(&address))
    });
    if let Err(error) = replaced {
        tracing::warn!(?error, "the join code stays in the page's address");
    }
}

#[cfg(any(feature = "web", feature = "mobile"))]
/// Starts the window's app on a line edualcd greeted (`link`), on `machine`: in `cwd`, opening
/// `resume` if given, or with no folder on the start page of projects. What it shows goes to
/// `view`, and it hears `events`' receiver's (as `app.run` is given it). The page starts it so,
/// and the Android app on each edualcd it reaches.
pub fn begin(
    view: View,
    events: async_channel::Sender<edualc_core::app::Event>,
    link: edualc_core::link::Link,
    greeting: edualc_core::link::Greeting,
    machine: edualc_core::app::MachineName,
    cwd: Option<std::path::PathBuf>,
    resume: Option<edualc_core::ids::SessionId>,
) -> edualc_core::app::App<view::PageFrontend> {
    use edualc_core::app::{App, Desktop};
    let mut shown_events = view.events;
    shown_events.set(Some(events.clone()));
    let settings = with_kept_settings(greeting.settings.clone(), &events);
    // The page's own size, not the one shown: that is zoomed already, by the app this one
    // follows (another edualcd reached), and would be zoomed again.
    let mut app = App::new(
        view::PageFrontend::new(view),
        events,
        link,
        // A page or a phone is a device of edualcd's: it can't bring another program's window
        // forward, read Claude Code's folder on edualcd's machine, or start an editor there.
        Desktop::of(
            &greeting,
            view::DESKTOP_TEXT_SIZE,
            false,
            edualc_core::app::Reached::Paired(machine),
            Vec::new(),
            edualc_core::app::SpeechTools::default(),
        ),
        settings,
        edualc_core::app::Start {
            cwd,
            backend: edualc_core::provider::Backend::Claude,
            model: None,
        },
    );
    app.begin(greeting.hosted, greeting.live, resume, None, None);
    app
}

/// Returns edualcd's `settings` with the window's keys the page keeps where it runs, as a
/// window on another machine takes them from that machine's `config.toml`. What doesn't read is
/// told to the app through `events`, once it runs.
#[cfg(any(feature = "web", feature = "mobile"))]
fn with_kept_settings(
    settings: Result<edualc_core::settings::Settings, String>,
    events: &async_channel::Sender<edualc_core::app::Event>,
) -> Result<edualc_core::settings::Settings, String> {
    use edualc_core::app::Event;
    let tell = |event| {
        if events.try_send(event).is_err() {
            tracing::debug!("the window's events ended before it opened");
        }
    };
    let read = match platform::kept_settings() {
        Ok(Some(read)) => read,
        Ok(None) => return settings,
        Err(error) => {
            tell(Event::SeatFailed(format!(
                "The page's own settings start as the defaults: {error}."
            )));
            return settings;
        }
    };
    if !read.unread.is_empty() {
        let why: Vec<String> = read.unread.iter().map(ToString::to_string).collect();
        tell(Event::SeatFailed(format!(
            "Settings this browser kept that this edualcd doesn't have go with your next \
             change:\n{}",
            why.join("\n")
        )));
    }
    let here = read.kept.settings();
    match settings {
        Ok(mut settings) => {
            settings.take_window_keys(&here);
            Ok(settings)
        }
        // The app tells that edualcd's settings didn't read, and then takes the page's keys.
        Err(problem) => {
            tell(Event::WindowSettingsRead(Ok(here)));
            Err(problem)
        }
    }
}

/// Opens the line, greets the daemon, and runs the app until the line is lost.
#[cfg(feature = "web")]
async fn run(view: View) {
    use edualc_core::app::Event;
    use edualc_core::ipc::{Auth, Opening, PROTOCOL, ToDaemon};
    use edualc_core::link::{self, Inbox, QUEUE};
    use futures_util::future::{Either, select};

    let lost = move |why: String| {
        let mut page = view.page;
        page.write().lost = Some(why);
    };
    let PageAddress { invitation, dir } = address();
    // A new join code is a new pairing: it takes the place of a device the page kept. A code
    // edualcd refuses, one the page used already say, leaves the page the device it is, of that
    // edualcd.
    let device = match invitation {
        Some(invitation) => {
            let fingerprint = invitation.fingerprint;
            match join_page(invitation).await {
                Ok(device) => Some(device),
                Err(JoinError::Line(LineError::Refused)) => {
                    match page_device().filter(|kept| kept.fingerprint == fingerprint) {
                        Some(device) => {
                            if let Some(window) = web_sys::window() {
                                forget_code(&window);
                            }
                            Some(device)
                        }
                        None => {
                            return lost(format!(
                                "The page didn't join edualcd: {}",
                                LineError::Refused
                            ));
                        }
                    }
                }
                Err(error) => return lost(format!("The page didn't join edualcd: {error}")),
            }
        }
        None => page_device(),
    };
    // A page that is no device asks in as `edualcd --demo`'s page; any other edualcd refuses.
    let opening = device
        .as_ref()
        .map_or(Opening::Demo { protocol: PROTOCOL }, |device| {
            Opening::Device(Auth::bind(
                device.device,
                &device.token,
                PROTOCOL,
                device.fingerprint,
            ))
        });
    tracing::debug!("opening the line to the daemon");
    let (mut sender, mut receiver) = match crate::line::open(&opening).await {
        Ok(line) => line,
        Err(error) => return lost(format!("No line to edualc's daemon: {error}")),
    };
    if let Err(error) = sender.send(&ToDaemon::Hello { protocol: PROTOCOL }).await {
        return lost(format!("The daemon didn't take the hello: {error}"));
    }
    let hello = receiver.recv().await;
    let hosted = receiver.recv().await;
    let (hello, hosted) = match (hello, hosted) {
        (Ok(hello), Ok(hosted)) => (hello, hosted),
        (Err(error), _) | (_, Err(error)) if device.is_some() => {
            return lost(format!(
                "The daemon didn't answer: {error}. If edualcd forgot this page, pair it again \
                 with the address `edualcd --pair` prints."
            ));
        }
        (Err(error), _) | (_, Err(error)) => {
            tracing::debug!(%error, "edualcd didn't take the page as its demo's");
            return lost(
                "This page hasn't joined edualcd: open the address `edualcd --pair` prints on \
                 edualcd's machine."
                    .to_owned(),
            );
        }
    };
    tracing::debug!("the daemon answered");
    let greeting = match link::greeted(hello, hosted) {
        Ok(greeting) => greeting,
        Err(error) => return lost(error.to_string()),
    };
    // edualcd serves the page: its machine is the one the address names.
    let Some(machine) = web_sys::window()
        .and_then(|window| window.location().hostname().ok())
        .filter(|host| !host.is_empty())
    else {
        return lost("The page's address names no machine.".to_owned());
    };
    // The folder the address names, or the projects to choose from.
    let cwd = dir.map(std::path::PathBuf::from);
    let (events, received) = async_channel::unbounded();
    let (line, queue) = async_channel::bounded(QUEUE);
    let app = begin(
        view,
        events.clone(),
        line,
        greeting,
        machine.into(),
        cwd,
        None,
    );
    tracing::debug!("the app began");
    spawn(app.run(received));
    let mut inbox = Inbox::default();
    loop {
        let asked = std::pin::pin!(queue.recv());
        let said = std::pin::pin!(receiver.recv());
        match select(asked, said).await {
            Either::Left((Ok(message), _)) => {
                if let Err(error) = sender.send(&message).await {
                    tracing::warn!(%error, "lost the daemon");
                    break;
                }
            }
            // The app ended.
            Either::Left((Err(_closed), _)) => return,
            Either::Right((Ok(message), _)) => {
                if let Some(event) = inbox.take(message)
                    && events.send(event).await.is_err()
                {
                    return;
                }
            }
            Either::Right((Err(error), _)) => {
                tracing::warn!(%error, "lost the daemon");
                break;
            }
        }
    }
    if events.send(Event::DaemonLost).await.is_err() {
        tracing::debug!("the app ended with the line");
    }
    lost("The line to edualc's daemon was lost. Reload the page to connect again.".to_owned());
}
