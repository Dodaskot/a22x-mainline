// SPDX-License-Identifier: GPL-2.0-or-later
//! The rules of the user and the real manager on a private bus. Only the
//! modem and the data service behind the loan are made up.
use super::*;
use crate::{
    admission::Admission,
    bus::{MM, PROPS},
    service::line_status::lab::Bench,
    startup_tests::Fixture,
};
use dbus::{blocking::Connection, MessageType};
use std::time::{Duration, Instant};

struct Test<'a> {
    b: Bench<'a>,
    bus: &'a Connection,
    changed: u32,
}

impl<'a> Test<'a> {
    fn new(bus: &'a Fixture, policy: &'a Admission) -> Self {
        bus.observer
            .add_match_no_cb("type='signal',interface='org.a22x.MobileData1'")
            .unwrap();
        let mut b = Bench::new(&bus.owner, policy).unwrap();
        b.m.mobile_data.lab = Some(Lab::default());
        let mut t = Self {
            b,
            bus: &bus.observer,
            changed: 0,
        };
        t.pass(400);
        t
    }

    /// Both sides work for this long. A reply to `wait` ends it.
    fn until(&mut self, wait: Option<u32>, ms: u64) -> Option<Message> {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            self.b.serve(Duration::from_millis(5)).unwrap();
            self.bus.channel().read_write(Some(Duration::ZERO)).unwrap();
            while let Some(m) = self.bus.channel().pop_message() {
                match m.msg_type() {
                    MessageType::Signal => {
                        self.changed += u32::from(m.interface().as_deref() == Some(MOBILE_DATA));
                    }
                    _ if wait.is_some() && m.get_reply_serial() == wait => return Some(m),
                    _ => {}
                }
            }
            self.bus.channel().flush();
        }
        None
    }

    fn pass(&mut self, ms: u64) {
        assert!(self.until(None, ms).is_none());
    }

    fn lab(&mut self) -> &mut Lab {
        self.b.m.mobile_data.lab.as_mut().unwrap()
    }

    /// This SIM stands in, or None, within some seconds.
    fn stands_in(&mut self, slot: Option<Slot>, seconds: u64) -> bool {
        for _ in 0..seconds * 20 {
            if self.b.m.mobile_data.stand_in().map(|l| l.0) == slot {
                return true;
            }
            self.pass(50);
        }
        false
    }

    fn ask(&mut self, m: Message) -> std::result::Result<(), String> {
        let serial = self.bus.channel().send(m).unwrap();
        let reply = self.until(Some(serial), 3000).unwrap();
        if reply.msg_type() == MessageType::MethodReturn {
            Ok(())
        } else {
            Err(reply.read1::<&str>().unwrap_or_default().to_owned())
        }
    }

    fn call(&self, member: &str) -> Message {
        Message::new_method_call(MM, MOBILE_DATA_PATH, MOBILE_DATA, member).unwrap()
    }

    fn share(&mut self, list: &[(&str, bool)]) {
        let mut map = PropMap::new();
        for (key, on) in list {
            map.insert((*key).into(), dbus::arg::Variant(Box::new(*on)));
        }
        let m = self.call("SetSharing").append1(map);
        self.ask(m).unwrap();
    }

    fn get(&mut self, key: &str) -> String {
        let m = Message::new_method_call(MM, MOBILE_DATA_PATH, PROPS, "GetAll").unwrap();
        let serial = self.bus.channel().send(m.append1(MOBILE_DATA)).unwrap();
        let reply = self.until(Some(serial), 3000).unwrap();
        let all: PropMap = reply.read1().unwrap();
        let v = &all[key].0;
        v.as_str()
            .map_or_else(|| v.as_u64().unwrap().to_string(), str::to_owned)
    }

    fn radio(&mut self, slot: Slot, on: bool) {
        self.b
            .lines(|l| {
                let r = l[slot as usize].as_mut().unwrap();
                (r.status, r.registration, r.access) = if on {
                    (LineState::Home, 1, 1 << 14)
                } else {
                    (LineState::Searching, 2, 0)
                };
            })
            .unwrap();
    }
}

macro_rules! bench {
    ($t:ident, $policy:ident) => {
        let bus = crate::startup_tests::Fixture::new().unwrap();
        let $policy = crate::admission::Admission::bench();
        #[allow(unused_mut)]
        let mut $t = Test::new(&bus, &$policy);
    };
}

#[test]
#[ignore = "requires isolated UID 0 / GID 0 with synthetic TMPDIR"]
fn without_consent_no_sim_stands_in() {
    bench!(t, policy);
    assert_eq!(t.get("Chosen"), "1");
    for key in ["DuringCall", "Automatic", "Offer", "Roaming", "Home"] {
        assert_eq!(t.get(key), "0", "{key}");
    }
    t.b.answered(Slot::Two).unwrap();
    t.radio(Slot::One, false);
    t.pass(13_000);
    assert!(t.b.m.mobile_data.stand_in().is_none() && t.b.m.work.call_data.is_none());
    assert!(!policy.profile.root.join(RULES).exists());
    let bad = t.call("UseForCall").append2(2u32, true);
    assert_eq!(t.ask(bad), Err("call-over".into()));
    let bad = t.call("UseForCall").append2(3u32, true);
    assert!(t.ask(bad).is_err());
}

#[test]
#[ignore = "requires isolated UID 0 / GID 0 with synthetic TMPDIR"]
fn a_lost_network_borrows_the_other_sim_and_returns() {
    bench!(t, policy);
    t.share(&[("Automatic", true)]);
    assert_eq!(t.get("Automatic"), "1");
    let file = policy.profile.root.join(RULES);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "1 automatic\n");
    // Another process of the service keeps the consent.
    t.b.m.mobile_data = MobileData {
        lab: Some(Lab::default()),
        ..MobileData::default()
    };
    t.pass(300);
    assert_eq!(t.get("Automatic"), "1");
    // Off is off, whichever SIM.
    for slot in Slot::ALL {
        t.lab().enabled[slot as usize] = false;
        t.radio(Slot::One, false);
        t.pass(12_000);
        assert!(t.b.m.mobile_data.stand_in().is_none(), "{slot:?}");
        t.radio(Slot::One, true);
        t.lab().enabled = [true; 2];
        t.pass(200);
    }
    t.radio(Slot::One, false);
    t.pass(8000);
    assert!(t.b.m.mobile_data.stand_in().is_none());
    assert!(t.stands_in(Some(Slot::Two), 6));
    assert!(t.b.m.work.call_data.is_none());
    // The choice of the user stays what it was.
    assert_eq!(
        (t.get("Chosen"), t.get("Home"), t.get("Why")),
        ("1".into(), "1".into(), "no-network".into())
    );
    t.radio(Slot::One, true);
    t.pass(15_000);
    assert!(t.b.m.mobile_data.stand_in().is_some());
    assert!(t.stands_in(None, 8));
    assert_eq!(t.get("Home"), "0");
    assert!(t.changed >= 3);
}

#[test]
#[ignore = "requires isolated UID 0 / GID 0 with synthetic TMPDIR"]
fn a_call_borrows_its_sim_with_consent_or_by_an_offer() {
    bench!(t, policy);
    t.share(&[("DuringCall", true)]);
    t.b.answered(Slot::Two).unwrap();
    assert!(t.stands_in(Some(Slot::Two), 5));
    assert_eq!(t.get("Why"), "call");
    assert_eq!(t.b.m.work.call_data.map(|b| b.slot), Some(Slot::Two));
    // The consent is for this one line, and for its own call.
    let two = t.b.m.backend.line(Slot::Two).owner;
    let one = t.b.m.backend.line(Slot::One).owner;
    assert_eq!(t.b.m.mobile_data.stand_in(), Some((Slot::Two, true)));
    assert!(!t.b.m.work.data_in_call(&t.b.m.backend, one));
    assert!(t.b.m.work.call_data == Some(two));
    t.b.call(Slot::Two, false).unwrap();
    assert!(t.stands_in(None, 6));
    assert!(t.b.m.work.call_data.is_none());

    t.share(&[("DuringCall", false), ("Offer", true)]);
    t.b.answered(Slot::Two).unwrap();
    t.pass(3000);
    assert_eq!(t.get("Offered"), "0");
    t.pass(3000);
    assert_eq!(t.get("Offered"), "2");
    assert!(t.b.m.mobile_data.stand_in().is_none());
    let wrong = t.call("UseForCall").append2(1u32, true);
    assert_eq!(t.ask(wrong), Err("call-over".into()));
    let yes = t.call("UseForCall").append2(2u32, true);
    t.ask(yes).unwrap();
    assert!(t.stands_in(Some(Slot::Two), 5));
    assert_eq!(t.get("Offered"), "0");
    t.b.call(Slot::Two, false).unwrap();
    assert!(t.stands_in(None, 6));
}

#[test]
#[ignore = "requires isolated UID 0 / GID 0 with synthetic TMPDIR"]
fn the_choice_of_the_user_ends_the_loan() {
    bench!(t, policy);
    t.share(&[("Automatic", true)]);
    t.radio(Slot::One, false);
    assert!(t.stands_in(Some(Slot::Two), 14));
    // The button on the page of the SIM which already has the data.
    t.lab().chosen = Slot::Two;
    t.pass(200);
    assert!(t.b.m.mobile_data.stand_in().is_none());
    assert_eq!((t.get("Chosen"), t.get("Home")), ("2".into(), "0".into()));
    t.radio(Slot::One, true);
    t.pass(22_000);
    assert!(t.b.m.mobile_data.stand_in().is_none());
}

/// The choice for the data belongs to a card. A loan does not change it, and
/// a call is not disturbed.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn the_data_follows_its_card_into_the_other_slot() {
    const A: [u8; 10] = [0x98, 1, 2, 3, 4, 5, 6, 7, 8, 1];
    const B: [u8; 10] = [0x98, 1, 2, 3, 4, 5, 6, 7, 8, 2];
    for chosen in Slot::ALL {
        let bus = Fixture::new().unwrap();
        let policy = Admission::bench();
        let mut t = Test::new(&bus, &policy);
        let other = Slot::ALL[1 - chosen as usize];
        t.lab().chosen = chosen;
        let seen = |t: &mut Test<'_>, slot, card: Option<&[u8; 10]>| {
            let owner = t.b.m.backend.line(slot).owner;
            t.b.m.card_seen(owner, card);
            t.pass(1200);
        };
        seen(&mut t, chosen, Some(&A));
        seen(&mut t, other, Some(&B));
        assert_eq!(t.lab().chosen, chosen);
        // The cards change places. Nothing before both are known.
        t.b.swap(chosen).unwrap();
        t.b.swap(other).unwrap();
        t.pass(1200);
        assert_eq!(t.lab().chosen, chosen);
        seen(&mut t, chosen, Some(&B));
        assert_eq!(t.lab().chosen, chosen);
        t.b.call(chosen, true).unwrap();
        seen(&mut t, other, Some(&A));
        assert_eq!(t.lab().chosen, chosen);
        t.b.call(chosen, false).unwrap();
        t.pass(1500);
        assert_eq!(t.lab().chosen, other);
        // A choice of the user counts for the card which is there.
        t.lab().chosen = chosen;
        t.pass(1200);
        assert_eq!(t.lab().chosen, chosen);
        t.b.swap(chosen).unwrap();
        t.b.swap(other).unwrap();
        seen(&mut t, other, Some(&B));
        seen(&mut t, chosen, Some(&A));
        assert_eq!(t.lab().chosen, other);
    }
}
