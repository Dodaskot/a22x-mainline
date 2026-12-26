// SPDX-License-Identifier: GPL-2.0-or-later
//! The dispatcher itself validates synthetic public responses. No grant,
//! secret, subscriber number, transport or CP confirmation is supplied.
use super::*;
use a22x_ims_registration::{
    dispatch::{
        client::{Action, Delivery, Event, EventKind, SECOND},
        Dispatcher, Outcome,
    },
    EndpointFields,
};

const WORKER: u64 = 20;
const HOME: &str = "00101";

fn scope(binding: Binding) -> Scope {
    Scope {
        binding,
        worker_epoch: WORKER,
        registration_epoch: 1,
    }
}

fn lane(b: Binding) -> Radio {
    match b.slot {
        Slot::One => Radio::PrimaryRaw {
            card: Status::Ready,
            registered: 8,
            act: 33,
        },
        Slot::Two => radio(sample(6, 33, 5).0),
    }
}

fn bearer(b: Binding) -> Session {
    session(if b.slot == Slot::One { 1 } else { 2 })
}

fn fields() -> InitialFields<'static> {
    InitialFields {
        user: "local",
        call_id: "reg@example.invalid",
        ids: ids(),
    }
}

fn leg(n: u32) -> Leg {
    Leg {
        sequence: n,
        branch: u64::from(n),
    }
}

fn publish(r: &mut Retained, b: Binding, s: Session, seq: u64) {
    let n = r.observe(b, WORKER, HOME, lane(b), Some(s)).unwrap();
    assert!(r.sent() != Some(n) && r.session(scope(b)).is_err());
    r.publish(
        n,
        Key {
            binding: b,
            serial: seq,
        },
        Some(WORKER + seq),
        Delivery::Written,
    )
    .unwrap();
    assert!(r.sent() == Some(n) && r.session(scope(b)) == Ok(s));
}

fn ready(b: Binding) -> Retained {
    let mut r = Retained::new(line(b), WORKER).unwrap();
    publish(&mut r, b, bearer(b), 1);
    r
}

fn prepare(b: Binding, kind: Kind, serial: u64) -> Output {
    Output::Prepare {
        key: Key {
            binding: b,
            serial: 40 + serial,
        },
        ticket: Ticket {
            owner: b,
            serial,
            kind,
        },
        session: bearer(b),
        requested: if kind == Kind::Withdraw { 0 } else { 7200 },
        deadline_ns: 240 * SECOND,
    }
}

#[test]
fn the_private_write_is_not_a_registration_and_an_identical_sample_is_not_written_twice() {
    for b in [ONE, TWO] {
        assert!(Retained::new(line(b), 0).is_err());
        let mut original = line(b);
        original.network(b, lane(b), Some(bearer(b))).unwrap();
        let mut r = Retained::new(original, WORKER).unwrap();
        assert!(r.sent().is_none() && r.session(scope(b)).is_err());
        publish(&mut r, b, bearer(b), 1);
        let mut writes = 1;
        for _ in 0..3 {
            r.suspend();
            assert!(r.session(scope(b)).is_err());
            let n = r
                .observe(b, WORKER, HOME, lane(b), Some(bearer(b)))
                .unwrap();
            if r.sent() != Some(n) {
                writes += 1;
            }
            assert!(r.session(scope(b)) == Ok(bearer(b)));
        }
        assert_eq!(writes, 1);
        let output = prepare(b, Kind::Initial, 1);
        let (_, i) = r
            .prepare(scope(b), &output, 1, leg(1), Some(fields()))
            .unwrap();
        let mut reg = Registration::new(b).unwrap();
        assert!(matches!(
            reg.prepare(&output, 1, leg(1), i),
            Ok(Input::Begin { paths: [7, 8], .. })
        ));
        assert!(reg.epoch().is_none() && r.continuation(scope(b), &reg, 1).is_err());
        assert!(r
            .prepare(scope(b), &output, 1, leg(1), Some(fields()))
            .is_err());
        assert!(r
            .prepare(scope(b), &prepare(b, Kind::Refresh, 2), 1, leg(3), None)
            .is_err());
    }
}

#[test]
fn no_receipt_reuse_across_workers_generations_home_width_or_lanes() {
    for (b, other) in [(ONE, TWO), (TWO, ONE)] {
        for (next, worker, home) in [
            (other, WORKER, HOME),
            (Binding { generation: 8, ..b }, WORKER, HOME),
            (b, WORKER + 1, HOME),
            (b, WORKER, "001001"), // identical padded domain
            (b, WORKER, "00102"),
        ] {
            let mut r = ready(b);
            assert!(matches!(
                r.observe(next, worker, home, lane(next), Some(bearer(b))),
                Err(Error::Stale)
            ));
            assert!(r.sent().is_none() && r.session(scope(b)).is_err());
            assert!(matches!(
                r.observe(b, WORKER, HOME, lane(b), Some(bearer(b))),
                Err(Error::Aborted)
            ));
        }
        let mut next = ready(other);
        assert!(next.session(scope(b)).is_err());
        assert!(next
            .prepare(
                scope(other),
                &prepare(b, Kind::Initial, 1),
                0,
                leg(1),
                Some(fields())
            )
            .is_err());
    }
}

#[test]
fn stale_mismatched_or_unknown_pipe_receipts_fence_the_retained_line() {
    for (b, other) in [(ONE, TWO), (TWO, ONE)] {
        for (owner, pipe, mm, delivery, wrong_sample) in [
            (b, 1, Some(22), Delivery::Written, false),
            (b, 2, Some(21), Delivery::Written, false),
            (b, 2, None, Delivery::Written, false),
            (other, 2, Some(22), Delivery::Written, false),
            (b, 2, Some(22), Delivery::Unknown, false),
            (b, 2, Some(22), Delivery::Written, true),
        ] {
            let mut r = ready(b);
            let mut n = r.observe(b, WORKER, HOME, lane(b), None).unwrap();
            if wrong_sample {
                n.session = Some(bearer(other));
            }
            assert!(r
                .publish(
                    n,
                    Key {
                        binding: owner,
                        serial: pipe
                    },
                    mm,
                    delivery
                )
                .is_err());
            assert!(r.sent().is_none() && r.session(scope(b)).is_err());
            assert!(r
                .observe(b, WORKER, HOME, lane(b), Some(bearer(b)))
                .is_err());
        }
        let mut r = ready(b);
        let n = r.sent().unwrap();
        assert!(r
            .publish(
                n,
                Key {
                    binding: b,
                    serial: 2
                },
                Some(22),
                Delivery::Written
            )
            .is_err());
    }
}

#[test]
fn a_new_secondary_card_or_changed_same_event_is_not_a_fresh_bearer() {
    let old = sample(6, 33, 5).1;
    for raw in [
        old.replace("run_ns=100", "run_ns=101"),
        old.replace("ps=6", "ps=2"),
        old.replace("ps_act=33", "ps_act=1"),
        old.replace("events=6", "events=7")
            .replace("card_event=3", "card_event=7"),
    ] {
        let mut r = ready(TWO);
        let s = Snapshot::parse(raw.as_bytes()).unwrap();
        assert!(matches!(
            r.observe(TWO, WORKER, HOME, radio(s), Some(bearer(TWO))),
            Err(Error::Stale)
        ));
        assert!(r.session(scope(TWO)).is_err());
    }
}

#[test]
fn initial_handoff_checks_owner_epoch_path_and_deadline_once() {
    for b in [ONE, TWO] {
        for i in 0..8 {
            let mut r = ready(b);
            let mut s = scope(b);
            let mut f = fields();
            let mut o = prepare(b, Kind::Initial, 1);
            let Output::Prepare {
                session,
                requested,
                deadline_ns,
                ..
            } = &mut o
            else {
                unreachable!()
            };
            match i {
                0 => s.worker_epoch += 1,
                1 => s.registration_epoch += 1,
                2 => f.ids.primary = 0,
                3 => f.ids.backup = Some(0),
                4 => *deadline_ns = 8,
                5 => *requested = 0,
                6 => *session = session_for_other(b),
                _ => s.binding.generation += 1,
            }
            assert!(r.prepare(s, &o, 8, leg(1), Some(f)).is_err());
        }
        let mut r = ready(b);
        let o = prepare(b, Kind::Initial, 1);
        assert!(r.prepare(scope(b), &o, 1, leg(1), None).is_err());
        assert!(r.prepare(scope(b), &o, 1, leg(1), Some(fields())).is_err());
    }
}

fn session_for_other(b: Binding) -> Session {
    bearer(if b.slot == Slot::One { TWO } else { ONE })
}

fn one(v: Vec<Output>) -> Output {
    let [o]: [Output; 1] = v
        .try_into()
        .unwrap_or_else(|_| panic!("expected a single effect"));
    o
}

fn confirmed(b: Binding, d: &mut Dispatcher, reg: &mut Registration, send: Output) -> Path {
    let sub = reg.submit(&send, 1).unwrap();
    let delivered = reg.delivery(sub.key, 1, Outcome::Confirmed).unwrap();
    assert!(d.step(b, 1, 0, delivered, &mut ()).unwrap().is_empty());
    sub.path
}

fn response(b: Binding, status: u16, sequence: u32) -> String {
    let local = bearer(b).local();
    format!("SIP/2.0 {status} Test\r\nVia: SIP/2.0/UDP [{local}]:6200;branch=z9hG4bK{sequence:x};rport=6200\r\nCall-ID: reg@example.invalid\r\nCSeq: {sequence} REGISTER\r\nContact: <sip:local@[{local}]:6200>;expires=120\r\nP-Associated-URI: <sip:public@example.invalid>\r\nService-Route: <sip:a.invalid;lr>\r\nContent-Length: 0\r\n\r\n")
}

// Use the real transaction and response validators through the initial
// handoff. No confirmation of CP readiness follows this public projection.
fn accepted(b: Binding) -> (Retained, Registration) {
    let mut r = ready(b);
    let mut reg = Registration::new(b).unwrap();
    let mut d = Dispatcher::new(b).unwrap();
    let worker = |kind| {
        Input::Worker(Event {
            binding: b,
            serial: None,
            kind,
        })
    };
    let _ = one(d.step(b, 1, 0, worker(EventKind::Ready), &mut ()).unwrap());
    let ticket = Ticket {
        owner: b,
        kind: Kind::Initial,
        serial: 1,
    };
    let exchange = worker(EventKind::Registration(Action::Exchange {
        ticket,
        session: bearer(b),
        requested: 7200,
        deadline_ns: 60 * SECOND,
    }));
    let o = one(d.step(b, 1, 0, exchange, &mut ()).unwrap());
    let (leg1, init) = r.prepare(scope(b), &o, 1, leg(1), Some(fields())).unwrap();
    let start = reg.prepare(&o, 1, leg1, init).unwrap();
    let send = one(d.step(b, 1, 0, start, &mut ()).unwrap());
    let path = confirmed(b, &mut d, &mut reg, send);
    let next = one(reg
        .respond(ticket, 1, path, &response(b, 401, 1), |i| {
            d.step(b, 1, 0, i, &mut ())
        })
        .unwrap());
    let protected = reg
        .protected(
            &next,
            1,
            9,
            leg(2),
            EndpointFields {
                client_port: 6100,
                proxy_port: 5100,
                server: "synthetic",
                naming: Default::default(),
            },
        )
        .unwrap();
    let send = one(d.step(b, 1, 0, protected, &mut ()).unwrap());
    let path = confirmed(b, &mut d, &mut reg, send);
    let _ = one(reg
        .respond(ticket, 1, path, &response(b, 200, 2), |i| {
            d.step(b, 1, 0, i, &mut ())
        })
        .unwrap());
    assert_eq!(reg.epoch(), Some(1));
    assert!(!d.online());
    (r, reg)
}

#[test]
fn the_accepted_peer_survives_unused_proxy_rotation_and_refresh_reuses_the_original_metadata() {
    for b in [ONE, TWO] {
        let (mut r, mut reg) = accepted(b);
        let s = scope(b);
        let initial = bearer(b);
        let changed = Session::new(initial.local(), ip(15), Some(initial.primary())).unwrap();
        publish(&mut r, b, changed, 2);
        assert!(r.session(s) == Ok(changed));
        assert!(r.continuation(s, &reg, 2) == Ok(initial));
        let refresh = prepare(b, Kind::Refresh, 3);
        let (next, fields) = r.prepare(s, &refresh, 2, leg(3), None).unwrap();
        assert!(fields.is_none());
        let input = reg.prepare(&refresh, 2, next, fields).unwrap();
        assert!(matches!(input, Input::Begin { paths: [9], .. }));
        assert!(reg.profile(b, 1, changed, 2).is_ok());
        assert!(r.prepare(s, &refresh, 2, next, None).is_err());
    }
}

#[test]
fn a_new_local_address_or_lost_selected_peer_does_not_inherit_the_registration() {
    for b in [ONE, TWO] {
        let (mut r, reg) = accepted(b);
        let s = scope(b);
        assert!(r.continuation(s, &reg, 1).is_ok());
        let wrong_peer = Session::new(bearer(b).local(), ip(15), Some(ip(11))).unwrap();
        publish(&mut r, b, wrong_peer, 2);
        assert!(r.continuation(s, &reg, 2).is_err());
        assert!(r
            .prepare(s, &prepare(b, Kind::Refresh, 3), 2, leg(3), None)
            .is_err());
        publish(&mut r, b, session_for_other(b), 3);
        assert!(r.continuation(s, &reg, 3).is_err());
        assert!(r
            .prepare(s, &prepare(b, Kind::Refresh, 4), 3, leg(4), None)
            .is_err());
    }
}

#[test]
fn a_live_lease_is_required_for_refresh_and_expiry_only_allows_exact_withdrawal() {
    for b in [ONE, TWO] {
        let (mut r, mut reg) = accepted(b);
        let s = scope(b);
        let until = reg.profile(b, 1, bearer(b), 1).unwrap().until_ns;
        assert!(r.continuation(s, &reg, until - 1).is_ok());
        assert!(r
            .prepare(s, &prepare(b, Kind::Refresh, 3), until, leg(3), None)
            .is_err());
        assert!(matches!(
            r.continuation(s, &reg, until),
            Err(Error::Timeout)
        ));
        let withdraw = prepare(b, Kind::Withdraw, 4);
        let (next, fields) = r.prepare(s, &withdraw, until, leg(4), None).unwrap();
        assert!(matches!(
            reg.prepare(&withdraw, until, next, fields),
            Ok(Input::Begin { paths: [9], .. })
        ));
    }
}

#[test]
fn a_publication_or_prior_lease_does_not_authorize_another_epoch_or_profile() {
    for b in [ONE, TWO] {
        let (mut r, reg) = accepted(b);
        let s = scope(b);
        for scope in [
            Scope {
                worker_epoch: WORKER + 1,
                ..s
            },
            Scope {
                registration_epoch: 2,
                ..s
            },
            Scope {
                binding: Binding { generation: 8, ..b },
                ..s
            },
        ] {
            assert!(r.session(scope).is_err());
            assert!(r.continuation(scope, &reg, 2).is_err());
        }
        assert!(r.continuation(s, &reg, 2).is_ok());
        let refresh = prepare(b, Kind::Refresh, 3);
        assert!(r.prepare(s, &refresh, 2, leg(3), Some(fields())).is_err());
        r.suspend();
        let same = r
            .observe(b, WORKER, HOME, lane(b), Some(bearer(b)))
            .unwrap();
        assert!(r.sent() == Some(same));
        assert!(r
            .prepare(s, &prepare(b, Kind::Refresh, 4), 3, leg(4), None)
            .is_err());

        // Recreate a separate worker with the other MNC width but the
        // same normalized domain, to expose a profile substitution.
        let other_home = "001001";
        let other_line = Line::new(b, other_home, Some(voice(other_home))).unwrap();
        let mut other = Retained::new(other_line, WORKER).unwrap();
        let n = other
            .observe(b, WORKER, other_home, lane(b), Some(bearer(b)))
            .unwrap();
        other
            .publish(
                n,
                Key {
                    binding: b,
                    serial: 1,
                },
                Some(21),
                Delivery::Written,
            )
            .unwrap();
        let _ = other
            .prepare(s, &prepare(b, Kind::Initial, 1), 1, leg(1), Some(fields()))
            .unwrap();
        assert!(matches!(other.continuation(s, &reg, 2), Err(Error::Stale)));
        assert!(other.sent().is_none());
    }
}
