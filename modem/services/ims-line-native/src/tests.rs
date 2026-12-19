// SPDX-License-Identifier: GPL-2.0-or-later
//! Synthetic PLMNs, documentation addresses and dummy match tokens only.
use super::*;
use a22x_ims_registration::{
    dispatch::{adapters::worker::session::packet_lte, Input, Key, Ticket},
    Leg, Registration,
};
use std::net::Ipv6Addr;

mod retained;

const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};
const ALIAS: &str = "unused 2001:db8::a 2001:db8::b";
const BOTH:&str="20010db8000000000000000000000001 01 40 00 80 a22x1\n20010db8000000000000000000000002 02 40 00 80 a22x2\n";

fn ip(n: u16) -> Ipv6Addr {
    Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, n)
}
fn session(n: u16) -> Session {
    Session::new(ip(n), ip(10), Some(ip(11))).unwrap()
}
fn ids() -> Ids {
    Ids {
        primary: 7,
        backup: Some(8),
    }
}
fn voice(plmn: &str) -> VoiceRow<'_> {
    VoiceRow {
        plmn,
        secure_client_port: 6100,
        secure_server_port: 6200,
        ringing_timer: 71,
        ringback_timer: 72,
        subscriber_timer: 730,
    }
}
fn line(owner: Binding) -> Line {
    Line::new(owner, "00101", Some(voice("00101"))).unwrap()
}
fn sample(ps: u8, act: u8, event: u64) -> (Snapshot, String) {
    // The circuit report advertises LTE even when PS is on another RAT.
    let raw=format!("version=2 run_ns=100 channel=195 boundary=1 card_event=3 cs_event=4 ps_event={event} epoch=1 events=6 status=READY cs=2 ps={ps} cs_act=33 ps_act={act}\n");
    (Snapshot::parse(raw.as_bytes()).unwrap(), raw)
}
fn radio(s: Snapshot) -> Radio {
    Radio::Secondary {
        card: s.key(),
        sample: s,
    }
}
fn primary() -> Radio {
    Radio::Primary {
        card: Status::Ready,
        packet: 2,
        access: 1 << 14,
    }
}
fn offer(owner: Binding, session: Session) -> Output {
    Output::Prepare {
        key: Key {
            binding: owner,
            serial: 8,
        },
        ticket: Ticket {
            owner,
            serial: 9,
            kind: Kind::Initial,
        },
        session,
        requested: 7200,
        deadline_ns: 1000,
    }
}

#[test]
fn exact_home_key_and_port_timer_order_for_both_slots() {
    for b in [ONE, TWO] {
        let l = line(b);
        assert!(l.binding() == b && l.domain() == "ims.mnc001.mcc001.3gppnetwork.org");
        let p = l.policy();
        assert!(p.from_profile);
        assert!(
            (p.client, p.server, p.ringing, p.ringback, p.subscription)
                == (6100, 6200, 71, 72, 730)
        );
        let long = Line::new(b, "001001", Some(voice("00101"))).unwrap();
        // Both keys yield the same padded domain, but do not share a row.
        assert!(long.domain() == l.domain() && long.policy() == VoicePolicy::default());
        let other = Line::new(b, "001123", None).unwrap();
        assert!(other.domain() == "ims.mnc123.mcc001.3gppnetwork.org");
        assert!(other.policy() == VoicePolicy::default());
    }
}

#[test]
fn bad_home_or_generation_fails_and_bad_rows_use_core_defaults() {
    for home in [
        "",
        "0010",
        "00101 ",
        "0010000",
        "001ab",
        "00\n01",
        "００１０１",
    ] {
        assert!(matches!(
            Line::new(ONE, home, None),
            Err(Error::InvalidArgs)
        ));
    }
    assert!(matches!(
        Line::new(
            Binding {
                generation: 0,
                ..ONE
            },
            "00101",
            None
        ),
        Err(Error::Stale)
    ));
    for row in [
        VoiceRow {
            secure_server_port: 6110,
            ..voice("00101")
        },
        VoiceRow {
            secure_client_port: 5050,
            ..voice("00101")
        },
        VoiceRow {
            secure_server_port: 5060,
            ..voice("00101")
        },
        VoiceRow {
            secure_client_port: 65526,
            ..voice("00101")
        },
        VoiceRow {
            ringing_timer: 19,
            ..voice("00101")
        },
        VoiceRow {
            ringback_timer: 301,
            ..voice("00101")
        },
        VoiceRow {
            subscriber_timer: 604801,
            ..voice("00101")
        },
        VoiceRow {
            subscriber_timer: i64::MIN,
            ..voice("00101")
        },
    ] {
        assert!(Line::new(ONE, "00101", Some(row)).unwrap().policy() == VoicePolicy::default());
    }
}

#[test]
fn primary_driver_fields_match_worker_and_mm_keeps_lte_with_scg() {
    let mut l = line(ONE);
    for registered in [0, 4, 8, 12] {
        for act in [0, 1, 2, 3, 33, 34, 255] {
            let raw = format!("registered={registered} domain=3 state=6 act={act}\n");
            let r = Radio::PrimaryRaw {
                card: Status::Ready,
                registered,
                act,
            };
            let n = l.network(ONE, r, Some(session(1))).unwrap();
            assert_eq!(n.lte, packet_lte(Slot::One, &raw));
            assert!(n.session == Some(session(1)));
        }
    }
    for (packet, access, lte) in [
        (0, 1 << 14, false),
        (1, 1 << 14, false),
        (2, 0, false),
        (2, 1 << 15, false),
        (2, 1 << 14, true),
        (2, (1 << 14) | (1 << 15), true),
    ] {
        let n = l
            .network(
                ONE,
                Radio::Primary {
                    card: Status::Ready,
                    packet,
                    access,
                },
                None,
            )
            .unwrap();
        assert!(n.lte == lte && n.session.is_none());
    }
    assert!(l
        .network(
            ONE,
            Radio::PrimaryRaw {
                card: Status::Ready,
                registered: 9,
                act: 33
            },
            None
        )
        .is_err());
    assert!(l
        .network(
            ONE,
            Radio::Primary {
                card: Status::Ready,
                packet: 3,
                access: 0
            },
            None
        )
        .is_err());
}

#[test]
fn secondary_packet_must_be_current_even_with_cs_lte() {
    let mut l = line(TWO);
    for ps in [0, 1, 2, 3, 5, 6, 7, 255] {
        for act in [0, 1, 2, 3, 33, 34, 255] {
            let (s, raw) = sample(ps, act, 5);
            let n = l.network(TWO, radio(s), Some(session(2))).unwrap();
            assert_eq!(n.lte, packet_lte(Slot::Two, &raw));
            assert!(n.session == Some(session(2)));
        }
    }
    let (old, raw) = sample(2, 33, 2);
    assert!(packet_lte(Slot::Two, &raw));
    assert!(!l.network(TWO, radio(old), None).unwrap().lte);
    let no_ps=Snapshot::parse(b"version=2 run_ns=100 channel=195 boundary=1 card_event=3 cs_event=4 ps_event=0 epoch=1 events=6 status=READY cs=2 ps=-1 cs_act=33 ps_act=-1\n").unwrap();
    assert!(!l.network(TWO, radio(no_ps), None).unwrap().lte);
}

#[test]
fn stale_witness_wrong_lane_and_changed_binding_invalidate_eligibility() {
    let mut l = line(TWO);
    let s = sample(6, 33, 5).0;
    for card in [
        CardKey {
            run_ns: 101,
            ..s.key()
        },
        CardKey {
            epoch: 3,
            ..s.key()
        },
        CardKey {
            card_event: 4,
            ..s.key()
        },
    ] {
        assert!(l.network(TWO, radio(s), Some(session(2))).unwrap().lte);
        assert!(matches!(
            l.network(TWO, Radio::Secondary { card, sample: s }, Some(session(2))),
            Err(Error::Stale)
        ));
        assert!(matches!(
            l.initial(&offer(TWO, session(2)), "test", "call", ids()),
            Err(Error::Stale)
        ));
    }
    assert!(l.network(TWO, primary(), None).is_err());
    assert!(l.network(ONE, primary(), None).is_err());
    assert!(l
        .network(
            Binding {
                generation: 8,
                ..TWO
            },
            radio(s),
            None
        )
        .is_err());
    assert!(line(ONE).network(ONE, radio(s), None).is_err());
}

#[test]
fn shared_address_snapshot_stays_on_requested_slot() {
    let mut a = line(ONE);
    let mut b = line(TWO);
    let n = a.snapshot(ONE, primary(), Some(ALIAS), Some(BOTH)).unwrap();
    let m = b
        .snapshot(TWO, radio(sample(6, 33, 5).0), Some(ALIAS), Some(BOTH))
        .unwrap();
    assert!(n.lte && m.lte && n.session == Some(session(1)) && m.session == Some(session(2)));
    for (alias, rows) in [
        (None, Some(BOTH)),
        (Some(ALIAS), None),
        (Some("local :: ::1"), Some(BOTH)),
        (
            Some(ALIAS),
            Some("20010db8000000000000000000000002 02 40 00 80 a22x2"),
        ),
        (
            Some(ALIAS),
            Some("20010db8000000000000000000000001 01 40 20 80 a22x1"),
        ),
    ] {
        let missing = a.snapshot(ONE, primary(), alias, rows).unwrap();
        assert!(missing.lte && missing.session.is_none());
        assert!(a
            .initial(&offer(ONE, session(1)), "test", "call", ids())
            .is_err());
    }
}

#[test]
fn short_cs_excursion_preserves_bearer_but_removal_withdraws_it() {
    let mut l = line(ONE);
    let offer = offer(ONE, session(1));
    let live = Some(session(1));
    assert!(l.network(ONE, primary(), live).unwrap().lte);
    let cs = Radio::PrimaryRaw {
        card: Status::Ready,
        registered: 4,
        act: 1,
    };
    let temp = l.network(ONE, cs, live).unwrap();
    assert!(!temp.lte && temp.session == live);
    assert!(l.initial(&offer, "test", "call", ids()).is_err());
    let missing = Radio::Primary {
        card: Status::Absent,
        packet: 2,
        access: 1 << 14,
    };
    let absent = l.network(ONE, missing, live).unwrap();
    assert!(!absent.lte && absent.session.is_none());
    let blocked=Snapshot::parse(b"version=2 run_ns=100 channel=195 boundary=3 card_event=3 cs_event=0 ps_event=0 epoch=1 events=3 status=PIN_REQUIRED cs=-1 ps=-1 cs_act=-1 ps_act=-1\n").unwrap();
    let n = line(TWO)
        .network(TWO, radio(blocked), Some(session(2)))
        .unwrap();
    assert!(n == Network::default());
}

#[test]
fn existing_registration_accepts_each_exact_projection() {
    for (owner, current, radio) in [
        (ONE, session(1), primary()),
        (TWO, session(2), radio(sample(6, 33, 5).0)),
    ] {
        let mut line = line(owner);
        let mut registration = Registration::new(owner).unwrap();
        let network = line.network(owner, radio, Some(current)).unwrap();
        assert!(network.lte);
        let output = offer(owner, network.session.unwrap());
        let init = line
            .initial(&output, "test-user", "synthetic-call", ids())
            .unwrap();
        assert!(
            init.home == "00101" && init.profile.owner == owner && init.profile.user == "test-user"
        );
        assert!(init.profile.call_id == "synthetic-call" && init.profile.policy.from_profile);
        assert!(init.paths.len() == 2 && init.paths[0].id == 7 && init.paths[1].id == 8);
        assert!(init.paths[0].peer == ip(10) && init.paths[1].peer == ip(11));
        let input = registration
            .prepare(
                &output,
                1,
                Leg {
                    sequence: 1,
                    branch: 17,
                },
                Some(init),
            )
            .unwrap();
        assert!(matches!(input, Input::Begin { paths: [7, 8], .. }));
        assert!(registration
            .ticket()
            .is_some_and(|t| t.owner == owner && t.serial == 9));
    }
}

#[test]
fn initial_requires_the_current_session_and_matching_ticket() {
    let mut l = line(ONE);
    let output = offer(ONE, session(1));
    assert!(l.initial(&output, "test", "call", ids()).is_err());
    l.network(ONE, primary(), Some(session(1))).unwrap();
    for other in [
        session(2),
        Session::new(ip(1), ip(11), Some(ip(10))).unwrap(),
        Session::new(ip(1), ip(10), Some(ip(12))).unwrap(),
    ] {
        assert!(matches!(
            l.initial(&offer(ONE, other), "test", "call", ids()),
            Err(Error::Stale)
        ));
    }
    for kind in [Kind::Refresh, Kind::Withdraw, Kind::Confirm] {
        let mut not_initial = offer(ONE, session(1));
        if let Output::Prepare { ticket, .. } = &mut not_initial {
            ticket.kind = kind;
        }
        assert!(matches!(
            l.initial(&not_initial, "test", "call", ids()),
            Err(Error::WrongState)
        ));
    }
    for i in 0..4 {
        let mut stale = offer(ONE, session(1));
        if let Output::Prepare { ticket, key, .. } = &mut stale {
            match i {
                0 => key.binding = TWO,
                1 => ticket.owner.generation += 1,
                2 => key.serial = 0,
                _ => ticket.serial = 0,
            }
        }
        assert!(matches!(
            l.initial(&stale, "test", "call", ids()),
            Err(Error::Stale)
        ));
    }
    let protected = Output::Protected {
        key: Key {
            binding: ONE,
            serial: 8,
        },
        ticket: Ticket {
            owner: ONE,
            serial: 9,
            kind: Kind::Initial,
        },
        deadline_ns: 1000,
    };
    assert!(matches!(
        l.initial(&protected, "test", "call", ids()),
        Err(Error::WrongState)
    ));
}

#[test]
fn each_advertised_proxy_needs_its_own_handle() {
    let mut l = line(ONE);
    l.network(ONE, primary(), Some(session(1))).unwrap();
    let both = offer(ONE, session(1));
    for backup in [None, Some(7)] {
        assert!(matches!(
            l.initial(&both, "test", "call", Ids { primary: 7, backup }),
            Err(Error::InvalidArgs)
        ));
    }
    let single = l
        .snapshot(
            ONE,
            primary(),
            Some("unused 2001:db8::a 2001:db8::a"),
            Some(BOTH),
        )
        .unwrap();
    let one = offer(ONE, single.session.unwrap());
    assert!(l.initial(&one, "test", "call", ids()).is_err());
    let init = l
        .initial(
            &one,
            "test",
            "call",
            Ids {
                primary: 71,
                backup: None,
            },
        )
        .unwrap();
    assert!(init.paths.len() == 1 && init.paths[0].id == 71 && init.paths[0].peer == ip(10));
}

#[test]
fn transaction_deadline_and_token_validation_stay_in_registration() {
    for (now, user, call) in [
        (1000, "test", "call"),
        (1, "bad\nuser", "call"),
        (1, "test", "bad\ncall"),
    ] {
        let mut l = line(ONE);
        let o = offer(ONE, session(1));
        l.network(ONE, primary(), Some(session(1))).unwrap();
        let init = l.initial(&o, user, call, ids()).unwrap();
        let mut r = Registration::new(ONE).unwrap();
        assert!(r
            .prepare(
                &o,
                now,
                Leg {
                    sequence: 1,
                    branch: 17
                },
                Some(init)
            )
            .is_err());
        assert!(r.ticket().is_none());
    }
}
