//! edualcd's command line and what each mode of it runs.

use std::net::{IpAddr, SocketAddr};

use clap::Parser as _;
use edualc_core::ipc;
use edualc_core::ipc::pairing::{self, Endpoint, Invitation, Place};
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
    /// this address, over TLS, once they joined. Without it, only windows on this machine are
    /// served, by the Unix socket, and edualcd ends a few seconds after the last of them and its
    /// sessions.
    #[arg(long, value_name = "ADDRESS")]
    listen: Option<SocketAddr>,
    /// The name windows reach edualcd by, in the address it prints: the listening address, or
    /// this machine's name if it listens on all.
    #[arg(long, value_name = "HOST")]
    name: Option<String>,
    /// Ask the edualcd that runs for a join code, print the address a window pairs with, which
    /// holds it, and end: at the edualcd's --listen and --name, unless given here. The code is
    /// good for one window, within minutes.
    #[arg(long, conflicts_with = "demo")]
    pair: bool,
    /// Also serve windows over Bluetooth Classic RFCOMM, over TLS with the same pinned
    /// certificate. With `--pair`, print the `bt://` address to pair over Bluetooth.
    #[cfg(target_os = "linux")]
    #[arg(long, conflicts_with = "demo")]
    bluetooth: bool,
    /// Serve the demo instead, over plain HTTP (at --listen's address): Claude Code played by a
    /// script, on a demo project, for anyone (no token); nothing runs and nothing on the disk is
    /// read.
    #[arg(long)]
    demo: bool,
}

const AFTER_HELP: &str = "edualcd makes its certificate on its first start and keeps it in \
$XDG_STATE_HOME/edualcd (~/.local/state/edualcd), with the devices that joined it, each with a \
token of its own. A device joins with the join code in the address `edualcd --pair` prints, once; \
forget it in the Settings of edualc's window on this machine. Remove the folder to make the \
certificate anew: every device pairs again then.";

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
    if pair {
        return match invitations(listen, name, bluetooth) {
            Ok((invitations, until)) => {
                for invitation in invitations {
                    println!("{}", invitation.url());
                }
                let minutes = until
                    .duration_since(std::time::SystemTime::now())
                    .unwrap_or_default()
                    .as_secs()
                    .div_ceil(60);
                eprintln!("edualcd: the address pairs one window, within {minutes} minutes");
                std::process::ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("edualcd: {error}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    if listen.is_none() && !bluetooth {
        return edualc_host::run(edualc_host::Options::default());
    }
    match configure(listen.map(|listen| (listen, name)), bluetooth) {
        Ok(options) => edualc_host::run(options),
        Err(message) => {
            eprintln!("edualcd: {message}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// Why `edualcd --pair` printed no address.
#[derive(Debug, thiserror::Error)]
enum NotInvited {
    #[error(
        "no edualcd runs here to make a join code: start it with --listen or --bluetooth \
         (systemctl --user start edualcd), then pair: {0}"
    )]
    NotRunning(#[source] ipc::Error),
    #[error("the line to edualcd broke: {0}")]
    Line(#[source] ipc::Error),
    #[error(
        "the edualcd that runs is another version: restart it (systemctl --user restart edualcd)"
    )]
    Version,
    #[error(transparent)]
    Refused(#[from] ipc::DevicesRefused),
    #[error(transparent)]
    State(#[from] net::state::Error),
    #[cfg(target_os = "linux")]
    #[error(transparent)]
    Bluetooth(#[from] net::bluetooth::Error),
}

/// Asks the edualcd that runs for a join code, and returns the addresses that hold it: at the
/// network address `listen` (where edualcd listens, unless given), and over Bluetooth if asked;
/// with when the code expires.
fn invitations(
    listen: Option<SocketAddr>,
    name: Option<String>,
    bluetooth: bool,
) -> Result<(Vec<Invitation>, std::time::SystemTime), NotInvited> {
    let ipc::Invited { code, until } = invite()?;
    let network = match (listen, bluetooth) {
        (Some(listen), _) => Some((listen, name)),
        (None, true) => None,
        // Where the edualcd serving the network listens, which a service's --listen may have
        // moved from the default.
        (None, false) => Some(match Listening::kept()? {
            Some(kept) => (kept.address, name.or(kept.name)),
            None => (default_listen(), name),
        }),
    };
    let cert_names = match &network {
        Some((addr, name)) => certificate_names(addr.ip(), name.clone()),
        None => certificate_names(IpAddr::from([127, 0, 0, 1]), None),
    };
    let fingerprint = State::load(&cert_names)?.fingerprint();
    let mut invitations = Vec::new();
    if let Some((addr, name)) = network {
        invitations.push(Invitation {
            endpoint: Endpoint::Network {
                host: name.unwrap_or_else(|| host_of(addr.ip())),
                port: addr.port(),
            },
            fingerprint,
            code: code.clone(),
        });
    }
    #[cfg(target_os = "linux")]
    if bluetooth {
        invitations.push(Invitation {
            endpoint: Endpoint::Bluetooth(bluetooth_address()?),
            fingerprint,
            code,
        });
    }
    Ok((invitations, until))
}

/// Asks the edualcd that runs, over its socket, for a join code.
fn invite() -> Result<ipc::Invited, NotInvited> {
    use edualc_core::ipc::{Act, ActId, Channel, Deframer, FromDaemon, PROTOCOL, ToDaemon};
    let folder = ipc::Folder::open().map_err(NotInvited::NotRunning)?;
    let mut channel = Channel::connect(&folder).map_err(NotInvited::NotRunning)?;
    channel
        .send(&ToDaemon::Hello { protocol: PROTOCOL })
        .map_err(NotInvited::Line)?;
    let mut deframer = Deframer::default();
    match channel.recv(&mut deframer) {
        Ok(FromDaemon::Hello { protocol, .. }) if protocol == PROTOCOL => {}
        // Another version's hello may not read as this one's.
        Ok(_) | Err(ipc::Error::Unreadable(_)) => return Err(NotInvited::Version),
        Err(error) => return Err(NotInvited::Line(error)),
    }
    let request = ActId::default();
    channel
        .send(&ToDaemon::Act {
            request,
            act: Act::Invite,
        })
        .map_err(NotInvited::Line)?;
    loop {
        if let FromDaemon::Invited {
            request: answered,
            result,
        } = channel.recv(&mut deframer).map_err(NotInvited::Line)?
            && answered == request
        {
            return Ok(result?);
        }
    }
}

fn default_listen() -> SocketAddr {
    DEFAULT_LISTEN
        .parse()
        .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 7878)))
}

/// Readies the daemon's network and Bluetooth sides, as asked.
fn configure(
    listen: Option<(SocketAddr, Option<String>)>,
    bluetooth: bool,
) -> Result<edualc_host::Options, String> {
    let cert_names = match &listen {
        Some((addr, name)) => certificate_names(addr.ip(), name.clone()),
        None => certificate_names(IpAddr::from([127, 0, 0, 1]), None),
    };
    let state = State::load(&cert_names).map_err(|error| error.to_string())?;
    let fingerprint = state.fingerprint();
    let mut options = edualc_host::Options::default();

    if let Some((addr, name)) = listen {
        page_files()?;
        let host = name.clone().unwrap_or_else(|| host_of(addr.ip()));
        Listening {
            address: addr,
            name,
        }
        .keep()
        .map_err(|error| error.to_string())?;
        let tls = ipc::tls::server(state.certificate.clone(), state.key.clone())
            .map_err(|error| format!("its certificate doesn't serve: {error}"))?;
        let place = Place::Network {
            host,
            port: addr.port(),
        };
        eprintln!(
            "edualcd: listening at https://{}/, certificate {fingerprint}; `edualcd --pair` \
             prints an address to pair a window with",
            place.authority(),
        );
        options.network = Some(net::Config {
            listen: addr,
            tls,
            fingerprint,
            page: Some(dioxus::server::router(crate::web::App)),
        });
    }

    #[cfg(target_os = "linux")]
    if bluetooth {
        let address = bluetooth_address().map_err(|error| error.to_string())?;
        let tls = ipc::tls::server(state.certificate, state.key)
            .map_err(|error| format!("its certificate doesn't serve: {error}"))?;
        eprintln!(
            "edualcd: listening over Bluetooth at {address}, certificate {fingerprint}; \
             `edualcd --pair --bluetooth` prints an address to pair a window with"
        );
        options.bluetooth = Some(net::BluetoothConfig { tls, fingerprint });
    }
    #[cfg(not(target_os = "linux"))]
    let _: bool = bluetooth;

    Ok(options)
}

#[cfg(target_os = "linux")]
fn bluetooth_address() -> Result<pairing::BluetoothAddress, net::bluetooth::Error> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(net::bluetooth::Error::Runtime)?;
    runtime.block_on(net::bluetooth::local_address())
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
