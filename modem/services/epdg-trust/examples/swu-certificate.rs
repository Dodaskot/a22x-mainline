// SPDX-License-Identifier: GPL-2.0-or-later
//! swu-certificate INTERFACE ADDRESS HOME NAME ISSUERS.pem...: SA_INIT and one
//! IKE_AUTH to an ePDG over exactly this interface. HOME is MCC and MNC, NAME
//! the host name behind ADDRESS. It names only the home network, uses no SIM
//! and stops after the certificate. The operator sees the public address of
//! the caller. Certified means that chain, validity, name and signature are
//! right.
use a22x_epdg_trust::Store;
use a22x_ims_access::{
    swu::{Basis, Disclosure, End, Path, Settings, Versions, GROUPS},
    EquipmentError, Fault, Modem, Query, RadioGeneration, Receipt, Reply, Sensitive, Uplink,
    Urandom,
};
use std::{
    num::NonZeroU32,
    process::ExitCode,
    rc::Rc,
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
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [interface, address, home, name, issuers @ ..] = &words[..] else {
        return Err("usage: swu-certificate INTERFACE ADDRESS HOME NAME ISSUERS.pem...".into());
    };
    let gateway = address.parse().map_err(|_| "no IP address")?;
    let index = std::fs::read_to_string(format!("/sys/class/net/{interface}/ifindex"))
        .ok()
        .and_then(|s| s.trim().parse::<NonZeroU32>().ok())
        .ok_or("no such interface")?;
    let issuers: Vec<_> = issuers.iter().map(std::path::Path::new).collect();
    let trust = Store::open(&issuers).map_err(|e| format!("issuers: {e}"))?;
    println!("{} issuers", trust.len());
    let settings = Settings {
        home: home.clone(),
        apn: "ims".into(),
        opaque: false,
        proxies: None,
        groups: GROUPS.into(),
        versions: Versions::default(),
        gateway,
        name: name.clone(),
        disclosure: Disclosure::AfterCertificate,
        trust: Rc::new(trust),
        basis: Basis::Certificate,
    };
    let start = Instant::now();
    let now = || start.elapsed().as_nanos() as u64 + 1;
    let outer = Uplink::open(index, gateway).map_err(|e| e.to_string())?;
    let entropy = Urandom::open().map_err(|e| e.to_string())?;
    let mut path = Path::inspect(settings, Box::new(outer), Box::new(entropy), now())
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
        Ok(End::Certified) => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(text) => {
            eprintln!("{text}");
            ExitCode::from(2)
        }
    }
}
