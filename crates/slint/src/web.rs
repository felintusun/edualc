//! The browser demo: the window in a page, with a script in place of the daemon.

use slint::ComponentHandle;

use crate::app::{self, App, Desktop};
use crate::ids::SessionId;
use crate::settings::Settings;
use crate::{generated, ui};

mod daemon;
mod llm;
/// How many messages to the daemon may wait; the demo's answers them at once.
const QUEUE: usize = 1024;

pub(crate) fn main() {
    let window = match generated::AppWindow::new() {
        Ok(window) => window,
        Err(error) => {
            tracing::error!(%error, "no window");
            return;
        }
    };
    let (events, received) = async_channel::unbounded();
    let (link, requests) = async_channel::bounded(QUEUE);
    ui::wire(&window, &events);
    let frontend = ui::SlintFrontend::new(
        window.clone_strong(),
        crate::appearance::Fonts {
            sans: None,
            mono: None,
        },
        events.clone(),
    );
    let mut settings = Settings::default();
    settings.trusted_folders = vec![
        edualc_core::demo::world::Folder::FeatureShowcase
            .path()
            .to_path_buf(),
        edualc_core::demo::world::Folder::Trailhead
            .path()
            .to_path_buf(),
    ];
    settings.project_marks.insert(
        edualc_core::demo::world::Folder::FeatureShowcase
            .path()
            .to_path_buf(),
        crate::settings::ProjectMark::Pinned,
    );
    let mut app = App::new(
        frontend,
        events.clone(),
        link,
        Desktop::in_the_browser(crate::appearance::DEFAULT_TEXT_SIZE),
        Ok(settings),
        app::Start {
            cwd: Some(
                edualc_core::demo::world::Folder::Trailhead
                    .path()
                    .to_path_buf(),
            ),
            backend: crate::provider::Backend::Claude,
            model: None,
        },
    );
    app.begin(
        Vec::new(),
        Vec::new(),
        Some(SessionId::from(edualc_core::demo::world::FIRST)),
        None,
        None,
    );
    let started = slint::spawn_local(app.run(received))
        .and_then(|_app| slint::spawn_local(daemon::run(requests, events)));
    if let Err(error) = started {
        tracing::error!(%error, "the demo couldn't start");
        return;
    }
    if let Err(error) = window.run() {
        tracing::error!(%error, "the window couldn't run");
    }
}
