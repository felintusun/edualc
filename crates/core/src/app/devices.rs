//! Settings' Devices: the devices paired with edualcd, and forgetting one.

use super::{Acting, App, Reading};
use crate::ipc::{self, ActFailure, LocalAct, LocalRead};
use crate::present::Frontend;

impl<F: Frontend> App<F> {
    /// Asks edualcd again, so that a device paired or connected since shows.
    pub(super) fn load_devices(&mut self) {
        self.view.set_devices_loading();
        self.read_here(LocalRead::Devices, Reading::Devices);
    }

    pub(super) fn devices_read(&mut self, devices: &Result<Vec<ipc::Device>, ipc::DevicesRefused>) {
        self.devices = match devices {
            Ok(devices) => devices.iter().map(|device| device.id).collect(),
            Err(_) => Vec::new(),
        };
        self.view.set_devices(devices.as_deref());
    }

    /// Shows why edualcd didn't list its devices to this window.
    pub(super) fn devices_refused(&mut self, why: ipc::Refused) {
        self.devices = Vec::new();
        self.view.set_devices(Err(&why));
    }

    /// Has edualcd forget the device shown at `index`: its open lines are cut, and its token
    /// opens none again.
    pub(super) fn forget_device(&mut self, index: usize) {
        let Some(&device) = self.devices.get(index) else {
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
}
