//! Time-limited ownership rehearsal. This target contains no mutating MM path.
// Only sha_armv8 allows itself CPU instructions behind their feature check.
#![deny(unsafe_code)]
#[cfg(test)]
include!("deadline_policy.rs");
#[path = "../shared/contract.rs"]
mod contract;
#[path = "../shared/drop_in.rs"]
mod drop_in;
#[path = "../ofono/model.rs"]
mod model;
#[path = "activation.rs"]
mod ownership;
#[path = "../shared/pinned.rs"]
mod pinned;
#[path = "../ofono_bridge/provider.rs"]
mod provider;
#[path = "../ofono_bridge/sms.rs"]
mod sms;
#[path = "../shared/ownership.rs"]
mod strict;
#[path = "../ofono_bridge/ussd.rs"]
mod ussd;
#[path = "../ofono_bridge/voice.rs"]
mod voice;

#[path = "../shared/authority.rs"]
mod authority;
mod gate;
#[path = "../shared/inspection.rs"]
mod inspection;
// Only the read-only preflight is reachable in this target.
#[allow(dead_code)]
mod service;
use authority::EXT;
const READ_ONLY: bool = true;
include!("../ofono_bridge/runtime.rs");

fn number(field: &str) -> Result<u32> {
    field
        .parse::<u32>()
        .ok()
        .filter(|n| *n != u32::MAX && field == n.to_string())
        .ok_or(Fail::Usage)
}

fn run(argv: &[String]) -> Result<()> {
    let [key, socket, selector, owner, process, pid, client, uid, mode, seconds] = argv else {
        return Err(Fail::Usage);
    };
    if key != "--bus-socket"
        || selector != "--mm-owner"
        || process != "--mm-pid"
        || client != "--client-uid"
        || mode != "--publish-seconds"
    {
        return Err(Fail::Usage);
    }
    let duration = number(seconds)?;
    if !(1..=60).contains(&duration) {
        return Err(Fail::Usage);
    }
    let peer = Peer::new(MM, owner, pid).map_err(|_| Fail::Usage)?;
    let client = number(uid)?;
    let (connection, local) = authority::connect(socket)?;
    ownership::bind(socket, local)?;
    let selection = service::quiet(&connection, local, owner, number(pid)?, client)?;
    start(
        connection,
        peer,
        gate::Policy::trial(
            local,
            client,
            selection,
            Duration::from_secs(u64::from(duration)),
        ),
    )?;
    println!("RELEASED");
    Ok(())
}

fn main() -> Result<()> {
    let argv: Result<Vec<String>> = std::env::args_os()
        .skip(1)
        .take(11)
        .map(|arg| arg.into_string().map_err(|_| Fail::Usage))
        .collect();
    run(&argv?)
}
