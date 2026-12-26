// SPDX-License-Identifier: GPL-2.0-or-later
//! swu-reach INTERFACE ADDRESS: one IKE_SA_INIT to an ePDG over exactly this
//! interface. It uses no SIM, sends no identity, and changes neither routes
//! nor any service. The operator still sees the public address of the caller.
use a22x_ims_access::{
    swu::{End, Path},
    EquipmentError, Fault, Modem, Query, RadioGeneration, Receipt, Reply, Sensitive, Uplink,
    Urandom,
};
use std::{
    num::NonZeroU32,
    process::ExitCode,
    time::{Duration, Instant},
};

/// Every query of a SIM would be a defect here.
struct NoSim;

impl Modem for NoSim {
    fn submit(&mut self, _: &Query<'_>) -> Result<bool, Fault> {
        Err(Fault::Missing)
    }
    fn reply(&mut self, _: Reply) -> Option<Sensitive> {
        None
    }
    fn equipment(&mut self) -> Result<Receipt, Fault> {
        Err(Fault::Missing)
    }
    fn radio(&mut self) -> Result<RadioGeneration, EquipmentError> {
        Err(EquipmentError::Unstable)
    }
}

fn run() -> Result<End, String> {
    let mut words = std::env::args().skip(1);
    let (Some(name), Some(address), None) = (words.next(), words.next(), words.next()) else {
        return Err("usage: swu-reach INTERFACE ADDRESS".into());
    };
    let address = address.parse().map_err(|_| "no IP address")?;
    let index = std::fs::read_to_string(format!("/sys/class/net/{name}/ifindex"))
        .ok()
        .and_then(|s| s.trim().parse::<NonZeroU32>().ok())
        .ok_or("no such interface")?;
    let start = Instant::now();
    let now = || start.elapsed().as_nanos() as u64 + 1;
    let outer = Uplink::open(index, address).map_err(|e| e.to_string())?;
    let entropy = Urandom::open().map_err(|e| e.to_string())?;
    let mut path = Path::reach(address, Box::new(outer), Box::new(entropy), now())
        .map_err(|e| format!("{e:?}"))?;
    loop {
        path.poll(now(), &mut NoSim);
        if let Some(end) = path.ended() {
            println!("{end:?} after {} ms", start.elapsed().as_millis());
            return Ok(end);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(End::Reachable) => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(text) => {
            eprintln!("{text}");
            ExitCode::from(2)
        }
    }
}
