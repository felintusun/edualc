//! Desktop operations for the Machines page: reading and updating `pairings.json`, Bluetooth
//! discovery, pairing with another wartend, opening Windows' Bluetooth settings, and resolving
//! this machine's join addresses for "Pair a device".

use std::net::IpAddr;

use async_channel::Sender;
use warte_core::app::{Event, FoundBluetooth, PairedMachine, ResolvedAddress};
use warte_core::ipc::pairing::{Address, Endpoint, Invitation, Place, Server};
use warte_core::ipc::servers::Servers;
use warte_core::ipc::{DeviceName, Invited, Serving, ShortCode};
use warte_host::net::state::{Listening, State};

use crate::start::servers_path;

/// Reads paired wartends from `pairings.json` and sends them as [`Event::MachinesLoaded`].
pub(super) fn load_machines(events: &Sender<Event>) {
    let loaded = read_paired_machines();
    if events.send_blocking(Event::MachinesLoaded(loaded)).is_err() {
        tracing::debug!("the window's events ended before machines loaded");
    }
}

/// Renames a paired wartend in `pairings.json`, sending the updated list and rename notice.
pub(super) fn rename_machine(from: &str, to: &str, events: &Sender<Event>) {
    let result = (|| -> Result<(String, Vec<PairedMachine>), String> {
        let path = servers_path()?;
        let mut servers = Servers::load(&path).map_err(|error| error.to_string())?;
        let renamed = servers
            .rename(from, to)
            .map_err(|error| error.to_string())?;
        servers.save(&path).map_err(|error| error.to_string())?;
        Ok((renamed, summarize(&servers)))
    })();
    match result {
        Ok((renamed, list)) => {
            if events
                .send_blocking(Event::MachineRenamed {
                    from: from.to_owned(),
                    to: renamed,
                })
                .is_err()
                || events
                    .send_blocking(Event::MachinesLoaded(Ok(list)))
                    .is_err()
            {
                tracing::debug!("the window's events ended before machine rename");
            }
        }
        Err(error) => {
            if events.send_blocking(Event::MachineNote(error)).is_err() {
                tracing::debug!("the window's events ended before machine rename error");
            }
        }
    }
}

/// Removes a paired wartend from `pairings.json`, sending the updated list.
pub(super) fn forget_machine(name: &str, events: &Sender<Event>) {
    let result = (|| -> Result<Vec<PairedMachine>, String> {
        let path = servers_path()?;
        let mut servers = Servers::load(&path).map_err(|error| error.to_string())?;
        servers.forget(name);
        servers.save(&path).map_err(|error| error.to_string())?;
        Ok(summarize(&servers))
    })();
    if events.send_blocking(Event::MachinesLoaded(result)).is_err() {
        tracing::debug!("the window's events ended before machine forget");
    }
}

/// Scans OS-paired Bluetooth machines advertising wartend's RFCOMM service on a dedicated thread.
pub(super) fn scan_bluetooth(events: Sender<Event>) {
    std::thread::spawn(move || {
        let scanned = warte_core::line::discover_bluetooth()
            .map(|devices| {
                devices
                    .into_iter()
                    .map(|device| FoundBluetooth {
                        name: device.name,
                        address: format!("bt://{}", device.address),
                    })
                    .collect()
            })
            .map_err(|error| error.to_string());
        if events
            .send_blocking(Event::BluetoothScanned(scanned))
            .is_err()
        {
            tracing::debug!("the window's events ended before Bluetooth scan finished");
        }
    });
}

/// Opens Windows' Bluetooth settings page (`ms-settings:bluetooth`).
pub(super) fn open_bluetooth_settings() -> Result<(), String> {
    #[cfg(windows)]
    {
        webbrowser::open("ms-settings:bluetooth").map_err(|error| error.to_string())
    }
    #[cfg(not(windows))]
    {
        Ok(())
    }
}

/// Pairs with another wartend on a dedicated thread, saves it to `pairings.json`, and replies with
/// the paired name (or why pairing failed).
pub(super) fn pair_machine(target: String, code: String, name: String, events: Sender<Event>) {
    std::thread::spawn(move || {
        let paired = do_pair(&target, &code, &name);
        if events.send_blocking(Event::MachinePaired(paired)).is_err() {
            tracing::debug!("the window's events ended before pairing finished");
        }
    });
}

/// Resolves this machine's network and Bluetooth join addresses for `invited` on a dedicated
/// thread.
pub(super) fn resolve_invite(served: Serving, invited: Invited, events: Sender<Event>) {
    std::thread::spawn(move || {
        let addresses = build_invite_addresses(served, &invited);
        if events
            .send_blocking(Event::InviteResolved { invited, addresses })
            .is_err()
        {
            tracing::debug!("the window's events ended before invite addresses resolved");
        }
    });
}

fn do_pair(target: &str, code: &str, custom_name: &str) -> Result<String, String> {
    let target = target.trim();
    let code = code.trim();
    if target.is_empty() {
        return Err("Enter an address or pick a machine found over Bluetooth.".to_owned());
    }
    let server = if code.is_empty() {
        match Address::parse(target).map_err(|error| error.to_string())? {
            Address::Demo(demo) => Server::Demo(demo),
            Address::Invitation(invitation) => {
                warte_core::line::join(invitation).map_err(|error| error.to_string())?
            }
        }
    } else {
        let endpoint = Endpoint::parse(target).map_err(|error| error.to_string())?;
        let short = code
            .parse::<ShortCode>()
            .map_err(|error| error.to_string())?;
        warte_core::line::pair(endpoint, &short).map_err(|error| error.to_string())?
    };

    let path = servers_path()?;
    let mut servers = Servers::load(&path).map_err(|error| error.to_string())?;
    let trimmed_name = custom_name.trim();
    let chosen_name = if !trimmed_name.is_empty() && !trimmed_name.chars().any(char::is_control) {
        trimmed_name.to_owned()
    } else {
        servers.name_for(&server.place())
    };
    servers
        .pair(chosen_name.clone(), server)
        .map_err(|error| error.to_string())?;
    servers.record_reached(&chosen_name);
    servers.save(&path).map_err(|error| error.to_string())?;
    Ok(chosen_name)
}

fn read_paired_machines() -> Result<Vec<PairedMachine>, String> {
    let path = servers_path()?;
    let servers = Servers::load(&path).map_err(|error| error.to_string())?;
    Ok(summarize(&servers))
}

fn summarize(servers: &Servers) -> Vec<PairedMachine> {
    servers
        .paired()
        .map(|(name, server)| {
            let where_part = match server.place() {
                Place::Bluetooth(address) => format!("Bluetooth ({address})"),
                Place::Network { host, port } => format!("{host}:{port}"),
                Place::Demo { host, port } => format!("{host}:{port} (demo)"),
            };
            let detail = match servers.last_reached(name) {
                Some(when) => {
                    let age = warte_core::sessions::age(Some(when));
                    if age == "now" {
                        format!("{where_part} · last reached just now")
                    } else {
                        format!("{where_part} · last reached {age} ago")
                    }
                }
                None => where_part,
            };
            PairedMachine {
                name: name.clone(),
                detail,
            }
        })
        .collect()
}

fn build_invite_addresses(
    served: Serving,
    invited: &Invited,
) -> Result<Vec<ResolvedAddress>, String> {
    let network = match served.network {
        Some(address) => {
            let kept = Listening::kept()
                .map_err(|error| error.to_string())?
                .filter(|kept| kept.address == address)
                .and_then(|kept| kept.name);
            Some((address, kept))
        }
        None => None,
    };
    let mut endpoints = Vec::new();
    if let Some((address, name)) = &network {
        endpoints.push((
            "Network",
            Endpoint::Network {
                host: name.clone().unwrap_or_else(|| host_of(address.ip())),
                port: address.port(),
            },
        ));
    }
    #[cfg(any(target_os = "linux", windows))]
    if served.bluetooth {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?;
        let address = runtime
            .block_on(warte_host::net::bluetooth::local_address())
            .map_err(|error| error.to_string())?;
        endpoints.push(("Bluetooth", Endpoint::Bluetooth(address)));
    }
    let cert_names = match network {
        Some((address, name)) => certificate_names(address.ip(), name),
        None => certificate_names(IpAddr::from([127, 0, 0, 1]), None),
    };
    let fingerprint = State::load(&cert_names)
        .map_err(|error| error.to_string())?
        .fingerprint();
    Ok(endpoints
        .into_iter()
        .map(|(kind, endpoint)| {
            let invitation = Invitation {
                endpoint,
                fingerprint,
                code: invited.code.clone(),
            };
            ResolvedAddress {
                kind: kind.to_owned(),
                address: invitation.url(),
            }
        })
        .collect())
}

fn host_of(ip: IpAddr) -> String {
    if ip.is_unspecified() {
        DeviceName::of_this_machine()
            .map_or_else(|| "localhost".to_owned(), |name| name.to_string())
    } else {
        ip.to_string()
    }
}

fn certificate_names(ip: IpAddr, name: Option<String>) -> Vec<String> {
    let mut names: Vec<String> = ["localhost", "127.0.0.1", "::1"]
        .into_iter()
        .map(str::to_owned)
        .chain(DeviceName::of_this_machine().map(|host| host.to_string()))
        .chain((!ip.is_unspecified()).then(|| ip.to_string()))
        .chain(name)
        .collect();
    names.sort();
    names.dedup();
    names
}
