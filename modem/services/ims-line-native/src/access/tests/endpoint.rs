// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use std::net::{IpAddr, Ipv6Addr};
use std::num::NonZeroU32;

const fn host(end: u16) -> IpAddr {
    IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, end))
}
const PEERS: [IpAddr; 2] = [host(2), host(3)];

pub(super) fn config(ticket: Ticket, until_ns: u64) -> Assigned<'static> {
    Assigned {
        ticket,
        child: nz(8),
        established_ns: 10,
        until_ns,
        authenticated: true,
        local: host(1),
        pcscf: &PEERS,
    }
}
pub(super) fn link(ticket: Ticket) -> Installed<'static> {
    Installed {
        ticket,
        child: nz(8),
        sampled_ns: 10,
        until_ns: 180,
        wlan_ifindex: NonZeroU32::new(5).unwrap(),
        tunnel_ifindex: NonZeroU32::new(7),
        enforced: true,
        local: host(1),
        protected_peers: &PEERS,
    }
}

#[test]
fn routed_receipt_and_grant_are_limited_independently() {
    for count in 1..=2 {
        let mut owner = selector();
        let mut turn = owner.turn(10, frame()).unwrap();
        let t = connect(&mut turn, Slot::One);
        let mut a = config(t, 90);
        a.pcscf = &PEERS[..count];
        let mut b = link(t);
        b.until_ns = 80;
        let flipped = [host(3), host(2)];
        b.protected_peers = if count == 2 {
            &flipped
        } else {
            &PEERS[..count]
        };
        let tunnel = turn.connected(a, b).unwrap();
        assert_eq!(turn.reserve(Slot::One, 50), Ok(Some(Work::Register(t))));
        let bound = turn.attach(t, scope(t), &tunnel).unwrap();
        assert!(turn.attach(t, scope(t), &tunnel).is_err());
        assert_eq!(bound.child, nz(8));
        assert_eq!(bound.ifindex.unwrap().get(), 7);
        assert!(IpAddr::V6(bound.session.local()) == host(1));
        assert!(IpAddr::V6(bound.session.primary()) == host(2));
        assert!(bound.session.backup().map(IpAddr::V6) == (count == 2).then_some(host(3)));
        turn.registered(t, scope(t), 110).unwrap();
        assert!(matches!(
            turn.choice(Slot::One, Destination::Ordinary, Some(media(t))),
            Choice::Wifi { until_ns: 80, .. }
        ));
        let short = Sample {
            until_ns: 15,
            ..frame()
        };
        let turn = owner.turn(11, short).unwrap();
        assert!(matches!(
            turn.choice(Slot::One, Destination::Ordinary, Some(media(t))),
            Choice::Wifi { until_ns: 15, .. }
        ));
    }
}

#[test]
fn partial_foreign_or_unprotected_configuration_is_rejected() {
    for bad in 0..21 {
        let mut owner = selector();
        let mut turn = owner.turn(10, frame()).unwrap();
        let t = connect(&mut turn, Slot::One);
        let other = connect(&mut turn, Slot::Two);
        let mut a = config(t, 90);
        let mut b = link(t);
        let peers = [host(2), host(3), host(4)];
        let repeated = [host(2), host(2)];
        match bad {
            0 => a.authenticated = false,
            1 => b.enforced = false,
            2 => b.ticket = other,
            3 => b.child = nz(9),
            4 => b.local = host(6),
            5 => b.tunnel_ifindex = Some(b.wlan_ifindex),
            6 => a.established_ns = 9,
            7 => b.sampled_ns = 11,
            8 => b.sampled_ns = 9,
            9 => a.until_ns = 10,
            10 => b.until_ns = 10,
            11 => a.pcscf = &[],
            12 => b.protected_peers = &[],
            13 => a.pcscf = &repeated,
            14 => b.protected_peers = &repeated,
            15 => b.protected_peers = &peers[1..],
            16 => a.pcscf = &peers[..1],
            17 => b.protected_peers = &peers[..1],
            18 => {
                a.pcscf = &peers;
                b.protected_peers = &peers;
            }
            19 => b.wlan_ifindex = NonZeroU32::new(8).unwrap(),
            _ => {
                a.local = host(2);
                b.local = host(2);
            }
        }
        assert!(turn.connected(a, b).is_err());
        assert!(turn.connected(config(t, 90), link(t)).is_err());
        assert_eq!(turn.reserve(Slot::One, 70), Ok(Some(Work::Release(t))));
        // The rejected slot cannot consume the other slot's reservation.
        turn.connected(config(other, 70), link(other)).unwrap();
    }
}

#[test]
fn no_ipv4_mapping_implicit_family_switch_or_non_unicast_peer() {
    for bad in [
        "::",
        "::1",
        "fe80::a",
        "ff02::1",
        "::ffff:192.0.2.1",
        "::192.0.2.1",
        "192.0.2.1",
    ]
    .map(|s| s.parse().unwrap())
    {
        for pos in 0..3 {
            let mut owner = selector();
            let mut turn = owner.turn(10, frame()).unwrap();
            let t = connect(&mut turn, Slot::One);
            let mut a = config(t, 90);
            let mut b = link(t);
            let mut peers = PEERS;
            if pos == 0 {
                a.local = bad;
                b.local = bad;
            } else {
                peers[pos - 1] = bad;
                a.pcscf = &peers;
                b.protected_peers = &peers;
            }
            assert!(turn.connected(a, b).is_err());
            assert_eq!(turn.reserve(Slot::One, 70), Ok(Some(Work::Release(t))));
        }
    }
}

#[test]
fn attach_is_one_shot_exact_and_rechecks_call_state() {
    for n in 0..7 {
        let mut owner = selector();
        let mut sample = frame();
        let mut turn = owner.turn(10, sample).unwrap();
        let t = connect(&mut turn, Slot::One);
        let other = connect(&mut turn, Slot::Two);
        let own_tunnel = turn.connected(config(t, 100), link(t)).unwrap();
        let other_tunnel = turn.connected(config(other, 100), link(other)).unwrap();
        assert_eq!(turn.reserve(Slot::One, 40), Ok(Some(Work::Register(t))));
        let mut s = scope(t);
        match n {
            0 => s.worker_epoch = 0,
            1 => s.registration_epoch = 0,
            2 => s.binding = other.binding(),
            3 => sample.calls = Calls::Busy,
            4 => sample.calls = Calls::Unknown,
            5 => sample.lines[0].as_mut().unwrap().cellular = Cellular::Unknown,
            _ => (),
        }
        let mut turn = owner.turn(11, sample).unwrap();
        assert!(turn
            .attach(t, s, if n == 6 { &other_tunnel } else { &own_tunnel })
            .is_err());
        assert!(turn.registered(t, scope(t), 100).is_err());
        if n == 6 {
            assert_eq!(turn.reserve(Slot::Two, 40), Ok(Some(Work::Register(other))));
            turn.attach(other, scope(other), &other_tunnel).unwrap();
            turn.registered(other, scope(other), 80).unwrap();
            assert!(
                matches!(turn.choice(Slot::Two, Destination::Ordinary, Some(media(other))),
                       Choice::Wifi { ticket, .. } if ticket == other)
            );
        }
        assert_eq!(
            owner.turn(12, frame()).unwrap().reserve(Slot::One, 60),
            Ok(Some(Work::Release(t)))
        );
    }
}
