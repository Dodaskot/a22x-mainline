// SPDX-License-Identifier: MIT
//! Two public HOME records per snapshot. No requests or private stream.
use super::*;
use crate::{Clocks, Slot};
use a22x_profile_home::{self as home, Node};

#[path = "record_generation.rs"]
mod generation;

struct Records {
    dual: String,
    receipts: String,
    head: u32,
    reads: usize,
    reject_root: bool,
    current: bool,
    truncate_at: Option<usize>,
}

impl Records {
    fn new(slot: Slot, both: bool) -> Self {
        let mut dual = String::new();
        let mut receipts = String::new();
        for line in Slot::ALL {
            let ch = 193 + 2 * line as u8;
            let ready = both || line == slot;
            let card = if ready { 3 } else { 2 };
            let fields = if ready {
                "cs_event=0 ps_event=4 epoch=1 events=4 status=READY cs=-1 ps=2 cs_act=-1 ps_act=33 gaps=0 card_ns=1000001 cs_ns=0 ps_ns=1000002"
            } else {
                "cs_event=0 ps_event=0 epoch=1 events=2 status=CARD_NOT_PRESENT cs=-1 ps=-1 cs_act=-1 ps_act=-1 gaps=0 card_ns=1000003 cs_ns=0 ps_ns=0"
            };
            let receipt = if line == slot {
                "serial=1 phase=3 event=7"
            } else {
                "serial=0 phase=0 event=0"
            };
            dual.push_str(&format!(
                "version=1 run_ns=1000000 channel={ch} boundary=2 card_event={card} {fields}\n"
            ));
            receipts.push_str(&format!(
                "version=1 run_ns=1000000 channel={ch} epoch=1 card_event={card} {receipt}\n"
            ));
        }
        Self {
            dual,
            receipts,
            head: 8,
            reads: 0,
            reject_root: false,
            current: true,
            truncate_at: None,
        }
    }
}

impl Source for Records {
    fn read(&mut self, node: Node, dst: &mut [u8]) -> home::Result<usize> {
        self.reads += 1;
        let head = format!(
            "version=1 run_ns=1000000 control=3 source=1000000 head={} continuous=1\n",
            self.head
        );
        let bytes = match node {
            Node::State => "t_first=1 error=0 finished=0 blocked=0 stop=0\n",
            Node::Head => &head,
            Node::Dual => &self.dual,
            Node::Home => &self.receipts,
            Node::Sec => panic!("a display read cannot resolve another HOME"),
        }
        .as_bytes();
        let n = bytes.len() - usize::from(self.truncate_at == Some(self.reads));
        dst[..n].copy_from_slice(&bytes[..n]);
        Ok(n)
    }

    fn confirm_root(&mut self) -> home::Result<()> {
        if self.reject_root {
            Err(home::Error::Stale)
        } else {
            Ok(())
        }
    }

    fn clocks(&self) -> Clocks {
        Clocks {
            boottime_ns: 2000000,
            monotonic_ns: 2000000,
        }
    }

    fn current(&self, _: &Cut) -> bool {
        self.current
    }
}

fn original(slot: Slot) -> (Binding, Home, Cut) {
    let owner = Binding {
        slot,
        generation: 1,
    };
    let code = if slot == Slot::One { "00101" } else { "001010" };
    let current = inspect(&mut Records::new(slot, true), slot).unwrap().cut();
    (owner, Home::new(code).unwrap(), current)
}

#[test]
fn each_home_survives_only_a_complete_explicit_peer_absence() {
    for slot in Slot::ALL {
        let (owner, home, cut) = original(slot);
        let mut selected = HomeBinding::confirmed(owner, home, cut).unwrap();
        let mut records = Records::new(slot, false);
        for head in [8, 8, 14] {
            records.head = head;
            assert!(selected.read(owner, &mut records) == Some(home));
        }
        assert_eq!(records.reads, 24);
        records.head = 13;
        assert!(selected.read(owner, &mut records).is_none());
        records.head = 14;
        assert!(selected.read(owner, &mut records).is_none());
        assert_eq!(records.reads, 32);
    }
}

#[test]
fn a_lost_owner_never_reopens_a_record_or_substitutes_the_other_slot() {
    for slot in Slot::ALL {
        let (owner, home, cut) = original(slot);
        let peer = Slot::ALL[1 - slot as usize];
        let mut records = Records::new(slot, false);
        for other in [
            Binding {
                slot: peer,
                ..owner
            },
            Binding {
                generation: 2,
                ..owner
            },
        ] {
            assert!(HomeBinding::confirmed(
                Binding {
                    generation: 0,
                    ..owner
                },
                home,
                cut
            )
            .is_err());
            assert!(HomeBinding::confirmed(
                Binding {
                    slot: peer,
                    ..owner
                },
                home,
                cut
            )
            .is_err());
            let mut selected = HomeBinding::confirmed(owner, home, cut).unwrap();
            assert!(selected.read(other, &mut records).is_none());
            assert!(selected.read(owner, &mut records).is_none());
        }
        assert_eq!(records.reads, 0);
    }
}

#[test]
fn every_short_read_and_every_mismatched_public_witness_is_terminal() {
    for slot in Slot::ALL {
        let (owner, home, cut) = original(slot);
        for n in 1..=18 {
            let mut selected = HomeBinding::confirmed(owner, home, cut).unwrap();
            let mut src = Records::new(slot, false);
            match n {
                1..=8 => src.truncate_at = Some(n),
                9 => src.reject_root = true,
                10 => src.current = false,
                11 => src.dual = src.dual.replace("card_ns=1000001", "card_ns=1000002"),
                12 => src.receipts = src.receipts.replace("serial=1", "serial=2"),
                13 => src.head = 15,
                14 => src = Records::new(slot, true),
                15 => src.receipts = src.receipts.replace("serial=0 phase=0", "serial=2 phase=2"),
                16 => src.receipts = src.receipts.lines().next().unwrap().to_string() + "\n",
                17 => src.dual = src.dual.lines().next().unwrap().to_string() + "\n",
                18 => {
                    src.dual = src.dual.replace("epoch=1", "epoch=2");
                    src.receipts = src.receipts.replace("epoch=1", "epoch=2");
                }
                _ => unreachable!(),
            }
            assert!(selected.read(owner, &mut src).is_none(), "case {n}");
            let mut valid = Records::new(slot, false);
            assert!(selected.read(owner, &mut valid).is_none());
            assert_eq!(valid.reads, 0);
        }
    }
}
