//! The Machines page: paired wartends this window reaches, pairing with another, and (on
//! wartend's own machine) the devices paired with it and "Pair a device".

use std::time::Duration;

use web_time::SystemTime;

use super::{Acting, App, Event, Location, Reached, Reading, Redraw};
use crate::ipc::{self, ActFailure, LocalAct, LocalRead, Read};
use crate::present::model::{FoundBluetoothRow, InviteAddressRow, MachineRow};
use crate::present::{Command, Frontend, Image, Seat};
use crate::repeat::Repeat;

/// How often an active pairing invitation updates its countdown.
const INVITE_TICK: Duration = Duration::from_secs(1);
/// Refresh paired devices every N seconds while waiting for a device to join.
const INVITE_POLL_EVERY: u8 = 3;

/// One paired wartend listed in `pairings.json`, ready for the Machines page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedMachine {
    pub name: String,
    pub detail: String,
}

/// One OS-paired Bluetooth machine advertising wartend's RFCOMM service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundBluetooth {
    pub name: String,
    pub address: String,
}

/// One resolved join address for an active invitation ("Network" or "Bluetooth").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAddress {
    pub kind: String,
    pub address: String,
}

#[derive(Debug)]
struct ActiveInvite {
    short: ipc::ShortCode,
    until: SystemTime,
    baseline_device: ipc::DeviceId,
    ticks: u8,
}

/// State owned by `App` for the Machines page and active device invitations.
#[derive(Debug)]
pub(super) struct MachinesState {
    devices: Vec<ipc::DeviceId>,
    serving: Option<ipc::Serving>,
    invite_after_serving: bool,
    active_invite: Option<ActiveInvite>,
    invite_timer: Repeat,
    paired: Vec<PairedMachine>,
    local_name: String,
    can_switch: bool,
}

impl MachinesState {
    pub(super) fn new(local_name: String, can_switch: bool) -> Self {
        Self {
            devices: Vec::new(),
            serving: None,
            invite_after_serving: false,
            active_invite: None,
            invite_timer: Repeat::default(),
            paired: Vec::new(),
            local_name,
            can_switch,
        }
    }

    /// Stops any active invitation timer when leaving the Machines page.
    pub(super) fn leave_page(&mut self) {
        self.invite_timer.stop();
    }

    fn highest_device(&self) -> ipc::DeviceId {
        self.devices
            .iter()
            .copied()
            .max()
            .unwrap_or_else(ipc::DeviceId::default)
    }
}

impl<F: Frontend> App<F> {
    /// Initializes static capabilities on the Machines presenter global.
    pub(super) fn init_machines_view(&mut self) {
        let is_local = matches!(self.reached, Reached::ThisMachine(_));
        let bluetooth_supported = bluetooth_supported();
        let can_open_bluetooth_settings = cfg!(windows);
        let local_name = self.machines.local_name.clone();
        let can_switch = self.machines.can_switch;
        let view = self.view.machines_mut();
        view.local_name = local_name;
        view.can_switch = can_switch;
        view.is_local = is_local;
        view.bluetooth_supported = bluetooth_supported;
        view.can_open_bluetooth_settings = can_open_bluetooth_settings;
        self.render_machine_rows();
    }

    /// Opens the Machines page, loading paired wartends, Bluetooth peers, and (locally) paired
    /// devices.
    pub(super) fn open_machines(&mut self) {
        if matches!(&self.location, Location::Session(_)) {
            self.leave();
            self.column.watch = None;
            self.column.chat.clear();
            self.reset_session(None, None, self.default_backend);
        }
        self.view.clear_selection();
        self.location = Location::Machines;
        self.sync_stt_project_topic();
        self.refresh_machines();
        self.redraw = Redraw::everything();
        self.view.focus_page();
    }

    /// Refreshes paired wartends, Bluetooth discovery, and (on wartend's own machine) paired
    /// devices and serving state.
    pub(super) fn refresh_machines(&mut self) {
        self.view.machines_mut().note.clear();
        self.view.machines_mut().pair_error.clear();
        if self.machines.can_switch {
            self.view.seat(Seat::LoadMachines);
            if bluetooth_supported() {
                self.scan_bluetooth();
            }
        }
        if matches!(self.reached, Reached::ThisMachine(_)) {
            self.load_devices();
            self.read(Read::Serving, Reading::Serving);
        }
    }

    /// Asks wartend again, so that a device paired or connected since shows.
    pub(super) fn load_devices(&mut self) {
        self.view.set_devices_loading();
        self.read_here(LocalRead::Devices, Reading::Devices);
    }

    pub(super) fn devices_read(&mut self, devices: &Result<Vec<ipc::Device>, ipc::DevicesRefused>) {
        if let Ok(list) = devices {
            if let Some(active) = &self.machines.active_invite
                && let Some(joined) = list
                    .iter()
                    .find(|device| device.id > active.baseline_device)
            {
                let name = joined.name.to_string();
                self.clear_invite();
                self.view.machines_mut().invite_joined = format!("Paired with {name}.");
            }
            self.machines.devices = list.iter().map(|device| device.id).collect();
        } else {
            self.machines.devices = Vec::new();
        }
        self.view.set_devices(devices.as_deref());
    }

    /// Shows why wartend didn't list its devices to this window.
    pub(super) fn devices_refused(&mut self, why: ipc::Refused) {
        self.machines.devices = Vec::new();
        self.view.set_devices(Err(&why));
    }

    /// Has wartend forget the device shown at `index`: its open lines are cut, and its token
    /// opens none again.
    pub(super) fn forget_device(&mut self, index: usize) {
        let Some(&device) = self.machines.devices.get(index) else {
            return;
        };
        self.ask_daemon_here(LocalAct::ForgetDevice(device), Acting::ForgetDevice);
    }

    pub(super) fn device_forgotten(&mut self, result: Result<(), ActFailure>) {
        match result {
            Ok(()) => self.load_devices(),
            Err(failure) => self.view.set_devices_note(&failure),
        }
    }

    /// Switches this window in-place to a paired remote wartend.
    pub(super) fn connect_machine(&mut self, name: String) {
        if !self.machines.can_switch {
            return;
        }
        let view = self.view.machines_mut();
        view.busy = true;
        view.note.clear();
        self.view.command(Command::SwitchServer(name));
    }

    /// Switches this window in-place to this machine's local wartend.
    pub(super) fn connect_local_machine(&mut self) {
        if !self.machines.can_switch {
            return;
        }
        let view = self.view.machines_mut();
        view.busy = true;
        view.note.clear();
        self.view.command(Command::SwitchLocal);
    }

    pub(super) fn switch_failed(&mut self, error: String) {
        let view = self.view.machines_mut();
        view.busy = false;
        view.note = error;
    }

    pub(super) fn rename_machine(&mut self, from: String, to: String) {
        if !self.machines.can_switch {
            return;
        }
        self.view.machines_mut().note.clear();
        self.view.seat(Seat::RenameMachine { from, to });
    }

    pub(super) fn forget_machine(&mut self, name: String) {
        if !self.machines.can_switch {
            return;
        }
        self.view.machines_mut().note.clear();
        self.view.seat(Seat::ForgetMachine(name));
    }

    pub(super) fn machines_loaded(&mut self, loaded: Result<Vec<PairedMachine>, String>) {
        match loaded {
            Ok(paired) => {
                self.machines.paired = paired;
                self.render_machine_rows();
            }
            Err(error) => self.view.machines_mut().note = error,
        }
    }

    pub(super) fn machine_renamed(&mut self, from: &str, to: &str) {
        if let Reached::Paired(current) = &mut self.reached
            && current.0 == from
        {
            *current = super::MachineName::from(to.to_owned());
            self.view.set_machine(to);
        }
    }

    pub(super) fn machine_note(&mut self, note: String) {
        self.view.machines_mut().note = note;
    }

    pub(super) fn scan_bluetooth(&mut self) {
        if !self.machines.can_switch || !bluetooth_supported() {
            return;
        }
        let view = self.view.machines_mut();
        view.scanning_bluetooth = true;
        view.bluetooth_note.clear();
        self.view.seat(Seat::ScanBluetooth);
    }

    pub(super) fn bluetooth_scanned(&mut self, result: Result<Vec<FoundBluetooth>, String>) {
        let view = self.view.machines_mut();
        view.scanning_bluetooth = false;
        match result {
            Ok(found) => {
                view.bluetooth_note.clear();
                view.found_bluetooth = found
                    .into_iter()
                    .map(|device| FoundBluetoothRow {
                        name: device.name,
                        address: device.address,
                    })
                    .collect();
            }
            Err(error) => {
                view.found_bluetooth.clear();
                view.bluetooth_note = error;
            }
        }
    }

    pub(super) fn open_bluetooth_settings(&mut self) {
        self.view.seat(Seat::OpenBluetoothSettings);
    }

    pub(super) fn pair_machine(&mut self, target: String, code: String, name: String) {
        if !self.machines.can_switch {
            return;
        }
        let view = self.view.machines_mut();
        view.busy = true;
        view.pair_error.clear();
        self.view.seat(Seat::PairMachine { target, code, name });
    }

    pub(super) fn machine_paired(&mut self, result: Result<String, String>) {
        match result {
            Ok(name) => {
                self.view.seat(Seat::LoadMachines);
                self.view.command(Command::SwitchServer(name));
            }
            Err(error) => {
                let view = self.view.machines_mut();
                view.busy = false;
                view.pair_error = error;
            }
        }
    }

    /// Asks wartend for a pairing code after confirming it is serving over network or Bluetooth.
    pub(super) fn request_invite(&mut self) {
        if !matches!(self.reached, Reached::ThisMachine(_)) {
            return;
        }
        let view = self.view.machines_mut();
        view.inviting = true;
        view.invite_note.clear();
        view.invite_joined.clear();
        self.machines.invite_after_serving = true;
        self.read(Read::Serving, Reading::Serving);
    }

    pub(super) fn serving_read(&mut self, served: ipc::Serving) {
        self.machines.serving = Some(served);
        if !self.machines.invite_after_serving {
            return;
        }
        self.machines.invite_after_serving = false;
        if served.network.is_none() && !served.bluetooth {
            let view = self.view.machines_mut();
            view.inviting = false;
            view.invite_note = "wartend serves neither the network nor Bluetooth. Start it with \
                                wartend --listen or wartend --bluetooth."
                .to_owned();
            return;
        }
        self.ask_daemon_here(LocalAct::Invite, Acting::Invite);
    }

    pub(super) fn invited(&mut self, result: Result<ipc::Invited, ipc::DevicesRefused>) {
        self.view.machines_mut().inviting = false;
        match result {
            Ok(invited) => {
                let short_text = invited.short.to_string();
                let countdown = format_countdown(invited.until, SystemTime::now());
                let baseline_device = self.machines.highest_device();
                self.machines.active_invite = Some(ActiveInvite {
                    short: invited.short.clone(),
                    until: invited.until,
                    baseline_device,
                    ticks: 0,
                });
                let view = self.view.machines_mut();
                view.invite_short = short_text;
                view.invite_countdown = countdown;
                view.invite_addresses.clear();
                view.invite_qr = Image::None;
                view.invite_note.clear();
                view.invite_joined.clear();
                self.machines
                    .invite_timer
                    .start(INVITE_TICK, self.events.clone(), || Event::InviteTick);
                let served = self.machines.serving.unwrap_or_default();
                self.view.seat(Seat::ResolveInvite { served, invited });
            }
            Err(ipc::DevicesRefused::Blocked { until }) => {
                self.clear_invite();
                let until_text = clock_hm(until);
                self.view.machines_mut().invite_note =
                    format!("Pairing is paused until {until_text}, after 3 wrong codes in a row.");
            }
            Err(refused) => {
                self.clear_invite();
                self.view.machines_mut().invite_note = refused.to_string();
            }
        }
    }

    pub(super) fn invite_resolved(
        &mut self,
        invited: &ipc::Invited,
        addresses: Result<Vec<ResolvedAddress>, String>,
    ) {
        let Some(active) = &self.machines.active_invite else {
            return;
        };
        if active.short != invited.short {
            return;
        }
        match addresses {
            Ok(addresses) => {
                let primary_url = addresses
                    .iter()
                    .find(|entry| entry.kind == "Network")
                    .or_else(|| addresses.first())
                    .map(|entry| entry.address.as_str());
                let qr = primary_url
                    .and_then(crate::qr::encode)
                    .map_or(Image::None, Image::Pixels);
                let view = self.view.machines_mut();
                view.invite_addresses = addresses
                    .into_iter()
                    .map(|entry| InviteAddressRow {
                        kind: entry.kind,
                        address: entry.address,
                    })
                    .collect();
                view.invite_qr = qr;
            }
            Err(error) => {
                self.view.machines_mut().invite_note = error;
            }
        }
    }

    pub(super) fn invite_tick(&mut self) {
        let Some(active) = self.machines.active_invite.as_mut() else {
            self.machines.invite_timer.stop();
            return;
        };
        let now = SystemTime::now();
        if now >= active.until {
            self.clear_invite();
            self.view.machines_mut().invite_note =
                "Code expired. Press Pair a device for a new one.".to_owned();
            return;
        }
        let countdown = format_countdown(active.until, now);
        active.ticks = active.ticks.wrapping_add(1);
        let should_poll = active.ticks.is_multiple_of(INVITE_POLL_EVERY);
        self.view.machines_mut().invite_countdown = countdown;
        if should_poll && matches!(self.location, Location::Machines) {
            self.read_here(LocalRead::Devices, Reading::Devices);
        }
    }

    pub(super) fn clear_invite(&mut self) {
        self.machines.active_invite = None;
        self.machines.invite_timer.stop();
        let view = self.view.machines_mut();
        view.inviting = false;
        view.invite_short.clear();
        view.invite_countdown.clear();
        view.invite_addresses.clear();
        view.invite_qr = Image::None;
        view.invite_note.clear();
        view.invite_joined.clear();
    }

    pub(super) fn copy_address(&mut self, address: String) {
        self.view.command(Command::Copy(address));
    }

    fn render_machine_rows(&mut self) {
        let local_current = matches!(self.reached, Reached::ThisMachine(_));
        let paired_current = match &self.reached {
            Reached::ThisMachine(_) => None,
            Reached::Paired(name) => Some(name.0.as_str()),
        };
        let local_label = if self.machines.local_name.is_empty() {
            "This machine".to_owned()
        } else {
            format!("This machine ({})", self.machines.local_name)
        };
        let mut rows = Vec::with_capacity(1 + self.machines.paired.len());
        rows.push(MachineRow {
            name: local_label,
            detail: "Local wartend".to_owned(),
            is_local: true,
            current: local_current,
        });
        for machine in &self.machines.paired {
            let current = paired_current == Some(machine.name.as_str());
            rows.push(MachineRow {
                name: machine.name.clone(),
                detail: machine.detail.clone(),
                is_local: false,
                current,
            });
        }
        self.view.machines_mut().servers = rows;
    }
}

fn bluetooth_supported() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::ipc::bluetooth::supported()
    }
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
}

fn format_countdown(until: SystemTime, now: SystemTime) -> String {
    let remaining = until.duration_since(now).unwrap_or_default().as_secs();
    let minutes = remaining / 60;
    let seconds = remaining % 60;
    format!("Good for {minutes}:{seconds:02}. Taken once.")
}

fn clock_hm(when: SystemTime) -> String {
    let Ok(duration) = when.duration_since(SystemTime::UNIX_EPOCH) else {
        return "soon".to_owned();
    };
    let Ok(seconds) = i64::try_from(duration.as_secs()) else {
        return "soon".to_owned();
    };
    let Ok(ts) = jiff::Timestamp::from_second(seconds) else {
        return "soon".to_owned();
    };
    crate::present::clock(ts)
}
