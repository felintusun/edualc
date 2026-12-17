//! wartend's command line and what each mode of it runs.

use std::net::{IpAddr, SocketAddr};

use clap::Parser as _;
use warte_core::ipc;
use warte_core::ipc::pairing::Place;
use warte_host::net::{self, state::Listening, state::State};

use crate::local::{self, Local, certificate_names, host_of};

/// Where windows are to reach wartend unless told otherwise: this machine alone.
const DEFAULT_LISTEN: &str = "127.0.0.1:7878";

/// The command line: the daemon, its network side, the address to pair a window with, or the
/// view of the wartend that runs.
#[derive(Debug, clap::Parser)]
#[command(
    name = "wartend",
    version,
    about = "Warte's daemon: runs Claude Code for Warte's windows, and serves its page",
    after_help = AFTER_HELP,
    args_conflicts_with_subcommands = true
)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    /// Also serve windows that aren't on this machine (a page, an app) and the page itself at
    /// this address, over TLS, once they joined. Without it, only windows on this machine are
    /// served, by its socket (a named pipe on Windows), and wartend ends a few seconds after the
    /// last of them and its sessions.
    #[arg(long, value_name = "ADDRESS")]
    listen: Option<SocketAddr>,
    /// The name windows reach wartend by, in the address it prints: the listening address, or
    /// this machine's name if it listens on all. With `--pair`, in place of the wartend's.
    #[arg(long, value_name = "HOST")]
    name: Option<String>,
    /// Ask the wartend that runs for a join code, print an address a window pairs with for each
    /// way it serves (`https://` over the network, `bt://` over Bluetooth), which holds the code,
    /// and end. The code is good for one window, within minutes.
    #[arg(long, conflicts_with_all = ["demo", "listen"])]
    pair: bool,
    /// Also serve windows over Bluetooth Classic RFCOMM, over TLS with the same pinned
    /// certificate.
    #[cfg(any(target_os = "linux", windows))]
    #[arg(long, conflicts_with_all = ["demo", "pair"])]
    bluetooth: bool,
    /// Serve the demo instead, over plain HTTP (at --listen's address): Claude Code played by a
    /// script, on a demo project, for anyone (no token); nothing runs and nothing on the disk is
    /// read.
    #[arg(long)]
    demo: bool,
}

#[derive(Debug, clap::Subcommand)]
enum Command {
    /// Show in this terminal what the wartend that runs serves, the devices that joined it, and
    /// an address to pair one more with. It changes nothing but the join codes it asks for.
    #[command(visible_alias = "rat")]
    Tui,
}

const AFTER_HELP: &str = "wartend makes its certificate on its first start and keeps it in \
$XDG_STATE_HOME/wartend (~/.local/state/wartend), with the devices that joined it, each with a \
token of its own. A device joins with the join code in the address `wartend --pair` prints, once; \
forget it in the Settings of Warte's window on this machine. Remove the folder to make the \
certificate anew: every device pairs again then.";

pub fn main() -> std::process::ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warten=info,warte_host=info,warte_core=info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    // An ACP session's adapter, which the daemon starts in place of claude, and the messaging
    // tool it gives the agent (see `acp`).
    match std::env::args().nth(1).as_deref() {
        Some(warte_host::ADAPTER_FLAG) => return warte_host::run_adapter(),
        Some(warte_host::TOOL_FLAG) => return warte_host::run_tool(),
        Some(_) | None => {}
    }
    if let Some(job) = std::env::args()
        .nth(1)
        .and_then(|argument| argument.parse::<warte_core::decode::Job>().ok())
    {
        return warte_core::decode::run(job);
    }
    let Args {
        command,
        listen,
        name,
        pair,
        #[cfg(any(target_os = "linux", windows))]
        bluetooth,
        demo,
    } = Args::parse();
    #[cfg(not(any(target_os = "linux", windows)))]
    let bluetooth = false;
    if let Some(Command::Tui) = command {
        return crate::tui::run();
    }
    if demo {
        return serve_demo(listen.unwrap_or_else(default_listen));
    }
    if pair {
        return match Local::reach().and_then(|mut local| local::invitations(&mut local, name)) {
            Ok(local::Invitations {
                addresses,
                short,
                until,
            }) => {
                for invitation in &addresses {
                    println!("{}", invitation.url());
                }
                eprintln!("wartend: or, on the other machine:");
                for invitation in &addresses {
                    eprintln!("  warten --pair {} {short}", invitation.endpoint);
                }
                let minutes = until
                    .duration_since(std::time::SystemTime::now())
                    .unwrap_or_default()
                    .as_secs()
                    .div_ceil(60);
                eprintln!("wartend: either pairs one window, within {minutes} minutes");
                std::process::ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("wartend: {error}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    if listen.is_none() && !bluetooth {
        return warte_host::run(warte_host::Options::default());
    }
    match configure(listen.map(|listen| (listen, name)), bluetooth) {
        Ok(options) => warte_host::run(options),
        Err(message) => {
            eprintln!("wartend: {message}");
            std::process::ExitCode::FAILURE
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
) -> Result<warte_host::Options, String> {
    let cert_names = match &listen {
        Some((addr, name)) => certificate_names(addr.ip(), name.clone()),
        None => certificate_names(IpAddr::from([127, 0, 0, 1]), None),
    };
    let state = State::load(&cert_names).map_err(|error| error.to_string())?;
    let fingerprint = state.fingerprint();
    let mut options = warte_host::Options::default();

    if let Some((addr, name)) = listen {
        page_files()?;
        let host = name.clone().unwrap_or_else(|| host_of(addr.ip()));
        Listening {
            address: addr,
            name,
        }
        .keep()
        .map_err(|error| error.to_string())?;
        let tls = ipc::tls::server(&state.certificate, &state.key)
            .map_err(|error| format!("its certificate doesn't serve: {error}"))?;
        let place = Place::Network {
            host,
            port: addr.port(),
        };
        eprintln!(
            "wartend: listening at https://{}/, certificate {fingerprint}; `wartend --pair` \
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

    #[cfg(any(target_os = "linux", windows))]
    if bluetooth {
        let address = local::bluetooth_address().map_err(|error| error.to_string())?;
        let tls = ipc::tls::server(&state.certificate, &state.key)
            .map_err(|error| format!("its certificate doesn't serve: {error}"))?;
        eprintln!(
            "wartend: listening over Bluetooth at {address}, certificate {fingerprint}; \
             `wartend --pair` prints an address to pair a window with"
        );
        options.bluetooth = Some(net::BluetoothConfig { tls, fingerprint });
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    let _: bool = bluetooth;

    Ok(options)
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
        eprintln!("wartend: {message}");
        return std::process::ExitCode::FAILURE;
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("wartend: no runtime: {error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    eprintln!("wartend: Warte's demo is at http://{listen}/");
    let served = runtime.block_on(async move {
        let (lines, mut taken) = tokio::sync::mpsc::channel(8);
        tokio::spawn(async move {
            while let Some(line) = taken.recv().await {
                tokio::spawn(warte_host::demo::run(line));
            }
        });
        let app =
            dioxus::server::router(crate::web::App).merge(net::router(net::Access::demo(lines)));
        net::serve_plain(listen, app).await
    });
    match served {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("wartend: couldn't serve the demo: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod manual;
