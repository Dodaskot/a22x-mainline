//! Experimental active oFono frontend. Only an explicitly consenting
//! synthetic provider on a private test socket is eligible. No system
//! endpoint, modem file paths, service management, or submission retries.
#![forbid(unsafe_code)]
// This synthetic authority deliberately uses the 31 s replay policy.
#[cfg(test)]
macro_rules! owner_deadlines {
    ($item:item) => {};
}
#[path = "../shared/contract.rs"]
mod contract;
#[path = "../ofono/model.rs"]
mod model;
#[path = "../shared/ownership.rs"]
mod ownership;
#[path = "../shared/pinned.rs"]
mod pinned;
mod provider;
mod sms;
mod ussd;
mod voice;

#[path = "fixture.rs"]
mod gate;
const EXT: &str = "org.a22x.Telephony1";
include!("runtime.rs");

fn run(argv: &[String]) -> Result<()> {
    let [key, socket, selector, owner, process, pid, contract] = argv else {
        return Err(Fail::Usage);
    };
    if key != "--private-socket"
        || selector != "--mm-owner"
        || process != "--mm-pid"
        || contract != "--fixture-v1"
    {
        return Err(Fail::Usage);
    }
    let peer = Peer::new(MM, owner, pid).map_err(|_| Fail::Usage)?;
    let address = ownership::private_address(socket).map_err(|_| Fail::Usage)?;
    let bus = Connection::new_address(&address).map_err(|_| Fail::Bus)?;
    start(bus, peer, gate::Policy)
}
fn main() -> Result<()> {
    let args: Result<Vec<String>> = std::env::args_os()
        .skip(1)
        .take(8)
        .map(|arg| arg.into_string().map_err(|_| Fail::Usage))
        .collect();
    run(&args?)
}
