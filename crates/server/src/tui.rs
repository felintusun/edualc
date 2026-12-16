//! `wartend tui` (`wartend rat`): what the wartend that runs serves, the devices that joined it,
//! and an address to pair one more with, in the terminal.

use std::time::{Duration, SystemTime};

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize as _};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Paragraph, Row, Table, Tabs, Wrap};
use ratatui::{DefaultTerminal, Frame};
use warte_core::ipc::pairing::Invitation;
use warte_core::ipc::{self, Answer, Device, DeviceId, DevicesRefused, LocalRead, Read, ShortCode};

use crate::local::{self, Local};

/// How often wartend is asked again.
const REFRESH: Duration = Duration::from_secs(1);

/// Runs the view until you quit it.
pub fn run() -> std::process::ExitCode {
    match ratatui::run(|terminal| Tui::new().run(terminal)) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("wartend: the terminal failed: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

struct Tui {
    view: View,
    line: Option<Local>,
    seen: Result<Seen, local::Error>,
}

/// The view shown; the Pair view holds the join code it shows.
enum View {
    Overview,
    Devices,
    Pair(Pairing),
}

/// The join code the Pair view shows.
enum Pairing {
    /// None asked for yet.
    Asking,
    Shown(Shown),
    Refused(local::Error),
}

struct Shown {
    invitations: Vec<Invitation>,
    short: ShortCode,
    /// The first address as a QR code, in block characters.
    qr: Result<String, qrcode::types::QrError>,
    until: SystemTime,
    /// The newest device as the code was made: a newer one joined with it.
    newest: Option<DeviceId>,
}

/// What wartend said last.
struct Seen {
    serving: ipc::Serving,
    /// The sessions of every program running on this machine, as Warte's window lists them.
    sessions: usize,
    devices: Result<Vec<Device>, DevicesRefused>,
}

impl Tui {
    fn new() -> Self {
        let mut line = None;
        let seen = look(&mut line);
        Self {
            view: View::Overview,
            line,
            seen,
        }
    }

    fn run(mut self, terminal: &mut DefaultTerminal) -> std::io::Result<()> {
        loop {
            let now = SystemTime::now();
            terminal.draw(|frame| self.draw(frame, now))?;
            if event::poll(REFRESH)?
                && let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                let shown = self.view.index();
                let views = View::TITLES.len();
                let chosen = match Asked::by(key.code) {
                    Some(Asked::Quit) => return Ok(()),
                    Some(Asked::View(chosen)) => chosen,
                    Some(Asked::Next) => (shown + 1) % views,
                    Some(Asked::Previous) => (shown + views - 1) % views,
                    None => shown,
                };
                if chosen != shown {
                    self.view = View::at(chosen);
                }
            }
            self.refresh(SystemTime::now());
        }
    }

    /// Asks wartend again, and for a new join code where the one shown was used or expired.
    fn refresh(&mut self, now: SystemTime) {
        self.seen = look(&mut self.line);
        if let (Ok(seen), Some(local), View::Pair(pairing)) =
            (&self.seen, &mut self.line, &mut self.view)
        {
            let newest = seen.newest();
            let stale = match pairing {
                Pairing::Shown(shown) => shown.used_or_expired(now, newest),
                Pairing::Asking | Pairing::Refused(_) => true,
            };
            if stale {
                *pairing = Pairing::ask(local, newest);
            }
        }
    }

    fn draw(&self, frame: &mut Frame, now: SystemTime) {
        let [tabs, body, help] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());
        frame.render_widget(
            Tabs::new(View::TITLES)
                .select(self.view.index())
                .highlight_style(Style::new().bold().reversed()),
            tabs,
        );
        match (&self.seen, &self.view) {
            (Err(error), _) => frame.render_widget(
                Paragraph::new(format!("wartend isn't reached: {error}")).wrap(Wrap { trim: true }),
                body,
            ),
            (Ok(seen), View::Overview) => frame.render_widget(seen.overview(), body),
            (Ok(seen), View::Devices) => seen.draw_devices(frame, body),
            (Ok(_), View::Pair(pairing)) => pairing.draw(frame, body, now),
        }
        frame.render_widget(Line::from("Tab or 1–3: views · q: quit").dim(), help);
    }
}

/// What a key asks of the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    Quit,
    /// The view at this place among the tabs.
    View(usize),
    Next,
    Previous,
}

impl Asked {
    const fn by(code: KeyCode) -> Option<Self> {
        match code {
            KeyCode::Char('q') | KeyCode::Esc => Some(Self::Quit),
            KeyCode::Char('1') => Some(Self::View(0)),
            KeyCode::Char('2') => Some(Self::View(1)),
            KeyCode::Char('3') => Some(Self::View(2)),
            KeyCode::Tab | KeyCode::Right => Some(Self::Next),
            KeyCode::BackTab | KeyCode::Left => Some(Self::Previous),
            KeyCode::Char(_)
            | KeyCode::Backspace
            | KeyCode::Enter
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Delete
            | KeyCode::Insert
            | KeyCode::F(_)
            | KeyCode::Null
            | KeyCode::CapsLock
            | KeyCode::ScrollLock
            | KeyCode::NumLock
            | KeyCode::PrintScreen
            | KeyCode::Pause
            | KeyCode::Menu
            | KeyCode::KeypadBegin
            | KeyCode::Media(_)
            | KeyCode::Modifier(_) => None,
        }
    }
}

/// Asks wartend what it serves and runs, over `line`, reaching it first if the line is gone;
/// a line that broke is let go of.
fn look(line: &mut Option<Local>) -> Result<Seen, local::Error> {
    let mut local = match line.take() {
        Some(local) => local,
        None => Local::reach()?,
    };
    let seen = Seen::read(&mut local)?;
    *line = Some(local);
    Ok(seen)
}

impl View {
    const TITLES: [&str; 3] = ["Overview", "Devices", "Pair"];

    const fn index(&self) -> usize {
        match self {
            Self::Overview => 0,
            Self::Devices => 1,
            Self::Pair(_) => 2,
        }
    }

    const fn at(index: usize) -> Self {
        match index {
            0 => Self::Overview,
            1 => Self::Devices,
            _ => Self::Pair(Pairing::Asking),
        }
    }
}

impl Seen {
    fn read(local: &mut Local) -> Result<Self, local::Error> {
        let serving = local::serving(local)?;
        let Answer::Live(live) = local.read(Read::Live)? else {
            return Err(local::Error::Misanswered);
        };
        let Answer::Devices(devices) = local.read_here(LocalRead::Devices)? else {
            return Err(local::Error::Misanswered);
        };
        Ok(Self {
            serving,
            sessions: live.len(),
            devices,
        })
    }

    fn newest(&self) -> Option<DeviceId> {
        match &self.devices {
            Ok(devices) => devices.iter().map(|device| device.id).max(),
            Err(_) => None,
        }
    }

    fn overview(&self) -> Paragraph<'static> {
        let row = |label: &str, value: String| {
            Line::from(vec![format!("{label:<11}").bold(), value.into()])
        };
        let sessions = format!("{} running", self.sessions);
        let network = match self.serving.network {
            Some(address) => format!("listening at {address}"),
            None => "not served".to_owned(),
        };
        let bluetooth = if self.serving.bluetooth {
            "served"
        } else {
            "not served"
        };
        let devices = match &self.devices {
            Ok(devices) => {
                let connected = devices.iter().filter(|device| device.lines > 0).count();
                format!("{} paired, {connected} connected", devices.len())
            }
            Err(refused) => refused.to_string(),
        };
        Paragraph::new(vec![
            row("wartend", "running".to_owned()),
            row("Sessions", sessions),
            row("Network", network),
            row("Bluetooth", bluetooth.to_owned()),
            row("Devices", devices),
        ])
        .wrap(Wrap { trim: true })
    }

    fn draw_devices(&self, frame: &mut Frame, area: Rect) {
        match &self.devices {
            Ok(devices) if devices.is_empty() => frame.render_widget(
                Paragraph::new("None paired. The Pair view shows an address to pair one with."),
                area,
            ),
            Ok(devices) => {
                let rows = devices.iter().map(|device| {
                    let connected = match device.lines {
                        0 => "not connected".to_owned(),
                        1 => "connected".to_owned(),
                        lines => format!("connected on {lines} lines"),
                    };
                    let paired = match warte_core::sessions::age(Some(device.joined)).as_str() {
                        "now" => "paired just now".to_owned(),
                        age => format!("paired {age} ago"),
                    };
                    Row::new([device.name.to_string(), connected, paired])
                });
                frame.render_widget(
                    Table::new(
                        rows,
                        [
                            Constraint::Fill(2),
                            Constraint::Fill(1),
                            Constraint::Fill(1),
                        ],
                    )
                    .header(Row::new(["Device", "Line", "Paired"]).bold()),
                    area,
                );
            }
            Err(refused) => frame.render_widget(
                Paragraph::new(refused.to_string()).wrap(Wrap { trim: true }),
                area,
            ),
        }
    }
}

impl Pairing {
    /// Asks wartend for a join code, at the addresses it serves.
    fn ask(local: &mut Local, newest: Option<DeviceId>) -> Self {
        match local::invitations(local, None) {
            Ok(local::Invitations {
                addresses,
                short,
                until,
            }) => match addresses.first() {
                Some(first) => Self::Shown(Shown {
                    qr: qr(first),
                    invitations: addresses,
                    short,
                    until,
                    newest,
                }),
                None => Self::Refused(DevicesRefused::NotServing.into()),
            },
            Err(error) => Self::Refused(error),
        }
    }

    fn draw(&self, frame: &mut Frame, area: Rect, now: SystemTime) {
        match self {
            Self::Asking => frame.render_widget(Paragraph::new("Asking for a join code…"), area),
            Self::Refused(error) => frame.render_widget(
                Paragraph::new(error.to_string()).wrap(Wrap { trim: true }),
                area,
            ),
            Self::Shown(shown) => shown.draw(frame, area, now),
        }
    }
}

impl Shown {
    /// Returns whether the code shown is spent: it expired, or a device joined since it was
    /// made, as wartend numbers each device after the one before.
    fn used_or_expired(&self, now: SystemTime, newest: Option<DeviceId>) -> bool {
        now >= self.until || newest > self.newest
    }

    fn draw(&self, frame: &mut Frame, area: Rect, now: SystemTime) {
        let left = self
            .until
            .duration_since(now)
            .map_or(0, |left| left.as_secs());
        let mut text = Text::default();
        for invitation in &self.invitations {
            text.push_line(invitation.url());
        }
        text.push_line("Or, on the other machine:");
        for invitation in &self.invitations {
            text.push_line(format!(
                "  warten --pair {} {}",
                invitation.endpoint, self.short
            ));
        }
        text.push_line(format!(
            "Pairs one device, for {}:{:02} more. A new code shows once it is used.",
            left / 60,
            left % 60
        ));
        let words = Paragraph::new(text).wrap(Wrap { trim: true });
        match &self.qr {
            Ok(qr) => {
                let width = qr
                    .lines()
                    .map(|line| line.chars().count())
                    .max()
                    .unwrap_or(0);
                let height = qr.lines().count();
                let [code, below] = Layout::vertical([
                    Constraint::Length(u16::try_from(height).unwrap_or(u16::MAX)),
                    Constraint::Fill(1),
                ])
                .spacing(1)
                .areas(area);
                let [code, _] = Layout::horizontal([
                    Constraint::Length(u16::try_from(width).unwrap_or(u16::MAX)),
                    Constraint::Fill(1),
                ])
                .areas(code);
                // Dark modules on light, whatever the terminal's colours: as a reader expects.
                frame.render_widget(
                    Paragraph::new(qr.as_str())
                        .style(Style::new().fg(Color::Black).bg(Color::White)),
                    code,
                );
                frame.render_widget(words, below);
            }
            Err(error) => {
                let [why, below] =
                    Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
                frame.render_widget(Line::from(format!("No QR code: {error}")), why);
                frame.render_widget(words, below);
            }
        }
    }
}

/// Draws the address as a QR code, two modules to a character.
fn qr(invitation: &Invitation) -> Result<String, qrcode::types::QrError> {
    Ok(qrcode::QrCode::new(invitation.url())?
        .render::<qrcode::render::unicode::Dense1x2>()
        .quiet_zone(true)
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use warte_core::ipc::DeviceName;

    const WIDTH: u16 = 120;

    fn drawn(height: u16, draw: impl FnOnce(&mut Frame)) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, height)).expect("a terminal");
        terminal.draw(draw).expect("drawn");
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(usize::from(WIDTH))
            .map(|row| {
                let text = row.iter().fold(String::new(), |mut text, square| {
                    text.push_str(square.symbol());
                    text
                });
                text.trim_end().to_owned()
            })
            .collect()
    }

    fn device(id: DeviceId, name: &str, lines: u32) -> Device {
        Device {
            id,
            name: DeviceName::parse(name).expect("a device's name"),
            joined: SystemTime::now(),
            transport: None,
            last_seen: None,
            lines,
        }
    }

    #[test]
    fn a_code_is_spent_once_it_expires_or_a_device_joins_with_it() {
        let made = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let first = DeviceId::default().next();
        let shown = Shown {
            invitations: Vec::new(),
            short: "1-acorn-ember".parse().expect("a short code"),
            qr: Ok(String::new()),
            until: made + Duration::from_secs(300),
            newest: Some(first),
        };
        let later = made + Duration::from_secs(299);
        assert!(!shown.used_or_expired(later, Some(first)));
        assert!(shown.used_or_expired(shown.until, Some(first)));
        assert!(shown.used_or_expired(later, Some(first.next())));
        // Forgetting a device spends no code.
        assert!(!shown.used_or_expired(later, None));

        let before_any = Shown {
            newest: None,
            ..shown
        };
        assert!(before_any.used_or_expired(later, Some(first)));
    }

    #[test]
    fn the_overview_says_what_wartend_serves_and_runs() {
        let first = DeviceId::default().next();
        let seen = Seen {
            serving: ipc::Serving {
                network: Some(std::net::SocketAddr::from(([192, 0, 2, 1], 7878))),
                bluetooth: false,
            },
            sessions: 2,
            devices: Ok(vec![
                device(first, "laptop", 1),
                device(first.next(), "phone", 0),
            ]),
        };
        let lines = drawn(5, |frame| {
            frame.render_widget(seen.overview(), frame.area())
        });
        assert_eq!(
            lines,
            [
                "wartend    running",
                "Sessions   2 running",
                "Network    listening at 192.0.2.1:7878",
                "Bluetooth  not served",
                "Devices    2 paired, 1 connected",
            ]
        );
    }

    #[test]
    fn the_devices_view_says_which_device_is_connected() {
        let first = DeviceId::default().next();
        let seen = Seen {
            serving: ipc::Serving::default(),
            sessions: 0,
            devices: Ok(vec![
                device(first, "laptop", 2),
                device(first.next(), "phone", 0),
            ]),
        };
        let lines = drawn(3, |frame| seen.draw_devices(frame, frame.area()));
        let row = |name: &str| {
            lines
                .iter()
                .find(|line| line.starts_with(name))
                .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        };
        assert_eq!(
            row("laptop").as_deref(),
            Some("laptop connected on 2 lines paired just now")
        );
        assert_eq!(
            row("phone").as_deref(),
            Some("phone not connected paired just now")
        );
    }

    #[test]
    fn a_refused_code_says_why_where_the_code_would_be() {
        let refused = DevicesRefused::NotServing;
        let pairing = Pairing::Refused(refused.clone().into());
        let lines = drawn(2, |frame| {
            pairing.draw(frame, frame.area(), SystemTime::now());
        });
        assert_eq!(lines.first(), Some(&refused.to_string()));
    }
}
