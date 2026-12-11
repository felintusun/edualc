//! edualcd's command line and what each mode of it runs.

use std::net::{IpAddr, SocketAddr};

use clap::Parser as _;
use edualc_core::ipc;
#[cfg(target_os = "linux")]
use edualc_core::ipc::pairing::BluetoothPairing;
use edualc_core::ipc::pairing::Pairing;
use edualc_host::net::{self, state::Listening, state::State};

/// Where windows are to reach edualcd unless told otherwise: this machine alone.
const DEFAULT_LISTEN: &str = "127.0.0.1:7878";

/// The command line: the daemon, its network side, or the address to pair a window with.
#[derive(Debug, clap::Parser)]
#[command(
    name = "edualcd",
    version,
    about = "edualc's daemon: runs Claude Code for edualc's windows, and serves its page",
    after_help = AFTER_HELP
)]
struct Args {
    /// Also serve windows that aren't on this machine (a page, an app) and the page itself at
    /// this address, over TLS, once they show the token. Without it, only windows on this
    /// machine are served, by the Unix socket, and edualcd ends a few seconds after the last of
    /// them and its sessions.
    #[arg(long, value_name = "ADDRESS")]
    listen: Option<SocketAddr>,
    /// The name windows reach edualcd by, in the address it prints: the listening address, or
    /// this machine's name if it listens on all.
    #[arg(long, value_name = "HOST")]
    name: Option<String>,
    /// Print the address a window pairs with, which holds the token, and end: that of the
    /// edualcd that serves the network (its --listen and --name), unless given here.
    #[arg(long, conflicts_with = "demo")]
    pair: bool,
    /// Also serve windows over Bluetooth Classic RFCOMM, over TLS with the same pinned
    /// certificate and token. Combine with `--pair` to print the `bt://` pairing address.
    #[cfg(target_os = "linux")]
    #[arg(long, conflicts_with = "demo")]
    bluetooth: bool,
    /// Serve the demo instead, over plain HTTP (at --listen's address): Claude Code played by a
    /// script, on a demo project, for anyone (no token); nothing runs and nothing on the disk is
    /// read.
    #[arg(long)]
    demo: bool,
}

const AFTER_HELP: &str = "edualcd makes its certificate and its token on its first start and \
keeps them in $XDG_STATE_HOME/edualcd (~/.local/state/edualcd); remove that folder to make them \
anew, or write a token of your own to its file `token`. The token is taken from there alone: not \
on the command line, which every user of the machine can read, nor from the environment, which \
every program edualcd runs inherits.";

pub fn main() -> std::process::ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "edualc=info,edualc_host=info,edualc_core=info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    // An ACP session's adapter, which the daemon starts in place of claude, and the messaging
    // tool it gives the agent (see `acp`).
    match std::env::args().nth(1).as_deref() {
        Some(edualc_host::ADAPTER_FLAG) => return edualc_host::run_adapter(),
        Some(edualc_host::TOOL_FLAG) => return edualc_host::run_tool(),
        Some(_) | None => {}
    }
    if let Some(job) = std::env::args()
        .nth(1)
        .and_then(|argument| argument.parse::<edualc_core::decode::Job>().ok())
    {
        return edualc_core::decode::run(job);
    }
    let Args {
        listen,
        name,
        pair,
        #[cfg(target_os = "linux")]
        bluetooth,
        demo,
    } = Args::parse();
    #[cfg(not(target_os = "linux"))]
    let bluetooth = false;
    if demo {
        return serve_demo(listen.unwrap_or_else(default_listen));
    }
    if listen.is_none() && !pair && !bluetooth {
        return edualc_host::run(edualc_host::Options::default());
    }
    let listen_addr = match (listen, pair, bluetooth) {
        (Some(listen), _, _) => Some((listen, name)),
        // Where the edualcd serving the network listens, which a service's --listen may have
        // moved from the default.
        (None, true, false) => match Listening::kept() {
            Ok(Some(kept)) => Some((kept.address, name.or(kept.name))),
            Ok(None) => Some((default_listen(), name)),
            Err(error) => {
                eprintln!("edualcd: {error}");
                return std::process::ExitCode::FAILURE;
            }
        },
        (None, _, true) => None,
        (None, false, false) => Some((default_listen(), name)),
    };
    match configure(listen_addr, pair, bluetooth) {
        Ok(Some(options)) => edualc_host::run(options),
        Ok(None) => std::process::ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("edualcd: {message}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn default_listen() -> SocketAddr {
    DEFAULT_LISTEN
        .parse()
        .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 7878)))
}

/// Readies the daemon's network and/or Bluetooth sides, or for `--pair` prints the address and
/// returns nothing to run.
fn configure(
    listen: Option<(SocketAddr, Option<String>)>,
    pair: bool,
    bluetooth: bool,
) -> Result<Option<edualc_host::Options>, String> {
    let cert_names = match &listen {
        Some((addr, name)) => certificate_names(addr.ip(), name.clone()),
        None => certificate_names(IpAddr::from([127, 0, 0, 1]), None),
    };
    let state = State::load(&cert_names).map_err(|error| error.to_string())?;
    let fingerprint = state.fingerprint();
    let token = state.token.clone();

    #[cfg(target_os = "linux")]
    let bt_pairing = if bluetooth {
        let address = bluetooth_address()?;
        Some(BluetoothPairing {
            address,
            fingerprint,
            token: token.clone(),
        })
    } else {
        None
    };

    let net_pairing = listen.as_ref().map(|(addr, name)| Pairing {
        host: name.clone().unwrap_or_else(|| host_of(addr.ip())),
        port: addr.port(),
        fingerprint,
        token: token.clone(),
    });

    if pair {
        if let Some(pairing) = &net_pairing {
            println!("{}", pairing.url());
        }
        #[cfg(target_os = "linux")]
        if let Some(pairing) = &bt_pairing {
            println!("{}", pairing.url());
        }
        return Ok(None);
    }

    let mut options = edualc_host::Options::default();

    if let (Some((addr, name)), Some(pairing)) = (listen, net_pairing) {
        page_files()?;
        Listening {
            address: addr,
            name,
        }
        .keep()
        .map_err(|error| error.to_string())?;
        let tls = ipc::tls::server(state.certificate.clone(), state.key.clone())
            .map_err(|error| format!("its certificate doesn't serve: {error}"))?;
        tell_address(&pairing);
        options.network = Some(net::Config {
            listen: addr,
            tls,
            fingerprint,
            token: token.clone(),
            page: Some(dioxus::server::router(crate::web::App)),
        });
    }

    #[cfg(target_os = "linux")]
    if let Some(pairing) = bt_pairing {
        let tls = ipc::tls::server(state.certificate, state.key)
            .map_err(|error| format!("its certificate doesn't serve: {error}"))?;
        tell_bluetooth(&pairing);
        options.bluetooth = Some(net::BluetoothConfig {
            tls,
            fingerprint,
            token,
        });
    }

    Ok(Some(options))
}

#[cfg(target_os = "linux")]
fn bluetooth_address() -> Result<edualc_core::ipc::pairing::BluetoothAddress, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("no runtime: {error}"))?;
    runtime
        .block_on(net::bluetooth::local_address())
        .map_err(|error| error.to_string())
}

#[cfg(target_os = "linux")]
fn tell_bluetooth(pairing: &BluetoothPairing) {
    use std::io::IsTerminal as _;
    if std::io::stderr().is_terminal() {
        eprintln!(
            "edualcd: pair a window over Bluetooth with: {}",
            pairing.url()
        );
    } else {
        eprintln!(
            "edualcd: listening over Bluetooth at {}, certificate {}; `edualcd --pair --bluetooth` \
             prints the address windows pair with",
            pairing.address, pairing.fingerprint
        );
    }
}

/// Returns the host windows are told to reach edualcd at: the address it listens at, or this
/// machine's name where it listens on all.
fn host_of(ip: IpAddr) -> String {
    if ip.is_unspecified() {
        machine_name().unwrap_or_else(|| "localhost".to_owned())
    } else {
        ip.to_string()
    }
}

#[cfg(target_os = "linux")]
fn machine_name() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
}

#[cfg(target_os = "macos")]
fn machine_name() -> Option<String> {
    std::env::var("HOSTNAME")
        .ok()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
}

/// Returns this machine's name, as Windows sets it for every process.
#[cfg(windows)]
fn machine_name() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .ok()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
}

/// Returns what a certificate made now names: this machine by its names and loopback
/// addresses, and the address and name it is reached by.
fn certificate_names(ip: IpAddr, name: Option<String>) -> Vec<String> {
    let mut names: Vec<String> = ["localhost", "127.0.0.1", "::1"]
        .into_iter()
        .map(str::to_owned)
        .chain(machine_name())
        .chain((!ip.is_unspecified()).then(|| ip.to_string()))
        .chain(name)
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Says where edualcd is. The address with its token only to a terminal: a service's log is
/// read by more than its user.
fn tell_address(pairing: &Pairing) {
    use std::io::IsTerminal as _;
    if std::io::stderr().is_terminal() {
        eprintln!(
            "edualcd: pair a window or open a page with: {}",
            pairing.url()
        );
    } else {
        eprintln!(
            "edualcd: listening at https://{}/, certificate {}; `edualcd --pair` prints the \
             address windows pair with",
            pairing.authority(),
            pairing.fingerprint
        );
    }
}

/// Checks the folder the page's files are served from: `DIOXUS_PUBLIC_PATH`'s, else `public`
/// beside this program, where `dx bundle` puts it. Dioxus panics if it isn't there.
fn page_files() -> Result<(), String> {
    let folder = std::env::var_os("DIOXUS_PUBLIC_PATH")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::current_exe()
                .ok()?
                .parent()
                .map(|beside| beside.join("public"))
        })
        .unwrap_or_default();
    if folder.is_dir() {
        Ok(())
    } else {
        Err(format!(
            "the page's files aren't in {}: set DIOXUS_PUBLIC_PATH to their folder (the user \
             service does)",
            folder.display()
        ))
    }
}

/// Serves the demo over plain HTTP, as it runs nothing and holds no secret.
fn serve_demo(listen: SocketAddr) -> std::process::ExitCode {
    if let Err(message) = page_files() {
        eprintln!("edualcd: {message}");
        return std::process::ExitCode::FAILURE;
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("edualcd: no runtime: {error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    eprintln!("edualcd: edualc's demo is at http://{listen}/");
    let served = runtime.block_on(async move {
        let (lines, mut taken) = tokio::sync::mpsc::channel(8);
        tokio::spawn(async move {
            while let Some(line) = taken.recv().await {
                tokio::spawn(edualc_host::demo::run(line));
            }
        });
        let app =
            dioxus::server::router(crate::web::App).merge(net::router(net::Access::demo(lines)));
        net::serve_plain(listen, app).await
    });
    match served {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("edualcd: couldn't serve the demo: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
