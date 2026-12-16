//! The bar across the top (`ui/topbar.slint`).

use dioxus::prelude::*;
use warte_core::app::Action;
use warte_core::present::model::{PlaceView, SideView};
use warte_core::present::{Appearance, Look};

use crate::web::View;
use crate::web::widgets::{Icon, IconButton, Lucide, level, percent};

/// The worktree's button's id, which its menu gives the focus back to.
const WORKTREE: &str = "worktree-button";

/// The heron's drawings: standing, and the frames of what it does now and then.
const HERON: Asset = asset!("/assets/heron/heron.svg");
const HERON_BACK: Asset = asset!("/assets/heron/heron-looking-back.svg");
const HERON_PREEN_1: Asset = asset!("/assets/heron/heron-preening-1.svg");
const HERON_PREEN_2: Asset = asset!("/assets/heron/heron-preening-2.svg");
const HERON_HALF: Asset = asset!("/assets/heron/heron-flapping-half.svg");
const HERON_UP: Asset = asset!("/assets/heron/heron-flapping-up.svg");

/// The bar: a line under it sets it apart from what is under it.
#[component]
pub fn Header() -> Element {
    let view = use_context::<View>();
    let settings = use_context::<super::panels::SettingsOpen>();
    let switcher = use_context::<super::pages::SwitcherOpen>();
    let mut dialog = use_context::<super::pages::DialogOpen>().0;
    // What a narrow window keeps behind one button: shown as it is pressed.
    let mut more = use_signal(|| false);
    let mut theme_open = use_signal(|| false);
    // Of all the page holds, only these: its other changes don't draw the bar again.
    let unencrypted = use_memo(move || view.page.read().unencrypted);
    let look = use_memo(move || view.page.read().look);
    let appearance = use_memo(move || view.page.read().appearance);
    let nav = view.nav.read();
    let session = view.session.read();
    let side = view.side.read();
    let changes = view.changes.read();
    let side_shown = side.view == SideView::Shown;
    let side_lit = side.view != SideView::Hidden;
    let in_session = nav.view == PlaceView::Session;
    let title = if nav.session_title.is_empty() {
        session.title.clone()
    } else {
        nav.session_title.clone()
    };
    let project = nav.project_folder.clone();
    let needs = match nav.needs_you {
        1 => "1 needs you".to_owned(),
        count => format!("{count} need you"),
    };
    let needs_label = match nav.needs_you {
        1 => "1 session needs you".to_owned(),
        count => format!("{count} sessions need you"),
    };
    let changes_label = if changes.open {
        "Back to the conversation".to_owned()
    } else if changes.last_turn.is_empty() {
        "Changes".to_owned()
    } else {
        format!("Changes: the last turn changed {}", changes.last_turn)
    };
    // Outside a session show a neutral overview button; inside a session show whichever quota
    // window is binding for this session's provider and model (7d for weekly-only or tighter
    // weekly buckets, otherwise 5h).
    let (usage, binding_limit) = if !in_session {
        ("Usage".to_owned(), 0.0)
    } else if session.limit_seven_day >= 0.0
        && (session.limit_five_hour < 0.0 || session.limit_seven_day > session.limit_five_hour)
    {
        (
            format!("7d {}%", percent(session.limit_seven_day)),
            session.limit_seven_day,
        )
    } else if session.limit_five_hour >= 0.0 {
        (
            format!("5h {}%", percent(session.limit_five_hour)),
            session.limit_five_hour,
        )
    } else {
        ("Usage".to_owned(), 0.0)
    };
    let heron = format!(
        "--heron: url('{HERON}'); --heron-back: url('{HERON_BACK}'); --heron-preen-1: url('{HERON_PREEN_1}'); --heron-preen-2: url('{HERON_PREEN_2}'); --heron-half: url('{HERON_HALF}'); --heron-up: url('{HERON_UP}');"
    );
    rsx! {
        header {
            class: "header",
            // The narrow window's menu is put away from wherever in the bar the focus is.
            onkeydown: move |event: KeyboardEvent| {
                if event.key() == Key::Escape && *more.peek() {
                    event.prevent_default();
                    event.stop_propagation();
                    more.set(false);
                }
            },
            if nav.can_back {
                IconButton {
                    icon: Lucide::ArrowLeft,
                    label: "Back (Alt+Left)",
                    onclick: move |_| view.act(Action::Back),
                }
            }
            // Warte's heron, at the size of the grid it is drawn on.
            span { class: "heron-mark", "aria-hidden": "true", style: heron }
            // Where the window is, each place before it a way back; narrow, only the place.
            nav { class: "crumbs", "aria-label": "Where the window is",
                if nav.view != PlaceView::Start {
                    button {
                        class: "crumb",
                        r#type: "button",
                        onclick: move |_| view.act(Action::OpenStart),
                        "Projects"
                    }
                    span { class: "crumb-rule", "aria-hidden": "true", "/" }
                }
                if in_session {
                    button {
                        class: "crumb trimmed",
                        r#type: "button",
                        "aria-label": "Project {nav.project_name}",
                        onclick: move |_| view.act(Action::EnterProject(project.clone().into())),
                        "{nav.project_name}"
                    }
                    span { class: "crumb-rule", "aria-hidden": "true", "/" }
                }
                h1 { class: "header-title",
                    match nav.view {
                        PlaceView::Start => "Projects".to_owned(),
                        PlaceView::Machines => "Machines".to_owned(),
                        PlaceView::Project => nav.project_name.clone(),
                        PlaceView::Session => title,
                    }
                }
            }
            if nav.needs_you > 0 {
                button {
                    class: "header-needs",
                    r#type: "button",
                    "aria-label": "{needs_label}",
                    title: "Go to a session that waits for you",
                    onclick: move |_| view.act(Action::NextWaiting),
                    Icon { icon: Lucide::Hand, class: "small" }
                    span { class: "header-needs-text", "{needs}" }
                }
            }
            if in_session && !session.worktree_name.is_empty() {
                Worktree {}
            }
            // A demo's line is plain: what is typed crosses the network as it is.
            if unencrypted() {
                span {
                    class: "header-unencrypted",
                    role: "status",
                    title: "A demo's line isn't encrypted: whoever is on the network between can read and change what goes over it",
                    Icon { icon: Lucide::ShieldExclamationPoint, class: "small" }
                    span { class: "header-btw-text", "Unencrypted" }
                }
            }
            if in_session {
                // Any other session, of any project: where a touch screen has no Ctrl+K.
                IconButton {
                    icon: Lucide::ArrowLeftRight,
                    label: "Switch session (Ctrl+K)",
                    pressed: (switcher.0)(),
                    onclick: move |_| switcher.toggle(view),
                }
                button {
                    class: if changes.open { "header-btw selected" } else { "header-btw" },
                    class: if !changes.last_turn.is_empty() { "lit" },
                    r#type: "button",
                    "aria-label": "{changes_label}",
                    "aria-pressed": "{changes.open}",
                    onclick: move |_| {
                        let open = view.changes.peek().open;
                        view.act(if open { Action::CloseChanges } else { Action::ShowChanges });
                    },
                    Icon { icon: Lucide::FileDiff, class: "small" }
                    span { class: "header-btw-text",
                        if changes.last_turn.is_empty() {
                            "Changes"
                        } else {
                            "{changes.last_turn}"
                        }
                    }
                }
                // Side questions: labelled, as a bare question mark reads as help.
                if session.can_btw {
                    button {
                        class: if side_shown { "header-btw selected" } else { "header-btw" },
                        class: if side_lit { "lit" },
                        r#type: "button",
                        "aria-label": if side_shown { "Fold the side questions away" } else { "Side questions (/btw)" },
                        onclick: move |_| view.act(Action::ToggleSide),
                        Icon { icon: Lucide::MessageCircleDashed, class: "small" }
                        span { class: "header-btw-text", "btw" }
                        // An answer came while folded away.
                        if side.unseen {
                            span { class: "header-unseen", "aria-hidden": "true" }
                        }
                    }
                }
            }
            // Wide, in the bar; narrow, a menu behind the button before them, put away by Esc, a
            // press beside it, or by what it does.
            IconButton {
                icon: Lucide::Ellipsis,
                class: "header-more-button",
                label: "More",
                pressed: more(),
                onclick: move |_| more.toggle(),
            }
            if more() {
                div {
                    class: "header-more-backdrop",
                    onclick: move |_| more.set(false),
                }
            }
            div {
                class: if more() { "header-more open" } else { "header-more" },
                onclick: move |_| more.set(false),
                if in_session {
                    IconButton {
                        icon: Lucide::SquarePen,
                        label: "New session",
                        onclick: move |_| dialog.set(Some(super::pages::Dialog::NewSession)),
                    }
                }
                button {
                    class: "header-btw {level(binding_limit)}",
                    r#type: "button",
                    "aria-label": if in_session { format!("Usage: {usage}") } else { "Usage overview".to_owned() },
                    onclick: move |_| view.act(Action::ShowUsage),
                    Icon { icon: Lucide::Gauge, class: "small" }
                    span { "{usage}" }
                }
                IconButton {
                    icon: Lucide::Palette,
                    label: "Theme",
                    pressed: theme_open(),
                    onclick: move |event: Event<MouseData>| {
                        event.stop_propagation();
                        theme_open.set(!theme_open());
                    },
                }
                IconButton {
                    icon: Lucide::Settings,
                    label: "Settings (Ctrl+,)",
                    onclick: move |_| {
                        theme_open.set(false);
                        settings.open(view);
                    },
                }
            }
            if theme_open() {
                div {
                    class: "theme-backdrop",
                    onclick: move |_| theme_open.set(false),
                }
                ThemePopover {
                    look: look(),
                    appearance: appearance(),
                    close: move |()| theme_open.set(false),
                }
            }
        }
    }
}

/// Colour theme and dark/light appearance picker (`ui/theme_picker.slint`).
#[component]
fn ThemePopover(look: Look, appearance: Appearance, close: EventHandler<()>) -> Element {
    let view = use_context::<View>();
    let themes: [(Look, &str, &str, &str, &str, &str); 12] = [
        (
            Look::Gruvbox,
            "Gruvbox",
            "",
            "#282828",
            "#ebdbb2",
            "#fe8019",
        ),
        (Look::Plain, "Plain", "", "#202020", "#e8e8e8", "#6ea8fe"),
        (
            Look::Catppuccin,
            "Catppuccin",
            "",
            "#1e1e2e",
            "#cdd6f4",
            "#cba6f7",
        ),
        (
            Look::TokyoNight,
            "Tokyo Night",
            "",
            "#1a1b26",
            "#c0caf5",
            "#7aa2f7",
        ),
        (
            Look::RosePine,
            "Rosé Pine",
            "",
            "#191724",
            "#e0def4",
            "#ebbcba",
        ),
        (
            Look::Everforest,
            "Everforest",
            "",
            "#2d353b",
            "#d3c6aa",
            "#a7c080",
        ),
        (Look::Nord, "Nord", "", "#2e3440", "#eceff4", "#88c0d0"),
        (Look::Modus, "Modus", "AAA", "#000000", "#ffffff", "#79a8ff"),
        (
            Look::ModusColorblind,
            "Modus Colorblind",
            "AAA · CVD",
            "#000000",
            "#ffffff",
            "#62b6ff",
        ),
        (
            Look::BlueTui,
            "Blue TUI",
            "TUI",
            "#0000aa",
            "#ffffff",
            "#00aaaa",
        ),
        (
            Look::AmberCrt,
            "Amber CRT",
            "TUI",
            "#120c04",
            "#ffb000",
            "#ffd060",
        ),
        (
            Look::Classic95,
            "Classic 95",
            "1995",
            "#c0c0c0",
            "#000000",
            "#000080",
        ),
    ];
    let modes: [(Appearance, &str); 3] = [
        (Appearance::Auto, "Auto"),
        (Appearance::Dark, "Dark"),
        (Appearance::Light, "Light"),
    ];
    rsx! {
        div {
            class: "theme-popover",
            role: "dialog",
            "aria-label": "Theme and appearance",
            onkeydown: move |event: Event<KeyboardData>| {
                if event.key() == Key::Escape {
                    close.call(());
                }
            },
            div { class: "theme-modes", role: "group", "aria-label": "Appearance",
                for (mode, label) in modes {
                    button {
                        class: "theme-mode",
                        r#type: "button",
                        "aria-pressed": "{appearance == mode}",
                        onclick: move |_| view.act(Action::ChooseAppearance(mode)),
                        "{label}"
                    }
                }
            }
            div { class: "theme-divider" }
            div { class: "theme-list", role: "group", "aria-label": "Colour theme",
                for (candidate, name, tag, bg, fg, accent) in themes {
                    button {
                        class: "theme-row",
                        r#type: "button",
                        "aria-pressed": "{look == candidate}",
                        onclick: move |_| view.act(Action::ChooseLook(candidate)),
                        span { class: "theme-swatch", style: "background: {bg};",
                            span { class: "theme-dot", style: "background: {fg};" }
                            span { class: "theme-dot", style: "background: {accent};" }
                        }
                        span { class: "theme-row-name", "{name}" }
                        if !tag.is_empty() {
                            span { class: "theme-row-tag", "{tag}" }
                        }
                    }
                }
            }
        }
    }
}

/// Shows the session's git worktree and its branch, and opens the worktree when clicked.
#[component]
fn Worktree() -> Element {
    let view = use_context::<View>();
    let session = view.session.read();
    let branch_differs =
        !session.worktree_branch.is_empty() && session.worktree_branch != session.worktree_name;
    rsx! {
        div { class: "worktree",
            button {
                id: WORKTREE,
                class: "worktree-button",
                "aria-label": "Open the worktree {session.worktree_name}",
                onclick: move |_| view.act(Action::OpenWorktree),
                Icon { icon: Lucide::GitBranch, class: "small worktree-icon" }
                span { class: "worktree-name", "{session.worktree_name}" }
                if branch_differs {
                    span { class: "caption", "{session.worktree_branch}" }
                }
            }
        }
    }
}
