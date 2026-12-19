//! Single read-only observation of the service contract. No oFono name
//! claim, manager export, control request, transport files or auto-start.
#![deny(unsafe_code)]
#[path = "../shared/authority.rs"]
mod authority;
#[path = "../shared/clock.rs"]
mod clock;
// Only the shared wire constants, typed paths and peer validation are used.
#[allow(dead_code)]
#[path = "../shared/contract.rs"]
mod contract;
#[allow(dead_code)]
#[path = "../shared/ownership.rs"]
mod ownership;
#[path = "../shared/pinned.rs"]
mod pinned;

use authority::*;
use contract::{MM, OFONO};
use ownership::Peer;
use std::time::Instant;

#[derive(Debug)]
enum Fail {
    Usage,
    Owner,
    Bus,
    Read,
    Shape,
    Stale,
}
type Result<T> = std::result::Result<T, Fail>;
#[path = "../shared/inspection.rs"]
mod inspection;
use inspection::{inspect, Evidence};

fn report(data: &Evidence, ofono: bool, activation: bool, started: Instant) {
    let memory = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
    let number = |value: Option<u64>| value.map_or_else(|| "null".to_owned(), |v| v.to_string());
    let metric = |key| {
        number(
            memory
                .lines()
                .find(|line| line.starts_with(key))
                .and_then(|line| line.split_ascii_whitespace().nth(1)?.parse().ok()),
        )
    };
    println!(
        concat!(
            "{{\"contract\":1,\"result\":\"OBSERVED\",\"read_only\":true,\"published\":false,",
            "\"slot_mask\":{},\"voice_mask\":{},\"sms_mask\":{},\"ussd_mask\":{},\"release_mask\":{},",
            "\"voice_work_mask\":{},\"ussd_work_mask\":{},\"sms_work_mask\":{},\"uncertain_mask\":{},",
            "\"unbound_calls\":{},\"pending_children\":{},\"ofono_present\":{},\"activatable\":{},",
            "\"elapsed_us\":{},\"process_cpu_ns\":{},\"rss_kib\":{},\"pss_kib\":{}}}"
        ),
        data.slots, data.voice, data.sms, data.ussd, data.release, data.voice_work,
        data.ussd_work, data.sms_work, data.uncertain, data.unbound_calls, data.pending,
        ofono, activation, started.elapsed().as_micros(), number(clock::process_cpu_ns()),
        metric("Rss:"), metric("Pss:")
    );
}

fn run(argv: &[String]) -> Result<()> {
    let started = Instant::now();
    let [key, socket, selector, owner, process, pid, mode] = argv else {
        return Err(Fail::Usage);
    };
    if key != "--bus-socket"
        || selector != "--mm-owner"
        || process != "--mm-pid"
        || mode != "--observe"
    {
        return Err(Fail::Usage);
    }
    let peer = Peer::new(MM, owner, pid).map_err(|_| Fail::Usage)?;
    let (bus, uid_self) = connect(socket)?;
    peer.verify(&bus).map_err(|_| Fail::Owner)?;
    if uid(&bus, &bus.unique_name())? != uid_self || uid(&bus, peer.owner)? != uid_self {
        return Err(Fail::Owner);
    }
    let daemon = bus.with_proxy(DBUS, DBUS_PATH, WAIT);
    let (active,): (bool,) = daemon
        .method_call(DBUS, "NameHasOwner", (OFONO,))
        .map_err(|_| Fail::Bus)?;
    let (services,): (Vec<String>,) = daemon
        .method_call(DBUS, "ListActivatableNames", ())
        .map_err(|_| Fail::Bus)?;
    let activation = services.iter().any(|name| name == MM || name == OFONO);
    let before = snapshot(&bus, &peer)?;
    let observation = inspect(&bus, &peer, &before.0, &before.1)?;
    if before != snapshot(&bus, &peer)? {
        return Err(Fail::Stale);
    }
    peer.verify(&bus).map_err(|_| Fail::Owner)?;
    report(&observation, active, activation, started);
    Ok(())
}

fn main() -> Result<()> {
    let argv: Result<Vec<String>> = std::env::args_os()
        .skip(1)
        .take(8)
        .map(|arg| arg.into_string().map_err(|_| Fail::Usage))
        .collect();
    run(&argv?)
}
