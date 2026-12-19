// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only preflight for the R1 owner. Only the launching process can
//! perform the subsequent single --prepare or --retire through its verified executable.
#![cfg(target_os = "linux")]
#![deny(unsafe_op_in_unsafe_fn)]
mod account;
mod authority;
mod bus;
mod drop_in;
mod local;

use bus::Bus;
use local::{Platform, System};

type Result<T> = std::result::Result<T, &'static str>;
const OWNER: &str = "/run/a22x-selected/libexec/a22x-ofono/a22x-ofono-owner";
const SOCKET: &str = "/run/dbus/system_bus_socket";
const BAD: &str = "ofono-prepare-unverified";
const CHANGED: &str = "ofono-prepare-changed";
const DENIED: &str = "ofono-client-policy";
const BUSY: &str = "ofono-prepare-busy";
const TIMEOUT: &str = "ofono-prepare-timeout";

fn need(condition: bool, category: &'static str) -> Result<()> {
    condition.then_some(()).ok_or(category)
}

/// A successful observation, not a substitute for the owner's own checks.
/// No Clone or Debug. Consume immediately after the descriptor is verified.
pub struct Plan {
    owner: String,
    pid: u32,
    client: u32,
}
impl Plan {
    pub fn argv(self) -> Vec<String> {
        vec![
            OWNER.into(),
            "--prepare".into(),
            "--bus-socket".into(),
            SOCKET.into(),
            "--mm-owner".into(),
            self.owner,
            "--mm-pid".into(),
            self.pid.to_string(),
            "--client-uid".into(),
            self.client.to_string(),
        ]
    }
}

/// Generate a plan only. No command, registration of well-known names,
/// preparation record, policy write, or process change is performed.
pub fn capture() -> Result<Plan> {
    collect(&System)
}
fn collect<P: Platform>(platform: &P) -> Result<Plan> {
    let local = platform.local()?;
    let mut bus = Bus::open(platform.open()?)?;
    let first = bus.identity()?;
    bus.service(&first)?;
    let pair = bus.wait_for_pair(&first)?;
    bus.idle(&first, &pair)?;
    bus.service(&first)?;
    need(platform.local()? == local, CHANGED)?;
    bus.confirm(&first, &pair)?;
    need(bus.identity()? == first, CHANGED)?;
    bus.finish(&first)?;
    Ok(Plan {
        owner: first.mm,
        pid: first.pid,
        client: local.uid,
    })
}
/// Read-only check for the handoff to the verified .7 owner's --retire.
/// No account selection, marker access, command or retry. The owner must
/// independently match quiet() against its exact active record.
pub fn retirement() -> Result<()> {
    verify_retirement(&System)
}

fn verify_retirement<P: Platform>(platform: &P) -> Result<()> {
    let socket = platform.socket()?;
    let mut bus = Bus::open(platform.open()?)?;
    let id = bus.identity()?;
    bus.verify_stop(&id)?;
    need(platform.socket()? == socket, CHANGED)?;
    need(bus.identity()? == id, CHANGED)?;
    bus.finish(&id)
}
#[cfg(test)]
mod tests;
