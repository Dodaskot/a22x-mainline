//! Data SIM and NetworkManager policy. The owner supplies observations and
//! executes a returned intent at most once. This crate does no I/O.
#![forbid(unsafe_code)]
#[cfg(test)]
extern crate self as a22x_network_core;
pub use a22x_telephony::{
    backend::Outcome,
    subscription::{Binding, Slot},
    Error,
};

mod data;
pub mod dds;
pub mod nm;
mod preparation;
mod primary;
mod recovery;
pub mod serving;
mod settings;
mod snapshot;
pub use data::*;
pub use preparation::*;
pub use primary::*;
pub use recovery::*;
pub use settings::*;
pub use snapshot::FinalRead;

pub const IFACE: &str = "a22x0";
pub const PORTS: [&str; 2] = ["a22x-sim1", "a22x-sim2"];
/// Public names of the two MM devices. These are never SIM identifiers.
pub const DEVICE_IDS: [&str; 2] = ["a22x-modem", "a22x-slot2"];

/// MM's SimIdentifier of each slot. The modem gives no card number, so this
/// names the slot. GNOME Settings writes it into every connection it makes
/// (`gsm.sim-id`) and shows only the connections which carry it.
pub const SIM_IDS: [&str; 2] = ["a22x-slot1", "a22x-slot2"];

/// The slot of a mobile connection. Its SIM or device name has to name one,
/// and every other name which is present has to agree. A port alone, an
/// unknown name or no name at all binds it to neither SIM.
pub fn profile_slot(device_id: &str, interface_name: &str, sim_id: &str) -> Option<Slot> {
    if device_id.is_empty() && sim_id.is_empty() {
        return None;
    }
    let agrees = |found: &str, own: &str| found.is_empty() || found == own;
    Slot::ALL.into_iter().find(|&slot| {
        let i = slot as usize;
        agrees(device_id, DEVICE_IDS[i])
            && agrees(interface_name, PORTS[i])
            && agrees(sim_id, SIM_IDS[i])
    })
}

pub const MODEMS: [&str; 2] = [
    "/org/freedesktop/ModemManager1/Modem/0",
    "/org/freedesktop/ModemManager1/Modem/1",
];

const SEC: u64 = 1_000_000_000;
pub const CALL_BUDGET_NS: u64 = 700_000_000;
pub const READ_BUDGET_NS: u64 = 5 * SEC;

fn need(ok: bool) -> Result<(), Error> {
    ok.then_some(()).ok_or(Error::Protocol)
}

fn within(start: u64, now: u64, budget: u64) -> Result<(), Error> {
    match now.checked_sub(start) {
        Some(delta) if delta < budget => Ok(()),
        Some(_) => Err(Error::Timeout),
        None => Err(Error::Stale),
    }
}
