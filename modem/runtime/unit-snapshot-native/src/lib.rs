// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only evidence for the R1 admission library.
//!
//! A snapshot has no authority to launch a service. Supply every returned
//! view to the same R1Host together with independent launcher and ready pins.
//! Capturing on a shared channel leaves all signal handling to its owner.
#![deny(unsafe_op_in_unsafe_fn)]

mod bus;
mod files;
mod units;

use a22x_admission_native::{Manager, R1Adapter, Result, Store};
use bus::Bus;
use dbus::channel::Channel;
use files::{Files, Hashes};
use units::Services;

const MM: &str = "a22x-modemd.service";
const OFONO: &str = "a22x-ofono.service";
const STORE: &str = "a22x-sms-store.service";
const DROP_IN: &str = "/run/systemd/system/a22x-modemd.service.d/00-a22x-boot-layout.conf";
const WRITER_PATH: &str = "/run/a22x/libexec/a22x-sms-writer";

fn ensure(condition: bool, error: &'static str) -> Result<()> {
    if condition { Ok(()) } else { Err(error) }
}

pub struct Snapshot {
    services: Services,
    hashes: Hashes,
}

impl Snapshot {
    /// Open a new private connection to the fixed system socket. No default
    /// address lookup, command execution or fallback to a user bus.
    pub fn capture() -> Result<Self> {
        let channel = Channel::open_private("unix:path=/run/dbus/system_bus_socket")
            .map_err(|_| "unit-bus-open")?;
        let bus = Bus::new(&channel);
        bus.hello()?;
        Self::collect(&bus, Files::system()?)
    }

    /// The caller has already registered this private system-bus connection.
    /// No Hello, pop_message or dispatch of the caller's signal queue.
    pub fn capture_on(channel: &Channel) -> Result<Self> {
        Self::collect(&Bus::new(channel), Files::system()?)
    }

    fn collect(bus: &Bus<'_>, files: Files) -> Result<Self> {
        let observed = Self::sample(bus, files)?;
        Ok(observed)
    }

    fn sample(bus: &Bus<'_>, mut files: Files) -> Result<Self> {
        let peer = bus.peer()?;
        let services = Services::read(bus, &peer)?;
        let hashes = files.measure()?;
        for path in services.shared() {
            files.shared(path)?;
        }
        ensure(
            Services::read(bus, &peer)? == services && bus.peer()? == peer,
            "unit-sample-changed",
        )?;
        files.recheck()?;
        Ok(Self { services, hashes })
    }

    pub fn manager(&self) -> Manager<'_> {
        let m = &self.services.mm;
        let h = &self.hashes;
        Manager {
            unit: m.unit(),
            kind: &m.kind,
            bus_name: &m.bus_name,
            restart: &m.restart,
            exec_start: &m.exec_start,
            unit_hash: &h.mm,
            drop_in_hash: &h.drop_in,
            dispatch_hash: &h.launcher,
            generation_hash: &h.generation,
            policy_hash: &h.policy.installed,
            boot_policy_hash: &h.policy.boot,
            installed_policy_count: h.policy.count,
        }
    }

    pub fn adapter(&self) -> R1Adapter<'_> {
        let a = &self.services.ofono;
        R1Adapter {
            unit: a.unit(),
            kind: &a.kind,
            bus_name: &a.bus_name,
            restart: &a.restart,
            unit_hash: &self.hashes.ofono,
            ready_hash: &self.hashes.ready,
            start: a.start.argv,
            post: a.post.argv,
        }
    }

    pub fn store(&self) -> Store<'_> {
        let s = &self.services;
        Store {
            unit: s.store.unit(),
            sub_state: &s.sub_state,
            unit_hash: &self.hashes.store,
            writer_hash: &self.hashes.writer,
            job: (s.job.0, &s.job.1),
            waiting_start: s.waiting_start,
            condition_result: Some(s.condition_result),
            conditions: &s.conditions,
        }
    }

    pub fn condition(&self) -> &[&[&str]] {
        self.services.mm.condition.argv
    }

    pub fn prevent_exit(&self) -> &[u32] {
        &self.services.mm.prevent
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[allow(dead_code)]
#[path = "../../admission-native/tests/support/mod.rs"]
mod reference;
