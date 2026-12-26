// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use crate::access::vici::{frame_len, Association, Monitor, Update};

mod conformance;
mod fixture;
#[cfg(unix)]
mod socketpair;
mod stream;
use fixture::*;

#[test]
fn subscriptions_and_events_are_not_tunnel_or_sim_receipts() {
    for slot in Slot::ALL {
        for reverse in [true, false] {
            let mut s = selector();
            let mut turn = s.turn(10, frame()).unwrap();
            let (k, mut m) = begin(&mut turn, slot);
            assert!(Monitor::begin(&mut turn, k, nz(SERVICE)).is_err());
            arm(&mut turn, &mut m);
            pair(&mut turn, &mut m, reverse);
            assert_eq!(turn.reserve(slot, 70), Ok(None));
            assert!(turn.choice(slot, Destination::Ordinary, Some(media(k))) == Choice::Hold);
            let mut a = config(k, 120);
            a.authenticated = false;
            assert!(turn.connected(a, link(k)).is_err());
            assert_eq!(turn.reserve(slot, 70), Ok(Some(Work::Release(k))));
        }
    }
}

#[test]
fn swu_needs_separate_ims_config_and_installed_routes() {
    for missing in 0..3 {
        let mut s = selector();
        let mut turn = s.turn(10, frame()).unwrap();
        let (k, mut m) = begin(&mut turn, Slot::Two);
        arm(&mut turn, &mut m);
        pair(&mut turn, &mut m, false);
        let mut a = config(k, 120);
        let mut b = link(k);
        match missing {
            0 => a.pcscf = &[],
            1 => b.enforced = false,
            _ => b.protected_peers = &[],
        }
        assert!(turn.connected(a, b).is_err());
        assert_eq!(turn.reserve(Slot::Two, 70), Ok(Some(Work::Release(k))));
    }
}

#[test]
fn optional_monitor_adds_a_condition_without_extending_a_lease() {
    for reverse in [true, false] {
        let mut s = selector();
        let mut turn = s.turn(10, frame()).unwrap();
        let (k, mut m) = begin(&mut turn, Slot::One);
        arm(&mut turn, &mut m);
        let tunnel = turn.connected(config(k, 95), link(k)).unwrap();
        assert_eq!(turn.reserve(Slot::One, 75), Ok(None));
        assert_eq!(
            m.corroborate(&mut turn, &tunnel, assoc()),
            Err(Error::InProgress)
        );
        pair(&mut turn, &mut m, reverse);
        assert_eq!(turn.reserve(Slot::One, 75), Ok(None));
        m.corroborate(&mut turn, &tunnel, assoc()).unwrap();
        assert_eq!(turn.reserve(Slot::One, 75), Ok(Some(Work::Register(k))));
        turn.attach(k, scope(k), &tunnel).unwrap();
        turn.registered(k, scope(k), 130).unwrap();
        assert!(turn.choice(Slot::One, Destination::Ordinary, None) == Choice::Registered);
        assert!(matches!(
            turn.choice(Slot::One, Destination::Ordinary, Some(media(k))),
            Choice::Wifi { until_ns: 95, .. }
        ));
    }
}

#[test]
fn one_unnamed_confirmation_may_be_outstanding_and_events_can_interleave() {
    let mut s = selector();
    let mut turn = s.turn(10, frame()).unwrap();
    let (k, mut m) = begin(&mut turn, Slot::Two);
    assert_eq!(
        m.subscribe().unwrap().unwrap(),
        b"\x00\x00\x00\x0c\x03\x0aike-update"
    );
    let other = Message::new(("other-ike", "other-child"), "ike-update").bytes();
    assert_eq!(
        m.receive(&mut turn, nz(SERVICE), &other),
        Ok(Update::Unrelated)
    );
    assert_eq!(m.subscribe(), Err(Error::InProgress));
    assert_eq!(
        m.receive(&mut turn, nz(SERVICE), CONFIRM),
        Ok(Update::Confirmed)
    );
    assert!(m.receive(&mut turn, nz(SERVICE), CONFIRM).is_err());
    assert_eq!(turn.reserve(Slot::Two, 50), Ok(Some(Work::Release(k))));
}

#[test]
fn missing_subscriptions_and_early_tunnels_are_not_admitted() {
    for n in 0..5 {
        let mut s = selector();
        let mut turn = s.turn(10, frame()).unwrap();
        let (k, mut m) = begin(&mut turn, Slot::Two);
        match n {
            0 => assert!(event(&mut turn, &mut m, "ike-updown").is_err()),
            1 => assert!(turn.connected(config(k, 120), link(k)).is_err()),
            2 => {
                let mut turn = s.turn(11, frame()).unwrap();
                arm(&mut turn, &mut m);
                assert!(turn.connected(config(k, 120), link(k)).is_err());
            }
            3 => {
                m.subscribe().unwrap();
                assert_eq!(
                    m.receive(&mut turn, nz(SERVICE), &segment(&[6])),
                    Err(Error::Unsupported)
                );
            }
            _ => {
                arm(&mut turn, &mut m);
                assert!(m.receive(&mut turn, nz(SERVICE), &segment(&[1])).is_err());
            }
        }
        let mut turn = s.turn(15, frame()).unwrap();
        assert_eq!(turn.reserve(Slot::Two, 50), Ok(Some(Work::Release(k))));
    }
}

#[test]
fn unrelated_or_stale_lifecycle_events_are_isolated_by_ticket() {
    let mut s = selector();
    let mut turn = s.turn(10, frame()).unwrap();
    let (a, mut first) = established(&mut turn, Slot::One);
    let (b, mut other) = established(&mut turn, Slot::Two);
    assert_ne!(first.names(), other.names());
    let ev = Message::new(first.names(), "ike-rekey").bytes();
    assert_eq!(
        other.receive(&mut turn, nz(SERVICE), &ev),
        Ok(Update::Unrelated)
    );
    assert_eq!(
        first.receive(&mut turn, nz(SERVICE), &ev),
        Ok(Update::Retired)
    );
    assert_eq!(turn.reserve(Slot::One, 70), Ok(Some(Work::Release(a))));
    assert!(matches!(
        turn.choice(Slot::Two, Destination::Ordinary, Some(media(b))),
        Choice::Wifi { .. }
    ));
    s.drained(a).unwrap();
    let mut f = frame();
    f.lines[0].as_mut().unwrap().permit = Some(nz(42));
    let mut turn = s.turn(12, f).unwrap();
    let c = connect(&mut turn, Slot::One);
    assert!(first.receive(&mut turn, nz(SERVICE), &ev).is_err());
    // The new lease was created in this turn, after the old stream retired.
    let mut lease = config(c, 95);
    lease.established_ns = 12;
    let mut routes = link(c);
    routes.sampled_ns = 12;
    turn.connected(lease, routes).unwrap();
    assert_eq!(turn.reserve(Slot::One, 70), Ok(Some(Work::Register(c))));
}

#[test]
fn down_rekey_address_change_and_stream_loss_invalidate_even_after_registration() {
    for fault in
        TYPES
            .into_iter()
            .chain(["eof", "dropped", "replaced", "duplicate", "explicit-down"])
    {
        let mut s = selector();
        let mut turn = s.turn(10, frame()).unwrap();
        let (k, mut m) = established(&mut turn, Slot::Two);
        match fault {
            name if TYPES.contains(&name) => {
                let mut msg = Message::new(m.names(), name);
                msg.up = None;
                let b = msg.bytes();
                assert_eq!(m.receive(&mut turn, nz(SERVICE), &b), Ok(Update::Retired));
            }
            "eof" => m.disconnect(turn.owner),
            "dropped" => drop(m),
            "replaced" => assert_eq!(
                m.receive(&mut turn, nz(SERVICE + 1), CONFIRM),
                Err(Error::Stale)
            ),
            "duplicate" => assert!(event(&mut turn, &mut m, "child-updown").is_err()),
            _ => {
                let mut msg = Message::new(m.names(), "ike-updown");
                msg.up = Some(b"no");
                let raw = msg.bytes();
                assert_eq!(m.receive(&mut turn, nz(SERVICE), &raw), Ok(Update::Retired));
            }
        }
        assert!(turn.choice(Slot::Two, Destination::Ordinary, Some(media(k))) == Choice::Hold);
        assert_eq!(turn.reserve(Slot::Two, 60), Ok(Some(Work::Release(k))));
        assert_eq!(turn.reserve(Slot::Two, 60), Ok(None));
    }
}

#[test]
fn no_release_in_an_active_call_and_no_replay_after_disconnect() {
    let mut s = selector();
    let (k, mut m) = established(&mut s.turn(10, frame()).unwrap(), Slot::One);
    let mut current = frame();
    current.calls = Calls::Busy;
    let mut turn = s.turn(11, current).unwrap();
    assert_eq!(event(&mut turn, &mut m, "child-rekey"), Ok(Update::Retired));
    assert_eq!(turn.reserve(Slot::One, 60), Ok(None));
    assert!(turn.choice(Slot::One, Destination::Emergency, Some(media(k))) == Choice::CellularOnly);
    let mut turn = s.turn(12, frame()).unwrap();
    assert_eq!(turn.reserve(Slot::One, 60), Ok(Some(Work::Release(k))));
    s.drained(k).unwrap();
    assert_eq!(
        s.turn(13, frame()).unwrap().reserve(Slot::One, 60),
        Ok(None)
    );
}

#[test]
fn provider_must_independently_confirm_daemon_and_both_sa_and_interface_ids() {
    for bad in 0..6 {
        let mut s = selector();
        let mut turn = s.turn(10, frame()).unwrap();
        let (k, mut m) = begin(&mut turn, Slot::One);
        arm(&mut turn, &mut m);
        pair(&mut turn, &mut m, false);
        let mut r = assoc();
        let mut a = config(k, 120);
        let mut b = link(k);
        match bad {
            0 => r.daemon = nz(SERVICE + 1),
            1 => r.ike = nz(7),
            2 => r.ifindex = NonZeroU32::new(10).unwrap(),
            3 => r.xfrm_id = NonZeroU32::new(7).unwrap(),
            4 => {
                a.child = nz(6);
                b.child = nz(6);
            }
            _ => {
                a.local = "2001:db8::7".parse().unwrap();
                b.local = a.local;
            }
        }
        let tunnel = turn.connected(a, b).unwrap();
        assert!(m.corroborate(&mut turn, &tunnel, r).is_err());
        assert_eq!(turn.reserve(Slot::One, 60), Ok(Some(Work::Release(k))));
    }
}

#[test]
fn earliest_rekey_or_lease_deadline_still_wins() {
    let mut s = selector();
    let f = Sample {
        until_ns: u64::MAX,
        ..frame()
    };
    let mut turn = s.turn(10, f).unwrap();
    let (k, mut m) = begin(&mut turn, Slot::Two);
    arm(&mut turn, &mut m);
    pair(&mut turn, &mut m, true);
    let mut b = link(k);
    b.until_ns = u64::MAX;
    let tunnel = turn.connected(config(k, u64::MAX), b).unwrap();
    m.corroborate(&mut turn, &tunnel, assoc()).unwrap();
    assert_eq!(
        turn.reserve(Slot::Two, u64::MAX),
        Ok(Some(Work::Register(k)))
    );
    turn.attach(k, scope(k), &tunnel).unwrap();
    turn.registered(k, scope(k), u64::MAX).unwrap();
    let mut media = media(k);
    media.until_ns = u64::MAX;
    let expected = 10 + 2_000_000_000;
    assert!(
        matches!(turn.choice(Slot::Two,Destination::Ordinary,Some(media)),
                     Choice::Wifi{until_ns,..} if until_ns==expected)
    );
    let mut turn = s.turn(expected, f).unwrap();
    assert_eq!(
        turn.reserve(Slot::Two, u64::MAX),
        Ok(Some(Work::Release(k)))
    );
}

#[test]
fn closing_the_stream_invalidates_the_original_lane_even_across_owner_replacement() {
    let mut s = selector();
    let mut old = s.turn(10, frame()).unwrap();
    let (a, mut m) = established(&mut old, Slot::One);
    let mut replacement = Selector::new(nz(42));
    let (b, _monitor) = established(&mut replacement.turn(10, frame()).unwrap(), Slot::One);
    m.disconnect(&mut replacement);
    assert!(old.choice(Slot::One, Destination::Ordinary, Some(media(a))) == Choice::Hold);
    assert_eq!(old.reserve(Slot::One, 70), Ok(Some(Work::Release(a))));
    let fresh = replacement.turn(11, frame()).unwrap();
    assert!(
        matches!(fresh.choice(Slot::One,Destination::Ordinary,Some(media(b))),
                     Choice::Wifi { ticket,.. } if ticket == b)
    );
}

#[test]
fn same_daemon_association_cannot_authorize_both_sims() {
    for (ike, child) in [(6, 8), (6, 9), (7, 8)] {
        for retiring in [false, true] {
            let mut s = selector();
            let mut t = s.turn(10, frame()).unwrap();
            let (a, mut first) = established(&mut t, Slot::One);
            if retiring {
                first.disconnect(t.owner);
                assert_eq!(t.reserve(Slot::One, 50), Ok(Some(Work::Release(a))));
            }
            let (b, mut other) = begin(&mut t, Slot::Two);
            arm(&mut t, &mut other);
            let (tunnel, proof) = receipt(&mut t, b, &mut other, ike, child);
            assert_eq!(other.corroborate(&mut t, &tunnel, proof), Err(Error::Stale));
            assert_eq!(t.reserve(Slot::Two, 50), Ok(Some(Work::Release(b))));
            if !retiring {
                assert!(
                    matches!(t.choice(Slot::One,Destination::Ordinary,Some(media(a))),
                                 Choice::Wifi {ticket,..} if ticket==a)
                );
            }
        }
    }
}
