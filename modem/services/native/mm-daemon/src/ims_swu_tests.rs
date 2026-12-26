// SPDX-License-Identifier: GPL-2.0-or-later
//! Two SIMs, two ePDGs in memory and one selector. The cellular side is only
//! observed. Whatever happens to Wi-Fi, no action may name the other line.
use super::*;
use a22x_ims_access::{
    lab::Numbers,
    swu::{
        lab::{settings, Card, Gateway, Quirk},
        End, Settings,
    },
};
use a22x_ims_line_native::access::{
    Calls, Cellular, Choice, Destination, Media, Subscriber, Uplink,
};
use std::num::NonZeroU32;

const MS: u64 = 1_000_000;

fn nz(n: u64) -> NonZeroU64 {
    NonZeroU64::new(n).unwrap()
}

struct Phone {
    selector: Selector,
    carrier: Carrier,
    gateways: [Gateway; 2],
    cards: [Card; 2],
    sample: Sample,
    now: u64,
    opened: [u32; 2],
    admitted: [Option<Admission>; 2],
    released: Vec<Slot>,
    ended: [Option<End>; 2],
    sockets: bool,
}

impl Phone {
    /// Both lines may use Wi-Fi, but only the ones without cellular IMS want.
    fn new(cellular: [Cellular; 2], quirks: [Quirk; 2]) -> Self {
        let now = 1000 * MS;
        Self {
            selector: Selector::new(nz(3)),
            carrier: Carrier::default(),
            gateways: quirks.map(Gateway::new),
            cards: [Card::new(), Card::new()],
            sample: Sample {
                sampled_ns: now,
                until_ns: now,
                wlan: Some(Uplink {
                    epoch: nz(1),
                    ifindex: NonZeroU32::new(4).unwrap(),
                }),
                calls: Calls::Idle,
                lines: Slot::ALL.map(|slot| {
                    Some(Subscriber {
                        owner: Binding {
                            slot,
                            generation: 1,
                        },
                        cellular: cellular[slot as usize],
                        permit: Some(nz(1)),
                    })
                }),
            },
            now,
            opened: [0; 2],
            admitted: [None, None],
            released: Vec::new(),
            ended: [None; 2],
            sockets: true,
        }
    }

    /// One turn of the MM loop.
    fn step(&mut self) {
        self.now += 10 * MS;
        self.sample.sampled_ns = self.now;
        self.sample.until_ns = self.now + 1000 * MS;
        for slot in Slot::ALL {
            let i = slot as usize;
            self.carrier.poll(slot, self.now, &mut self.cards[i]);
            self.gateways[i].poll();
            if let Some(p) = self.carrier.path(slot) {
                self.ended[i] = p.ended().or(self.ended[i]);
            }
        }
        self.carrier
            .observe(&mut self.selector, &self.sample)
            .unwrap();
        let mut turn = self.selector.turn(self.now, self.sample).unwrap();
        for slot in Slot::ALL {
            let i = slot as usize;
            let (link, opened) = (self.gateways[i].link(), &mut self.opened[i]);
            let (now, sockets) = (self.now, self.sockets);
            let admission = self
                .carrier
                .act(
                    slot,
                    &mut turn,
                    (now, now + 40_000 * MS),
                    |ticket| {
                        assert_eq!(ticket.binding().slot, slot);
                        *opened += 1;
                        let settings = Settings {
                            home: "00101".into(),
                            apn: "ims".into(),
                            gateway: "192.0.2.1".parse().unwrap(),
                            ..settings()
                        };
                        let entropy = Box::new(Numbers(7 + i as u64));
                        sockets.then(|| Path::new(settings, link, entropy, now))
                    },
                    |ticket| Scope {
                        binding: ticket.binding(),
                        worker_epoch: 5,
                        registration_epoch: 6,
                    },
                )
                .unwrap();
            if let Some(a) = admission {
                assert!(self.admitted[i].replace(a).is_none());
            }
            // An emergency call never has another owner.
            assert!(turn.choice(slot, Destination::Emergency, None) == Choice::CellularOnly);
        }
        for slot in Slot::ALL {
            if self
                .carrier
                .finish(slot, &mut self.selector)
                .unwrap()
                .is_some()
            {
                self.released.push(slot);
            }
        }
    }

    fn run(&mut self, steps: usize) {
        for _ in 0..steps {
            self.step();
        }
    }

    fn choice(&mut self, slot: Slot, media: Option<Media>) -> Choice {
        let turn = self.selector.turn(self.now, self.sample).unwrap();
        turn.choice(slot, Destination::Ordinary, media)
    }

    /// Admit the line, as after a real 200 to its protected REGISTER.
    fn registered(&mut self, slot: Slot) -> Media {
        self.run(40);
        let a = self.admitted[slot as usize].as_ref().expect("admission");
        assert!(a.bound.ifindex.is_none());
        let scope = Scope {
            binding: a.ticket.binding(),
            worker_epoch: 5,
            registration_epoch: 6,
        };
        let media = Media {
            ticket: a.ticket,
            scope,
            until_ns: u64::MAX,
        };
        let mut turn = self.selector.turn(self.now, self.sample).unwrap();
        turn.registered(media.ticket, scope, u64::MAX).unwrap();
        assert!(self.choice(slot, None) == Choice::Registered);
        assert!(matches!(
            self.choice(slot, Some(media)),
            Choice::Wifi { .. }
        ));
        media
    }
}

fn other(slot: Slot) -> Slot {
    Slot::ALL[1 - slot as usize]
}

fn only(slot: Slot) -> [Cellular; 2] {
    let mut out = [Cellular::Registered; 2];
    out[slot as usize] = Cellular::Unavailable;
    out
}

/// The other line has not been touched in any way.
fn untouched(p: &mut Phone, slot: Slot) {
    let i = slot as usize;
    assert_eq!((p.opened[i], p.gateways[i].handled), (0, 0));
    assert!(p.cards[i].queries.is_empty() && p.admitted[i].is_none());
    assert!(!p.released.contains(&slot) && p.carrier.owner(slot).is_none());
    assert!(p.choice(slot, None) == Choice::CellularOnly);
}

#[test]
fn without_wifi_or_with_cellular_ims_nothing_is_ever_opened() {
    for wlan in [false, true] {
        let mut p = Phone::new([Cellular::Registered; 2], [Quirk::None; 2]);
        if !wlan {
            p.sample.wlan = None;
            p.sample.lines[0].as_mut().unwrap().cellular = Cellular::Unavailable;
        }
        p.run(50);
        for slot in Slot::ALL {
            untouched(&mut p, slot);
        }
        assert!(p.carrier.fds().is_empty() && p.carrier.deadline().is_none());
    }
}

#[derive(Clone, Copy, Debug)]
enum Loss {
    Wifi,
    AnotherWifi,
    Silent,
    Deleted,
    Cellular,
}

#[test]
fn every_loss_returns_exactly_this_line_to_cellular() {
    for slot in Slot::ALL {
        for loss in [
            Loss::Wifi,
            Loss::AnotherWifi,
            Loss::Silent,
            Loss::Deleted,
            Loss::Cellular,
        ] {
            let i = slot as usize;
            let mut p = Phone::new(only(slot), [Quirk::None; 2]);
            let media = p.registered(slot);
            let mut esp = {
                let a = p.admitted[i].as_mut().unwrap();
                let s = a.bound.session;
                a.net.esp(s.local(), s.primary()).unwrap()
            };
            let mut steps = 5;
            match loss {
                Loss::Wifi => p.sample.wlan = None,
                Loss::AnotherWifi => p.sample.wlan.as_mut().unwrap().epoch = nz(2),
                Loss::Silent => {
                    // Requests get lost, and the liveness check notices it.
                    p.gateways[i] = Gateway::new(Quirk::None);
                    esp.send(&[1; 40]).unwrap();
                    steps = 2700;
                }
                Loss::Deleted => p.gateways[i].delete(),
                Loss::Cellular => {
                    p.sample.lines[i].as_mut().unwrap().cellular = Cellular::Registered
                }
            }
            for _ in 0..steps {
                p.step();
                if !matches!(loss, Loss::Silent) {
                    // Not even one new offer after the loss was seen.
                    let choice = p.choice(slot, Some(media));
                    assert!(!matches!(choice, Choice::Wifi { .. }), "{loss:?}");
                }
                if p.released == [slot] {
                    break;
                }
            }
            assert_eq!(p.released, [slot], "{loss:?} {:?}", p.ended[i]);
            assert!(esp.send(&[1; 40]).is_err());
            if matches!(loss, Loss::Cellular) {
                // LTE is back, so the ePDG is told that nobody is there now.
                assert_eq!(p.gateways[i].informed.len(), 1);
            }
            untouched(&mut p, other(slot));
            if matches!(loss, Loss::AnotherWifi) {
                // A different link is a new candidate, for this line only.
                p.admitted[i] = None;
                p.gateways[i] = Gateway::new(Quirk::None);
                p.run(40);
                assert!(p.opened[i] == 2 && p.admitted[i].is_some());
            } else {
                assert!(p.choice(slot, Some(media)) == Choice::CellularOnly);
                p.run(100);
                assert_eq!(p.opened[i], 1);
            }
            untouched(&mut p, other(slot));
        }
    }
}

#[test]
fn a_refused_attempt_is_not_repeated_and_blocks_nobody() {
    for slot in Slot::ALL {
        for quirk in [
            Quirk::WrongGroup,
            Quirk::WrongMac,
            Quirk::EapFailure,
            Quirk::WrongProof,
            Quirk::NotAllowed,
            Quirk::NoPeer,
        ] {
            let mut p = Phone::new(only(slot), [quirk; 2]);
            p.run(40);
            assert_eq!((&p.released[..], p.opened[slot as usize]), (&[slot][..], 1));
            // Wi-Fi is still connected and permitted here.
            assert!(p.choice(slot, None) == Choice::CellularOnly, "{quirk:?}");
            p.run(200);
            assert_eq!(p.opened[slot as usize], 1);
            untouched(&mut p, other(slot));
        }
        // The uplink has no socket at all.
        let mut p = Phone::new(only(slot), [Quirk::None; 2]);
        p.sockets = false;
        p.run(5);
        assert_eq!((&p.released[..], p.opened[slot as usize]), (&[slot][..], 1));
        assert!(p.choice(slot, None) == Choice::CellularOnly);
    }
}

#[test]
fn two_wifi_lines_fail_independently() {
    for slot in Slot::ALL {
        let (i, j) = (slot as usize, other(slot) as usize);
        let mut p = Phone::new([Cellular::Unavailable; 2], [Quirk::None; 2]);
        p.registered(slot);
        let media = p.registered(other(slot));
        p.gateways[i].delete();
        p.run(5);
        assert_eq!(p.released, [slot]);
        assert!(p.choice(slot, None) == Choice::CellularOnly);
        assert!(matches!(
            p.choice(other(slot), Some(media)),
            Choice::Wifi { .. }
        ));
        // The remaining path still carries packets.
        let a = p.admitted[j].as_mut().unwrap();
        let s = a.bound.session;
        let mut esp = a.net.esp(s.local(), s.primary()).unwrap();
        esp.send(&[7; 40]).unwrap();
        p.run(2);
        assert_eq!(
            (p.gateways[j].inner.len(), p.gateways[i].inner.len()),
            (1, 0)
        );
        assert_eq!(p.opened, [1, 1]);
    }
}

#[test]
fn a_call_on_the_other_sim_delays_only_the_bookkeeping() {
    for slot in Slot::ALL {
        let mut p = Phone::new(only(slot), [Quirk::None; 2]);
        let media = p.registered(slot);
        p.sample.calls = Calls::Busy;
        p.sample.wlan = None;
        p.run(20);
        // Nothing leaves through the dead path, and nothing else is changed.
        assert!(p.carrier.fds().is_empty() && p.released.is_empty());
        assert!(p.choice(slot, Some(media)) == Choice::Hold);
        assert!(p.choice(other(slot), None) == Choice::Hold);
        assert_eq!(p.gateways[other(slot) as usize].handled, 0);
        p.sample.calls = Calls::Idle;
        p.run(3);
        assert_eq!(p.released, [slot]);
        assert!(p.choice(slot, Some(media)) == Choice::CellularOnly);
        untouched(&mut p, other(slot));
    }
}
