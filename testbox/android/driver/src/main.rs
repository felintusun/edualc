//! Drives edualc's Android app on an emulator, in testbox/android's image: boots Android,
//! installs the app, and checks that it joins edualcd with the join code in `EDUALC_JOIN`,
//! comes back as the same device once started again, and is refused the code once spent.
//! `testbox-android host` is the host's side (`host`).
//!
//! Every wait is on what announces it: the emulator's "Boot completed", `am start -W`, and in
//! the app's page, the elements it shows (`devtools`). A wait's upper bound only turns a hang
//! into a failure that says what showed.

mod devtools;
mod external;
mod host;

use std::io::{BufRead as _, BufReader};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use devtools::Page;

/// The app, as dx names its package (crates/server/Dioxus.toml) and its activity.
const PACKAGE: &str = "io.github.felintusun.edualc";
const ACTIVITY: &str = "io.github.felintusun.edualc/dev.dioxus.main.MainActivity";
const APK: &str = "/opt/testbox/edualc.apk";
/// What the emulator prints once Android has booted.
const BOOTED: &str = "Boot completed";
const BOOT_PATIENCE: Duration = Duration::from_secs(600);
/// Where adb forwards the app's WebView devtools socket to, here.
const DEVTOOLS_PORT: u16 = 9333;

/// Why a run failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("EDUALC_JOIN holds no address to join edualcd with: {0}")]
    NoAddress(#[source] std::env::VarError),
    #[error("EDUALC_JOIN's address names no port")]
    NoPort,
    #[error("couldn't run the emulator: {0}")]
    Emulator(#[source] std::io::Error),
    #[error("the emulator ended before Android booted")]
    NotBooted,
    #[error("Android didn't boot within {0:?}")]
    SlowBoot(Duration),
    #[error("{logged}: not within {patience:?}")]
    NotLogged { logged: Logged, patience: Duration },
    #[error("adb logcat ended before {logged}")]
    LogEnded { logged: Logged },
    #[error("couldn't run adb: {0}")]
    Adb(#[source] std::io::Error),
    #[error("adb {args} failed: {said}")]
    AdbFailed { args: String, said: String },
    #[error("the app runs no process")]
    NoProcess,
    #[error(transparent)]
    Devtools(#[from] devtools::Error),
    #[error("{check}: the app showed {shown:?}")]
    Unexpected { check: Check, shown: String },
}

/// A line the driver waits for in Android's log.
#[derive(Debug, Clone, Copy)]
pub enum Logged {
    /// Android has applied the AVD's device overlay (`-d pixel_5`, testbox/android/Containerfile),
    /// a few seconds after the user is unlocked. The app is started after it: the overlay is a
    /// configuration change that sets the app's activity up again, which the app doesn't live
    /// through (wry's Android glue then locks a mutex destroyed with the first activity).
    Overlaid,
    /// The app's WebView has drawn its page: wry turned on its devtools before (`main_pipe.rs`,
    /// "Enable devtools"), so its devtools socket answers. `am start -W` returns earlier, at the
    /// splash screen's first frame.
    Drawn,
}

impl Logged {
    /// Returns the line, as the system image's revision checked in the Containerfile logs it.
    const fn line(self) -> &'static str {
        match self {
            Self::Overlaid => {
                "assets added: [/product/overlay/EmulationPixel5/EmulationPixel5Overlay.apk]"
            }
            Self::Drawn => "WebView overlays are enabled!",
        }
    }

    /// Returns the log buffer it is in: ActivityThread's in the system's, Chromium's in main.
    const fn buffer(self) -> &'static str {
        match self {
            Self::Overlaid => "system",
            Self::Drawn => "main",
        }
    }

    const fn patience(self) -> Duration {
        match self {
            Self::Overlaid => Duration::from_secs(120),
            Self::Drawn => Duration::from_secs(60),
        }
    }
}

impl std::fmt::Display for Logged {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Overlaid => "Android applied the device's overlay",
            Self::Drawn => "the app's WebView drew its page",
        })
    }
}

/// What the run checks.
#[derive(Debug, Clone, Copy)]
pub enum Check {
    Joins,
    ComesBack,
    RefusesSpentCode,
}

impl std::fmt::Display for Check {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Joins => "the app joins edualcd with the join code",
            Self::ComesBack => "the app, started again, reaches edualcd as the same device",
            Self::RefusesSpentCode => "the app, its data cleared, is refused the spent code",
        })
    }
}

/// Why a mode of the program failed.
#[derive(Debug, thiserror::Error)]
enum Failed {
    #[error(transparent)]
    Device(#[from] Error),
    #[error(transparent)]
    Host(#[from] host::Error),
}

fn main() -> ExitCode {
    let ran: Result<(), Failed> = match std::env::args().nth(1).as_deref() {
        Some("host") => host::run().map_err(Failed::from),
        Some(_) | None => on_the_device().map_err(Failed::from),
    };
    match ran {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("testbox-android: {error}");
            ExitCode::FAILURE
        }
    }
}

fn on_the_device() -> Result<(), Error> {
    let address = std::env::var("EDUALC_JOIN").map_err(Error::NoAddress)?;
    let port = port_of(&address).ok_or(Error::NoPort)?;
    let _emulator = boot()?;
    step("Android booted and applied the device's overlay");
    // The phone's loopback is its own: edualcd's port on it reaches the host's.
    let tcp = format!("tcp:{port}");
    adb(&["reverse", &tcp, &tcp])?;
    // Its runtime permissions granted, so that no prompt for them covers the app.
    adb(&["install", "-r", "-g", APK])?;
    step("the app is installed");

    let mut page = start()?;
    step("pairing with the join code");
    let shown = page.run(&pair(&address))?;
    passed(Check::Joins, &shown, shown == "window")?;

    adb(&["shell", "am", "force-stop", PACKAGE])?;
    let mut page = start()?;
    let shown = page.run(SHOWN)?;
    passed(Check::ComesBack, &shown, shown == "window")?;

    adb(&["shell", "am", "force-stop", PACKAGE])?;
    adb(&["shell", "pm", "clear", PACKAGE])?;
    let mut page = start()?;
    let shown = page.run(&pair(&address))?;
    passed(
        Check::RefusesSpentCode,
        &shown,
        shown.contains("refused the join code"),
    )?;
    Ok(())
}

fn passed(check: Check, shown: &str, as_wanted: bool) -> Result<(), Error> {
    if as_wanted {
        println!("testbox-android: {check}");
        Ok(())
    } else {
        Err(Error::Unexpected {
            check,
            shown: shown.to_owned(),
        })
    }
}

/// Returns the port in an `https://host:port/#…` address.
fn port_of(address: &str) -> Option<u16> {
    let authority = address.split_once("://")?.1.split(['/', '#']).next()?;
    authority.rsplit_once(':')?.1.parse().ok()
}

/// The emulator, ended when dropped.
struct Emulator(Child);

impl Drop for Emulator {
    fn drop(&mut self) {
        if let Err(error) = self.0.kill() {
            eprintln!("testbox-android: the emulator wasn't ended: {error}");
        }
    }
}

/// Boots the AVD the image made, without a window, and returns once Android says it booted.
fn boot() -> Result<Emulator, Error> {
    // The adb server first, so it finds the emulator as it comes up.
    adb(&["start-server"])?;
    let mut child = Command::new("emulator")
        .args([
            "-avd",
            "box",
            "-no-window",
            "-no-audio",
            "-no-boot-anim",
            "-no-snapshot",
        ])
        .args([
            "-no-metrics",
            "-gpu",
            "swiftshader_indirect",
            "-memory",
            "3072",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .map_err(Error::Emulator)?;
    let stdout = child.stdout.take().ok_or(Error::NotBooted)?;
    let emulator = Emulator(child);
    let boot = watch(stdout, BOOTED, Some("emulator"));
    match boot.recv_timeout(BOOT_PATIENCE) {
        Ok(()) => {}
        Err(mpsc::RecvTimeoutError::Timeout) => return Err(Error::SlowBoot(BOOT_PATIENCE)),
        Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Error::NotBooted),
    }
    adb(&["wait-for-device"])?;
    logged(Logged::Overlaid, None)?;
    Ok(emulator)
}

/// Returns once Android's log holds `wanted`, from the process `pid` if given. `adb logcat`
/// shows the log from its start, so a line logged before is found too.
fn logged(wanted: Logged, pid: Option<&str>) -> Result<(), Error> {
    let mut logcat = Command::new("adb");
    logcat.args(["logcat", "-b", wanted.buffer()]);
    if let Some(pid) = pid {
        logcat.arg(format!("--pid={pid}"));
    }
    let mut logcat = logcat.stdout(Stdio::piped()).spawn().map_err(Error::Adb)?;
    let stdout = logcat
        .stdout
        .take()
        .ok_or(Error::LogEnded { logged: wanted })?;
    let waited = watch(stdout, wanted.line(), None).recv_timeout(wanted.patience());
    if let Err(error) = logcat.kill() {
        eprintln!("testbox-android: adb logcat wasn't ended: {error}");
    }
    match waited {
        Ok(()) => Ok(()),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(Error::NotLogged {
            logged: wanted,
            patience: wanted.patience(),
        }),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(Error::LogEnded { logged: wanted }),
    }
}

/// Reads `output` on a thread of its own, each line printed after `echo` if given, and returns
/// a receiver that hears once a line holds `wanted`; it closes if the output ends first.
fn watch(
    output: impl std::io::Read + Send + 'static,
    wanted: &str,
    echo: Option<&str>,
) -> mpsc::Receiver<()> {
    let wanted = wanted.to_owned();
    let echo = echo.map(str::to_owned);
    let (heard, hearing) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if let Some(echo) = &echo {
                eprintln!("{echo}: {line}");
            }
            if line.contains(&wanted) && heard.send(()).is_err() {
                return;
            }
        }
    });
    hearing
}

/// Starts the app, waits until its activity is up, and opens its page.
fn start() -> Result<Page, Error> {
    adb(&["shell", "am", "start", "-W", "-n", ACTIVITY])?;
    let pid = adb(&["shell", "pidof", PACKAGE])?;
    let pid = pid.trim();
    if pid.is_empty() {
        return Err(Error::NoProcess);
    }
    step(&format!("the app runs as process {pid}"));
    logged(Logged::Drawn, Some(pid))?;
    step("its WebView drew its page");
    adb(&["forward", "--remove-all"])?;
    adb(&[
        "forward",
        &format!("tcp:{DEVTOOLS_PORT}"),
        &format!("localabstract:webview_devtools_remote_{pid}"),
    ])?;
    let page = Page::open(DEVTOOLS_PORT)?;
    step("its page is open to the driver");
    Ok(page)
}

/// Says what the driver got to, so that a failure shows where it was.
fn step(done: &str) {
    eprintln!("testbox-android: {done}");
}

/// Runs adb, and returns what it printed.
fn adb(args: &[&str]) -> Result<String, Error> {
    let output = Command::new("adb")
        .args(args)
        .output()
        .map_err(Error::Adb)?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(Error::AdbFailed {
            args: args.join(" "),
            said: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

/// A page script: resolves to "window" once the window shows, as it does once edualcd is reached
/// (`components::Window`), or to the start page's problem once one says why pairing failed.
const SHOWN: &str = "return await waitFor(() => {
    if (document.querySelector('.layout')) return 'window';
    const problem = document.querySelector('.start-problem');
    return problem && problem.textContent;
}, 120000);";

/// Returns a page script that puts `address` in the start page's field, presses Pair, and
/// waits as [`SHOWN`] does.
fn pair(address: &str) -> String {
    let quoted = serde_json::Value::String(address.to_owned()).to_string();
    format!(
        "const field = await waitFor(() => document.getElementById('start-address'), 120000);
        const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set;
        setter.call(field, {quoted});
        field.dispatchEvent(new Event('input', {{ bubbles: true }}));
        const pair = await waitFor(() => [...document.querySelectorAll('button')]
            .find((button) => button.textContent.trim() === 'Pair' && !button.disabled), 10000);
        pair.click();
        {SHOWN}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_port_is_read_from_the_address() {
        assert_eq!(
            port_of("https://127.0.0.1:47880/#join=00&fingerprint=11"),
            Some(47880)
        );
        assert_eq!(port_of("https://[::1]:7878/#join=00"), Some(7878));
        assert_eq!(port_of("https://localhost/#join=00"), None);
    }
}
