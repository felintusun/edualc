//! The line to the edualcd that runs on this machine, by its socket, for `edualcd --pair` and
//! `edualcd tui`.

use std::net::IpAddr;

use edualc_core::ipc::pairing::{Endpoint, Invitation};
use edualc_core::ipc::{
    self, ActId, Answer, Channel, Deframer, FromDaemon, LocalAct, LocalRead, PROTOCOL, Read,
    ShortCode, ToDaemon,
};
use edualc_host::net::{
    self,
    state::{Listening, State},
};

/// Why edualcd wasn't reached or didn't answer.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    // Linux and Windows serve over Bluetooth; only Linux has edualcd's systemd user service.
    #[cfg_attr(
        target_os = "linux",
        error(
            "no edualcd runs here: start it with --listen or --bluetooth (systemctl --user start \
             edualcd): {0}"
        )
    )]
    #[cfg_attr(
        windows,
        error("no edualcd runs here: start it with --listen or --bluetooth: {0}")
    )]
    #[cfg_attr(
        not(any(target_os = "linux", windows)),
        error("no edualcd runs here: start it with --listen: {0}")
    )]
    NotRunning(#[source] ipc::Error),
    #[error("the line to edualcd broke: {0}")]
    Line(#[source] ipc::Error),
    #[cfg_attr(
        target_os = "linux",
        error(
            "the edualcd that runs is another version: restart it (systemctl --user restart \
             edualcd)"
        )
    )]
    #[cfg_attr(
        not(target_os = "linux"),
        error("the edualcd that runs is another version: restart it")
    )]
    Version,
    #[error("edualcd answered another question than the one asked")]
    Misanswered,
    #[error(transparent)]
    Refused(#[from] ipc::DevicesRefused),
    #[error(transparent)]
    State(#[from] net::state::Error),
    #[cfg(any(target_os = "linux", windows))]
    #[error(transparent)]
    Bluetooth(#[from] net::bluetooth::Error),
}

/// A line to the edualcd that runs, greeted.
pub struct Local {
    channel: Channel,
    deframer: Deframer<FromDaemon>,
    last: ActId,
}

impl Local {
    /// Reaches the edualcd that runs and greets it.
    ///
    /// # Errors
    ///
    /// Fails if none runs, the line breaks, or it speaks another version.
    pub fn reach() -> Result<Self, Error> {
        let folder = ipc::Folder::open().map_err(Error::NotRunning)?;
        let mut channel = Channel::connect(&folder).map_err(Error::NotRunning)?;
        channel
            .send(&ToDaemon::Hello { protocol: PROTOCOL })
            .map_err(Error::Line)?;
        let mut deframer = Deframer::default();
        match channel.recv(&mut deframer) {
            Ok(FromDaemon::Hello { protocol, .. }) if protocol == PROTOCOL => Ok(Self {
                channel,
                deframer,
                last: ActId::default(),
            }),
            // Another version's hello may not read as this one's.
            Ok(_) | Err(ipc::Error::Unreadable(_)) => Err(Error::Version),
            Err(error) => Err(Error::Line(error)),
        }
    }

    /// Asks edualcd to read `read`, and returns its answer.
    ///
    /// # Errors
    ///
    /// Fails if the line breaks.
    pub fn read(&mut self, read: Read) -> Result<Answer, Error> {
        self.answer(|request| ToDaemon::Read { request, read })
    }

    /// Asks edualcd to read what only a window on its machine may, and returns its answer.
    ///
    /// # Errors
    ///
    /// Fails if the line breaks.
    pub fn read_here(&mut self, read: LocalRead) -> Result<Answer, Error> {
        self.answer(|request| ToDaemon::Local(ipc::Local::Read { request, read }))
    }

    fn answer(&mut self, asked: impl FnOnce(ActId) -> ToDaemon) -> Result<Answer, Error> {
        let request = self.next();
        self.channel.send(&asked(request)).map_err(Error::Line)?;
        loop {
            if let FromDaemon::Answer {
                request: answered,
                answer,
            } = self.receive()?
                && answered == request
            {
                return Ok(answer);
            }
        }
    }

    /// Asks edualcd for a join code.
    ///
    /// # Errors
    ///
    /// Fails if the line breaks, or edualcd refuses: it lets no device join.
    pub fn invite(&mut self) -> Result<ipc::Invited, Error> {
        let request = self.next();
        self.channel
            .send(&ToDaemon::Local(ipc::Local::Act {
                request,
                act: LocalAct::Invite,
            }))
            .map_err(Error::Line)?;
        loop {
            if let FromDaemon::Invited {
                request: answered,
                result,
            } = self.receive()?
                && answered == request
            {
                return Ok(result?);
            }
        }
    }

    fn next(&mut self) -> ActId {
        self.last = self.last.next();
        self.last
    }

    fn receive(&mut self) -> Result<FromDaemon, Error> {
        self.channel.recv(&mut self.deframer).map_err(Error::Line)
    }
}

/// Returns what the edualcd that runs serves besides its own machine's windows.
///
/// # Errors
///
/// Fails if the line breaks.
pub fn serving(local: &mut Local) -> Result<ipc::Serving, Error> {
    let Answer::Serving(serving) = local.read(ipc::Read::Serving)? else {
        return Err(Error::Misanswered);
    };
    Ok(serving)
}

/// What a device joins edualcd with: an address for each way edualcd serves, each holding the
/// join code, and the short code to type with any of their places; either code is taken once.
#[derive(Debug)]
pub struct Invitations {
    pub addresses: Vec<Invitation>,
    pub short: ShortCode,
    pub until: std::time::SystemTime,
}

/// Asks edualcd for a join code, and returns the addresses that hold it, one for each way it
/// serves, with the short code and when they expire. A network address names edualcd by
/// `name`, else by the name it was started with, else by the address it listens at.
/// Everything else the addresses hold is read first: a code is asked for only once they can be
/// made.
///
/// # Errors
///
/// Fails if edualcd isn't reached, serves neither the network nor Bluetooth or refuses, its
/// certificate isn't read, or Bluetooth has no adapter.
pub fn invitations(local: &mut Local, name: Option<String>) -> Result<Invitations, Error> {
    let served = serving(local)?;
    let network = match served.network {
        Some(address) => {
            let kept = Listening::kept()?
                .filter(|kept| kept.address == address)
                .and_then(|kept| kept.name);
            Some((address, name.or(kept)))
        }
        None => None,
    };
    let mut endpoints = Vec::new();
    if let Some((address, name)) = &network {
        endpoints.push(Endpoint::Network {
            host: name.clone().unwrap_or_else(|| host_of(address.ip())),
            port: address.port(),
        });
    }
    #[cfg(any(target_os = "linux", windows))]
    if served.bluetooth {
        endpoints.push(Endpoint::Bluetooth(bluetooth_address()?));
    }
    if endpoints.is_empty() {
        return Err(ipc::DevicesRefused::NotServing.into());
    }
    let cert_names = match network {
        Some((address, name)) => certificate_names(address.ip(), name),
        None => certificate_names(IpAddr::from([127, 0, 0, 1]), None),
    };
    let fingerprint = State::load(&cert_names)?.fingerprint();
    let ipc::Invited { code, short, until } = local.invite()?;
    let addresses = endpoints
        .into_iter()
        .map(|endpoint| Invitation {
            endpoint,
            fingerprint,
            code: code.clone(),
        })
        .collect();
    Ok(Invitations {
        addresses,
        short,
        until,
    })
}

/// Returns the address of this machine's Bluetooth adapter.
///
/// # Errors
///
/// On Linux, fails if BlueZ isn't reached or its first adapter is missing or powered off. On
/// Windows, fails if there is no default adapter, it has no Bluetooth Classic, its radio is off,
/// or Windows' Bluetooth service can't be asked. [`net::bluetooth::Error`] says which.
#[cfg(any(target_os = "linux", windows))]
pub fn bluetooth_address()
-> Result<edualc_core::ipc::pairing::BluetoothAddress, net::bluetooth::Error> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(net::bluetooth::Error::Runtime)?;
    runtime.block_on(net::bluetooth::local_address())
}

/// Returns the host windows are told to reach edualcd at: the address it listens at, or this
/// machine's name where it listens on all.
pub fn host_of(ip: IpAddr) -> String {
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
pub fn certificate_names(ip: IpAddr, name: Option<String>) -> Vec<String> {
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
