//! The Android app: the page's window in Android's WebView, reaching an edualcd it was paired
//! with over the network.

use std::path::PathBuf;

use dioxus::prelude::*;
use edualc_core::ids::SessionId;
use edualc_core::ipc::pairing::{Address, Invitation, Server};
use edualc_core::ipc::servers::Servers;
use edualc_core::line;
use edualc_core::link::{Greeting, Link};
use edualc_core::sessions::Saved;

use crate::web::widgets::{Button, Icon, IconButton, Lucide};
use crate::web::{Frame, Shell, View};

pub mod java;

const START_STYLE: Asset = asset!("/assets/start.css");
const HERON: Asset = asset!("/assets/heron/heron.svg");

/// Where the app is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stage {
    /// Reading what the app kept, as it starts.
    Opening,
    /// On the start screen; why the last edualcd wasn't reached or was left, if it was.
    Choosing(Option<String>),
    /// Reaching the edualcd paired as this name.
    Reaching(String),
    /// The window, its line open to the edualcd paired as this name.
    Running(String),
}

/// What is being typed to pair with an edualcd: kept while the start screen goes and comes
/// back, so that a pairing that failed is mended, not pasted again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Form {
    address: String,
    name: String,
}

/// The session the window showed last, and on which edualcd: opened again as the app starts
/// anew there.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LastShown {
    server: String,
    session: Option<SessionId>,
}

/// What the app keeps: the edualcds paired with, the session shown last, and the folder they
/// are kept in.
#[derive(Debug, Default)]
struct Kept {
    servers: Servers,
    last: Option<LastShown>,
    /// None if Android named no folder for the app's files: nothing is kept then.
    dir: Option<PathBuf>,
    /// The paired edualcds' file didn't read: it isn't written over, which would lose them all.
    unreadable: bool,
}

impl Kept {
    /// Pairings made with join codes. Those kept before in `servers.json` hold no device and a
    /// token no edualcd takes now: that file is left as it is, unread.
    const SERVERS: &str = "pairings.json";
    const LAST: &str = "last-shown.json";

    /// Reads what was kept, asking Android beside the window; with why nothing was, if nothing
    /// was.
    async fn load() -> (Self, Option<String>) {
        let (answer, answered) = async_channel::bounded(1);
        java::files_dir(move |dir| {
            if answer.send_blocking(dir).is_err() {
                tracing::debug!("the app ended as Android named its folder");
            }
        });
        let dir = match answered.recv().await {
            Ok(Ok(dir)) => dir,
            Ok(Err(error)) => return (Self::default(), Some(error.to_string())),
            Err(_gone) => {
                return (
                    Self::default(),
                    Some("Android named no folder for the app's files".to_owned()),
                );
            }
        };
        let last = std::fs::read(dir.join(Self::LAST))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let (servers, problem) = match Servers::load(&dir.join(Self::SERVERS)) {
            Ok(servers) => (servers, None),
            Err(error) => (
                Servers::default(),
                Some(format!(
                    "{error}. Nothing paired now is kept, so that it isn't written over."
                )),
            ),
        };
        let kept = Self {
            servers,
            last,
            dir: Some(dir),
            unreadable: problem.is_some(),
        };
        (kept, problem)
    }

    /// Writes the paired edualcds; why they weren't, if they weren't.
    fn save(&self) -> Option<String> {
        if self.unreadable {
            return Some(
                "the paired edualcds' file doesn't read: it isn't written over".to_owned(),
            );
        }
        let dir = self.dir.as_ref()?;
        self.servers
            .save(&dir.join(Self::SERVERS))
            .err()
            .map(|error| error.to_string())
    }

    /// Keeps the session `last` shows (best effort: lost, the window opens on the projects).
    fn keep_last(&mut self, last: LastShown) {
        if self.last.as_ref() == Some(&last) {
            return;
        }
        if let Some(dir) = &self.dir
            && let Ok(bytes) = serde_json::to_vec(&last)
            && let Err(error) = edualc_core::replace::replace(&dir.join(Self::LAST), &bytes, 0o600)
        {
            tracing::warn!(%error, "the session shown wasn't kept");
        }
        self.last = Some(last);
    }

    /// Returns the session shown last on the edualcd paired as `name`, if any.
    fn last_on(&self, name: &str) -> Option<SessionId> {
        self.last
            .as_ref()
            .filter(|last| last.server == name)
            .and_then(|last| last.session.clone())
    }
}

/// What the app asks to reach an edualcd, by the name it is kept as.
#[derive(Debug, Clone, PartialEq)]
struct Reach {
    name: String,
    way: Way,
}

/// How an edualcd is reached.
#[derive(Debug, Clone, PartialEq)]
enum Way {
    /// Paired before.
    Listed(Server),
    /// A demo's address, new: kept once reached.
    Demo(Server),
    /// Joined first with an invitation's code, once: kept once reached.
    Invited(Invitation),
}

/// The app.
#[component]
pub fn App() -> Element {
    let view = use_hook(View::new);
    use_context_provider(|| view);
    let mut kept = use_signal(Kept::default);
    let mut stage = use_signal(|| Stage::Opening);
    let form = use_signal(Form::default);
    // Bumped by each reach and by giving one up: an answer for another is let go.
    let mut attempt = use_signal(|| 0_u32);
    // Run here, whoever asks (the start screen goes as the window comes): what it spawns is the
    // app's, as long as it runs.
    let reaching = use_callback(move |asked: Reach| reach(view, stage, kept, form, attempt, asked));
    // Images are drawn at the screen's scale, which the WebView knows.
    use_hook(move || {
        spawn(async move {
            let asked = document::eval("return window.devicePixelRatio;");
            if let Ok(ratio) = asked.join::<f64>().await {
                let mut page = view.page;
                page.write().pixel_ratio = ratio;
            }
        });
    });
    // Read as the app starts; the edualcd reached last is reached again at once.
    use_hook(move || {
        spawn(async move {
            let (loaded, problem) = Kept::load().await;
            let default = loaded
                .servers
                .chosen(None)
                .ok()
                .filter(|_| problem.is_none());
            kept.set(loaded);
            match default {
                Some((name, server)) => reaching(Reach {
                    name,
                    way: Way::Listed(server),
                }),
                None => stage.set(Stage::Choosing(problem)),
            }
        });
    });
    // The session shown, kept as it changes, to be opened again.
    let shown = use_memo(move || view.page.read().session.clone());
    use_effect(move || {
        let session = shown();
        if let Stage::Running(server) = &*stage.peek() {
            kept.write().keep_last(LastShown {
                server: server.clone(),
                session,
            });
        }
    });
    match stage() {
        Stage::Opening => rsx! {
            Screen {}
        },
        Stage::Running(_) => rsx! {
            Shell {}
        },
        Stage::Choosing(said) => rsx! {
            Start { reaching, kept, form, said }
        },
        Stage::Reaching(name) => rsx! {
            Screen {
                div { class: "start-reaching", role: "status",
                    span { class: "start-heron", style: "--heron: url('{HERON}');" }
                    "Reaching {name}…"
                    Button {
                        onclick: move |_| {
                            attempt += 1;
                            stage.set(Stage::Choosing(None));
                        },
                        "Cancel"
                    }
                }
            }
        },
    }
}

/// The start screen's frame: the window's look, a column in the middle.
#[component]
fn Screen(children: Element) -> Element {
    rsx! {
        Frame {
            document::Stylesheet { href: START_STYLE }
            main { class: "start", {children} }
        }
    }
}

/// The edualcds paired with, to reach one or forget it, and pairing with another.
#[component]
fn Start(
    reaching: Callback<Reach>,
    kept: Signal<Kept>,
    form: Signal<Form>,
    said: Option<String>,
) -> Element {
    let mut form = form;
    let mut problem = use_signal(|| None::<String>);
    // The edualcd whose forgetting waits for a yes: its token goes with it.
    let mut forgetting = use_signal(|| None::<String>);
    let listed: Vec<(String, Server, bool)> = {
        let kept = kept.read();
        let default = kept.servers.default_name();
        kept.servers
            .paired()
            .map(|(name, server)| (name.clone(), server.clone(), Some(name.as_str()) == default))
            .collect()
    };
    let mut pair = move || {
        let Form { address, name } = form.peek().clone();
        let (way, place) = match Address::parse(&address) {
            Ok(Address::Demo(demo)) => {
                let server = Server::Demo(demo);
                let place = server.place();
                (Way::Demo(server), place)
            }
            Ok(Address::Invitation(invitation)) => {
                let place = invitation.place();
                (Way::Invited(invitation), place)
            }
            Err(error) => return problem.set(Some(error.to_string())),
        };
        let named = name.trim().to_owned();
        let name = if named.is_empty() {
            kept.peek().servers.name_for(&place)
        } else {
            named
        };
        // Checked before the join code is spent.
        if let Err(taken) = kept.peek().servers.free(&name, &place) {
            return problem.set(Some(taken.to_string()));
        }
        problem.set(None);
        reaching(Reach { name, way });
    };
    let shown_problem = problem().or(said);
    let typed = form.read().clone();
    rsx! {
        Screen {
            header { class: "start-header",
                span { class: "start-heron", style: "--heron: url('{HERON}');" }
                h1 { "edualc" }
            }
            if let Some(problem) = shown_problem {
                p { class: "start-problem", role: "alert", "{problem}" }
            }
            section { class: "start-section",
                h2 { "Your edualcds" }
                if listed.is_empty() {
                    p { class: "caption",
                        "None yet: pair with one below. edualcd runs Claude Code, on your computer or another you reach."
                    }
                }
                ul { class: "start-servers",
                    for (named, server, default) in listed {
                        if forgetting().as_deref() == Some(named.as_str()) {
                            li { key: "{named}", class: "start-server start-forgetting", role: "alert",
                                span { class: "start-server-texts",
                                    span { class: "start-server-name", "Forget {named}?" }
                                    span { class: "caption",
                                        if server.is_demo() {
                                            "Its address goes."
                                        } else {
                                            "Its token goes with it: pairing again takes edualcd --pair on its machine. Forget the phone in edualc's Settings there too."
                                        }
                                    }
                                }
                                Button {
                                    danger: true,
                                    onclick: move |_| {
                                        kept.write().servers.forget(&named);
                                        let unsaved = kept.peek().save();
                                        problem.set(unsaved);
                                        forgetting.set(None);
                                    },
                                    "Forget"
                                }
                                Button { onclick: move |_| forgetting.set(None), "Keep" }
                            }
                        } else {
                            li { key: "{named}", class: "start-server",
                                button {
                                    class: "start-server-reach",
                                    // Its children are made first: the handler takes the name and
                                    // address last.
                                    onclick: move |_| {
                                        reaching(Reach {
                                            name: named.clone(),
                                            way: Way::Listed(server.clone()),
                                        })
                                    },
                                    Icon { icon: if server.is_demo() { Lucide::Sparkle } else { Lucide::SquareTerminal } }
                                    span { class: "start-server-texts",
                                        span { class: "start-server-name", "{named}" }
                                        span { class: "caption",
                                            "{server.authority()}"
                                            if server.is_demo() { " · demo, unencrypted" }
                                            if default { " · last reached" }
                                        }
                                    }
                                }
                                IconButton {
                                    icon: Lucide::Trash,
                                    label: format!("Forget {named}"),
                                    onclick: {
                                        let named = named.clone();
                                        move |_| forgetting.set(Some(named.clone()))
                                    },
                                }
                            }
                        }
                    }
                }
            }
            section { class: "start-section",
                h2 { "Pair with an edualcd" }
                p { class: "caption",
                    "Start edualcd where Claude Code is to run (systemctl --user enable --now edualcd), and paste the address it prints there: edualcd --pair. It starts https:// and holds a join code, good for one pairing within minutes. A demo's address (edualcd --demo) starts http://; its line isn't encrypted."
                }
                label { class: "start-label", r#for: "start-address", "Address" }
                textarea {
                    id: "start-address",
                    class: "field start-address",
                    rows: "3",
                    spellcheck: "false",
                    autocapitalize: "off",
                    autocomplete: "off",
                    "autocorrect": "off",
                    inputmode: "url",
                    placeholder: "https://…:7878/#join=…&fingerprint=…",
                    // Set as it is drawn, not from here after: the WebView's text is the one
                    // typed, however fast.
                    initial_value: "{typed.address}",
                    oninput: move |event| form.write().address = event.value(),
                }
                label { class: "start-label", r#for: "start-name", "Name (its host's, if left empty)" }
                input {
                    id: "start-name",
                    class: "field",
                    autocapitalize: "off",
                    "autocorrect": "off",
                    initial_value: "{typed.name}",
                    oninput: move |event| form.write().name = event.value(),
                    onkeydown: move |event| {
                        if event.key() == Key::Enter {
                            pair();
                        }
                    },
                }
                div { class: "start-actions",
                    Button {
                        primary: true,
                        disabled: typed.address.trim().is_empty(),
                        onclick: move |_| pair(),
                        "Pair"
                    }
                }
            }
        }
    }
}

/// An edualcd reached: its line, its greeting, and the session to open and where (neither: the
/// start page).
struct Reached {
    link: Link,
    greeting: Greeting,
    resume: Option<SessionId>,
    cwd: Option<PathBuf>,
}

/// Why an edualcd wasn't reached, with the pairing a join made before, if one did: its code is
/// spent, so it is kept all the same.
struct Unreached {
    joined: Option<Server>,
    error: line::Error,
}

/// Reaches the edualcd `way` names, joining it first with an invitation, opens its line, and
/// finds where the window opens: the session shown last there, if edualcd still keeps it, in
/// the folder it was started in; else the projects. Returns the server reached with the line.
/// Blocking: on a thread of its own.
fn reached(
    way: Way,
    last: Option<SessionId>,
    events: async_channel::Sender<edualc_core::app::Event>,
) -> Result<(Server, Reached), Unreached> {
    let (server, joined) = match way {
        Way::Listed(server) | Way::Demo(server) => (server, false),
        Way::Invited(invitation) => {
            let server = line::join(invitation).map_err(|error| Unreached {
                joined: None,
                error,
            })?;
            (server, true)
        }
    };
    let mut connected = line::connect(&server).map_err(|error| Unreached {
        joined: joined.then(|| server.clone()),
        error,
    })?;
    let home = connected.greeting.home.clone();
    let (resume, cwd) = match last {
        Some(id) => match connected.saved(&id) {
            Ok(Saved::StartedIn(folder)) => (Some(id), Some(folder)),
            Ok(Saved::Unplaced) => (Some(id), home),
            Ok(Saved::Nowhere) => (None, None),
            Err(error) => {
                tracing::info!(%error, "the session shown last wasn't found");
                (None, None)
            }
        },
        // Nothing to go on with: the projects, to choose from.
        None => (None, None),
    };
    let (link, greeting) = line::run(connected, events);
    let reached = Reached {
        link,
        greeting,
        resume,
        cwd,
    };
    Ok((server, reached))
}

/// Reaches the edualcd `asked` names on a thread (it blocks), and runs the window on its line
/// until it closes; then the start screen again. Paired anew, it is kept once reached, as the
/// one reached next time; reached from the list, it becomes that too. Given up meanwhile
/// (`attempt` moved on), its line is let go as it comes.
fn reach(
    view: View,
    mut stage: Signal<Stage>,
    mut kept: Signal<Kept>,
    mut form: Signal<Form>,
    mut attempt: Signal<u32>,
    asked: Reach,
) {
    let Reach { name, way } = asked;
    let keep = match way {
        Way::Listed(_) => false,
        Way::Demo(_) | Way::Invited(_) => true,
    };
    attempt += 1;
    let this = *attempt.peek();
    stage.set(Stage::Reaching(name.clone()));
    spawn(async move {
        let (events, received) = async_channel::unbounded();
        let (answer, answered) = async_channel::bounded(1);
        let (last, line_events) = (kept.peek().last_on(&name), events.clone());
        // The line's runtime is made and ended on threads of its own, never in this task.
        std::thread::spawn(move || {
            if answer
                .send_blocking(reached(way, last, line_events))
                .is_err()
            {
                tracing::debug!("the app ended as edualcd answered");
            }
        });
        let answer = answered.recv().await;
        if *attempt.peek() != this {
            // Given up on: dropped, its line ends. A device that joined meanwhile is left for
            // you to forget in edualc's Settings on edualcd's machine.
            return;
        }
        let (
            server,
            Reached {
                link,
                greeting,
                resume,
                cwd,
            },
        ) = match answer {
            Ok(Ok(reached)) => reached,
            Ok(Err(Unreached {
                joined: Some(server),
                error,
            })) => {
                let paired = kept.write().servers.pair(name.clone(), server);
                let said = match paired {
                    Ok(()) => {
                        form.set(Form::default());
                        if let Some(problem) = kept.peek().save() {
                            tracing::warn!(%problem, "the paired edualcds weren't kept");
                        }
                        format!("{name} is paired, but wasn't reached: {error}")
                    }
                    Err(taken) => taken.to_string(),
                };
                stage.set(Stage::Choosing(Some(said)));
                return;
            }
            Ok(Err(Unreached {
                joined: None,
                error,
            })) => {
                stage.set(Stage::Choosing(Some(format!("{name}: {error}"))));
                return;
            }
            Err(_gone) => {
                stage.set(Stage::Choosing(Some(format!("{name} wasn't reached"))));
                return;
            }
        };
        if keep || kept.peek().servers.default_name() != Some(name.as_str()) {
            let paired = if keep {
                kept.write().servers.pair(name.clone(), server.clone())
            } else {
                kept.write().servers.choose(&name);
                Ok(())
            };
            // Checked as it was asked; another may have been paired by that name meanwhile.
            if let Err(taken) = paired {
                stage.set(Stage::Choosing(Some(taken.to_string())));
                return;
            }
            if let Some(problem) = kept.peek().save() {
                tracing::warn!(%problem, "the paired edualcds weren't kept");
            }
        }
        if keep {
            form.set(Form::default());
        }
        // Another edualcd's draft, session, and loss aren't this one's.
        view.fresh_line(server.is_demo());
        let app = crate::web::begin(
            view,
            events,
            link,
            greeting,
            name.clone().into(),
            cwd,
            resume,
        );
        stage.set(Stage::Running(name));
        // Asked here, with the app in front: Android shows no question from the background.
        java::ask_to_notify();
        app.run(received).await;
        // The window closed: its line ends with it.
        let mut shown_events = view.events;
        shown_events.set(None);
        stage.set(Stage::Choosing(None));
    });
}
