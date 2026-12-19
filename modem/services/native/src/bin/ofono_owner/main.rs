//! One explicitly selected oFono owner over an existing MM authority.
//! No activation, hardware operations, private control methods or retries.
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
mod service;
use authority::EXT;
const READ_ONLY: bool = false;
include!("../ofono_bridge/runtime.rs");

fn run(argv: &[String]) -> Result<()> {
    if argv == ["--version"] {
        println!("a22x-ofono-owner 0.1.7");
        return Ok(());
    }
    if argv.first().is_some_and(|s| s != "--bus-socket") {
        return service::run(argv);
    }
    let [key, socket, selector, owner, process, pid, client, uid] = argv else {
        return Err(Fail::Usage);
    };
    if key != "--bus-socket"
        || socket == service::SYSTEM
        || selector != "--mm-owner"
        || process != "--mm-pid"
        || client != "--client-uid"
    {
        return Err(Fail::Usage);
    }
    let peer = Peer::new(MM, owner, pid).map_err(|_| Fail::Usage)?;
    let client = uid
        .parse::<u32>()
        .ok()
        .filter(|n| *n != u32::MAX && uid == &n.to_string())
        .ok_or(Fail::Usage)?;
    let (connection, local) = authority::connect(socket)?;
    start(connection, peer, gate::Policy::new(local, client))
}

fn main() -> Result<()> {
    let argv: Result<Vec<String>> = std::env::args_os()
        .skip(1)
        .take(10)
        .map(|arg| arg.into_string().map_err(|_| Fail::Usage))
        .collect();
    run(&argv?)
}
