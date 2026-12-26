// SPDX-License-Identifier: GPL-2.0-or-later
//! Host tool: one SWu path over real UDP sockets on the loopback interface,
//! against tests/epdg.py. The SIM is public test set 1 of TS 35.208.
//!
//! usage: swu ANCHORS.pem NAME. With REKEY set, the ePDG and then this side
//! replace every SA. ATONCE sends the identity in the first IKE_AUTH,
//! EAPONLY does not ask for a certificate, OPAQUE names the access point and the P-CSCF as some clients do, GROUP is
//! the only Diffie-Hellman group, and VERSIONS=4 or 6 asks only for this version of IP.
use a22x_epdg_trust::Store;
use a22x_ims_access::{
    lab::Numbers,
    swu::{Basis, Disclosure, Path, Settings, Versions, GROUPS},
    Entropy, EquipmentError, Fault, Linux, Modem, Query, RadioGeneration, Receipt, Reply,
    Sensitive, Uplink, Urandom,
};
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

const RAND: [u8; 16] = 0x23553cbe9637a89d218ae64dae47bf35u128.to_be_bytes();
const AUTN: [u8; 16] = 0x55f328b43577b9b94a9ffac354dfafb3u128.to_be_bytes();
const RES: [u8; 8] = 0xa54211d5e3ba50bfu64.to_be_bytes();
const CK: [u8; 16] = 0xb40ba9a3c58b2a05bbf0d987b21bf8cbu128.to_be_bytes();
const IK: [u8; 16] = 0xf769bcd751044604127672711c6d3441u128.to_be_bytes();

#[derive(Default)]
struct Card([Option<Vec<u8>>; 3]);

impl Modem for Card {
    fn submit(&mut self, query: &Query<'_>) -> Result<bool, Fault> {
        match query {
            Query::Identity => self.0[0] = Some(b"\x0f001010123456789".to_vec()),
            Query::Challenge { rand, autn } => {
                let known = **rand == RAND && **autn == AUTN;
                self.0[2] = Some(if known {
                    [&[2, 0, 8][..], &RES, &[16], &CK, &[16], &IK].concat()
                } else {
                    vec![2, 1, 0]
                });
            }
            _ => return Err(Fault::Missing),
        }
        Ok(true)
    }
    fn reply(&mut self, reply: Reply) -> Option<Sensitive> {
        let i = match reply {
            Reply::Identity => 0,
            Reply::Cell => 1,
            Reply::Challenge => 2,
        };
        self.0[i].take().map(Sensitive::new)
    }
    fn equipment(&mut self) -> Result<Receipt, Fault> {
        Err(Fault::Missing)
    }
    fn radio(&mut self) -> Result<RadioGeneration, EquipmentError> {
        Err(EquipmentError::Unstable)
    }
}

fn main() {
    let start = Instant::now();
    let hours = Cell::new(0);
    let now = || (start.elapsed().as_nanos() as u64 + 1) + hours.get() * 3_600_000_000_000;
    let mut words = std::env::args().skip(1);
    let (anchors, name) = (words.next().expect("anchors"), words.next().expect("name"));
    let trust = Store::open(&[anchors.as_ref()]).expect("anchors");
    let set = |name| std::env::var_os(name).is_some();
    let gateway = "127.0.0.1".parse().unwrap();
    let outer = Uplink::to(1.try_into().unwrap(), gateway, [500, 4500]).expect("sockets");
    let settings = Settings {
        home: "00101".into(),
        apn: "ims".into(),
        opaque: set("OPAQUE"),
        proxies: set("OPAQUE").then_some((16389, 16390)),
        groups: match std::env::var("GROUP") {
            Ok(group) => vec![group.parse().expect("group")],
            Err(_) => GROUPS.into(),
        },
        versions: match std::env::var("VERSIONS").as_deref() {
            Ok("4") => Versions::Four,
            Ok("6") => Versions::Six,
            _ => Versions::Both,
        },
        gateway,
        name,
        disclosure: if set("ATONCE") {
            Disclosure::AtOnce
        } else {
            Disclosure::default()
        },
        trust: Rc::new(trust),
        basis: if set("EAPONLY") {
            Basis::Eap
        } else {
            Basis::Certificate
        },
    };
    let entropy: Box<dyn Entropy> = match std::env::var("SEED") {
        Ok(seed) => Box::new(Numbers(seed.parse().expect("seed"))),
        Err(_) => Box::new(Urandom::open().expect("urandom")),
    };
    let mut path = Path::new(settings, Box::new(outer), entropy, now());
    let mut card = Card::default();
    let mut turn = |path: &mut Path| {
        path.poll(now(), &mut card);
        std::thread::sleep(Duration::from_millis(2));
        assert!(start.elapsed() < Duration::from_secs(20), "too slow");
    };
    while path.assignment().is_none() {
        if let Some(why) = path.ended() {
            println!("ended {why:?}");
            return;
        }
        turn(&mut path);
    }
    let a = path.assignment().unwrap().clone();
    println!("up after {} ms", start.elapsed().as_millis());
    let mut net = path.net(Box::new(Linux::on("lo"))).unwrap();
    let mut echo = |proxy: usize, size: usize, protected: bool| {
        let peer = a.pcscf[proxy];
        let mut socket = if protected {
            net.esp(a.local, peer).unwrap()
        } else {
            net.offer(a.local, peer).unwrap()
        };
        let data: Vec<u8> = (0..size).map(|n| (n * 7) as u8).collect();
        socket.send(&data).unwrap();
        let mut buffer = vec![0; 65_536];
        let got = loop {
            turn(&mut path);
            assert_eq!(path.ended(), None);
            if let Some(n) = socket.recv(&mut buffer).unwrap() {
                break n;
            }
        };
        assert!(buffer[..got].iter().rev().eq(&data), "a changed payload");
    };
    // The ePDG replaces its SAs after the first two rounds, then time passes.
    for passed in if set("REKEY") {
        &[0, 0, 0, 8, 8, 8][..]
    } else {
        &[0]
    } {
        hours.set(hours.get() + passed);
        for size in [0, 1, 40, 1231, 1232, 1233, 5000] {
            echo(0, size.max(1), false);
            echo(1, size.max(8), true);
        }
    }
    println!("echo ok");
    path.close(now());
    while path.ended().is_none() {
        turn(&mut path);
    }
    println!("ended {:?}", path.ended().unwrap());
}
