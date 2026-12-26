// SPDX-License-Identifier: GPL-2.0-or-later
//! A second caller who cannot be presented leaves exactly one record on the
//! line which was called. The conversation on the other line never changes.
mod support;
use support::*;

const EPOCH: u64 = 17;
const RING: &[u8] = &[2, 2, 3];
const EMPTY: &[u8] = &[2, 6, 2, 0];
const ACTIVE: &[u8] = &[2, 6, 2, 1, 0, 0, 7, 1, 1, 0, 0, 0];
const ROW: &[u8] = &[
    2, 6, 2, 1, 0, 0, 9, 2, 5, 0, 4, 0x10, b'5', b'5', b'5', b'5',
];
const NUMBER: &str = "+5555";

fn end(ident: u8) -> [u8; 7] {
    [2, 5, 3, 0, 0, ident, 4]
}

/// A talks (or dials) on one line. The returned rig addresses the other.
fn conversation(a: Binding, b: Binding, ims: bool, active: bool) -> (Rig, Id, Option<u64>) {
    let mut r = Rig::new(b, false);
    r.epoch = Some(EPOCH);
    r.online();
    r.owner = a;
    let (id, dial) = if ims {
        r.online();
        let (id, serial) = r.dial();
        (id, Some(serial))
    } else {
        let id = r.draft();
        let t = ticket(r.req(R::Start(id)).unwrap());
        let _ = r.cs_write(t);
        (id, None)
    };
    if active {
        if let Some(serial) = dial {
            let _ = r.out(serial, CallEvent::Active);
        } else {
            let _ = r.frame(1, ACTIVE).unwrap();
        }
    }
    r.b.drain().for_each(drop);
    r.owner = b;
    (r, id, dial)
}

fn each(mut check: impl FnMut(Binding, Binding, bool, bool)) {
    for (a, b) in [(ONE, TWO), (TWO, ONE)] {
        for ims in [false, true] {
            for active in [false, true] {
                check(a, b, ims, active);
            }
        }
    }
}

/// An unanswered call gives way to this caller instead: dial_yields.rs.
fn talks(mut check: impl FnMut(Binding, Binding, bool)) {
    each(|a, b, ims, active| {
        if active {
            check(a, b, ims);
        }
    });
}

fn incoming(r: &mut Rig, number: Option<&str>) -> Update<'static> {
    r.send(E::Incoming(number.map(str::to_owned)))
}

fn none(u: Update<'_>) {
    assert!(u.missed.is_none());
}

fn one(u: Update<'_>, owner: Binding, number: &str) {
    assert!(u.announce == [None; 2] && u.intent.is_none() && !u.audio_changed);
    assert!(u.cancel_tones.is_none() && u.cs_transitions == [None; 2]);
    let seen = u.missed.expect("one missed caller");
    assert_eq!((seen.owner, seen.number.as_str()), (owner, number));
}

fn untouched(r: &mut Rig, a: Binding, id: Id, active: bool) {
    let phase = if active {
        Phase::Active
    } else {
        Phase::Dialing
    };
    assert_eq!(r.state(id), phase);
    assert_eq!(r.s.current_call(&r.b, a), Ok(Some(id)));
    assert_eq!(r.s.active(&r.b), active.then_some((a, id)));
    assert!(r.b.unresolved().is_none() && !r.s.closing() && !r.s.switching());
    assert_eq!(r.b.drain().count(), 0);
}

fn busy(r: &mut Rig) -> Token {
    token(r.req(Request::Automatic(Automatic::Busy)).unwrap())
}

fn hang_up(r: &mut Rig, a: Binding, id: Id, dial: Option<u64>, seq: u64) {
    let b = std::mem::replace(&mut r.owner, a);
    if let Some(serial) = dial {
        let kind = E::Outgoing {
            dial: serial,
            event: CallEvent::Ended("remote".into()),
        };
        let _ = r.worker(Some(id), N::Voice(kind), Some(serial)).unwrap();
    } else {
        let _ = r.frame(seq, &end(7)).unwrap();
    }
    assert_eq!(r.state(id), Phase::Ended);
    r.owner = b;
}

#[test]
fn a_refused_worker_caller_is_missed_once_on_the_called_line() {
    talks(|a, b, ims| {
        let active = true;
        for outcome in [Outcome::Confirmed, Outcome::Unknown] {
            let (mut r, id, _) = conversation(a, b, ims, active);
            none(incoming(&mut r, None));
            none(incoming(&mut r, Some(NUMBER)));
            none(incoming(&mut r, Some("+66")));
            let t = busy(&mut r);
            none(incoming(&mut r, Some("+77")));
            assert!(matches!(r.start(t), ims::Command::Busy));
            one(r.finish(t, outcome), b, NUMBER);
            untouched(&mut r, a, id, active);
            if outcome == Outcome::Confirmed {
                none(
                    r.worker(None, N::Voice(E::Ended("busy".into())), Some(t.serial))
                        .unwrap(),
                );
                // The next caller is a new record.
                none(incoming(&mut r, None));
                let t = busy(&mut r);
                let _ = r.start(t);
                one(r.finish(t, outcome), b, "");
            }
            untouched(&mut r, a, id, active);
        }
    });
}

#[test]
fn a_hidden_forwarded_caller_keeps_the_plain_number() {
    each(|a, b, ims, active| {
        let (mut r, id, _) = conversation(a, b, ims, active);
        none(incoming(&mut r, None));
        // The number comes with a repeated report, then with the first one.
        none(incoming(&mut r, Some("+5555;forwarded")));
        one(r.send(E::Ended("cancel".into())), b, NUMBER);
        let u = incoming(&mut r, Some("+5555;forwarded"));
        assert_eq!(u.forwarded, None);
        none(u);
        one(r.send(E::Ended("cancel".into())), b, NUMBER);
        untouched(&mut r, a, id, active);
    });
}

#[test]
fn a_caller_who_leaves_before_busy_is_missed_once() {
    each(|a, b, ims, active| {
        let (mut r, id, _) = conversation(a, b, ims, active);
        none(incoming(&mut r, Some(NUMBER)));
        one(r.send(E::Ended("cancel".into())), b, NUMBER);
        assert!(r.req(Request::Automatic(Automatic::Busy)).is_err());
        untouched(&mut r, a, id, active);
    });
}

#[test]
fn an_unwritten_busy_keeps_the_caller_until_the_end_or_a_normal_ring() {
    talks(|a, b, ims| {
        let active = true;
        for rings_again in [false, true] {
            let (mut r, id, dial) = conversation(a, b, ims, active);
            none(incoming(&mut r, Some(NUMBER)));
            let t = busy(&mut r);
            none(r.finish(t, Outcome::Rejected));
            untouched(&mut r, a, id, active);
            if !rings_again {
                one(r.send(E::Ended("cancel".into())), b, NUMBER);
                untouched(&mut r, a, id, active);
                continue;
            }
            hang_up(&mut r, a, id, dial, 2);
            let u = incoming(&mut r, Some(NUMBER));
            let ringing = u.announce[0].unwrap();
            none(u);
            assert_eq!(r.state(ringing), Phase::Incoming);
            // Its end belongs to the presented object only.
            let n = ims::Notice {
                binding: b,
                serial: None,
                operation: None,
                kind: N::Voice(E::Ended("cancel".into())),
            };
            none(
                r.s.observe_worker(&mut r.b, b, r.now, EPOCH, Some(ringing), &n)
                    .unwrap(),
            );
            assert_eq!(r.why(ringing), Reason::Ended);
        }
    });
}

#[test]
fn a_lost_worker_leaves_the_record_and_a_replaced_card_does_not() {
    talks(|a, b, ims| {
        let active = true;
        for taken in [None, Some(false), Some(true)] {
            let (mut r, id, _) = conversation(a, b, ims, active);
            none(incoming(&mut r, Some(NUMBER)));
            if let Some(start) = taken {
                let t = busy(&mut r);
                if start {
                    let _ = r.start(t);
                }
            }
            let u = r
                .notice(
                    N::Withdraw(E::Exited {
                        code: Some(1),
                        signal: None,
                        planned: false,
                    }),
                    None,
                )
                .unwrap();
            let seen = u.missed.expect("one missed caller");
            assert_eq!((seen.owner, seen.number.as_str()), (b, NUMBER));
            assert_eq!(r.state(id) == Phase::Active, active);
        }
        let (mut r, ..) = conversation(a, b, ims, active);
        none(incoming(&mut r, Some(NUMBER)));
        assert!(r.s.interrupt(b).is_none());
        let next = Binding {
            generation: b.generation + 1,
            ..b
        };
        r.b.update_line(Line {
            owner: next,
            state: LineState::Home,
        })
        .unwrap();
        r.s.seed(next, 0).unwrap();
        r.owner = next;
        none(r.frame(1, &end(9)).unwrap());
    });
}

#[test]
fn a_circuit_caller_is_missed_once_after_its_own_end() {
    each(|a, b, ims, active| {
        for (listed, last) in [
            (false, &end(9)[..]),
            (true, &end(9)[..]),
            (true, EMPTY),
            (false, EMPTY),
        ] {
            let (mut r, id, _) = conversation(a, b, ims, active);
            let mut seq = 0;
            let mut frame = |r: &mut Rig, bytes: &[u8]| {
                seq += 1;
                r.frame(seq, bytes).unwrap()
            };
            none(frame(&mut r, EMPTY));
            none(frame(&mut r, &end(9)));
            none(frame(&mut r, RING));
            none(frame(&mut r, RING));
            if listed {
                none(frame(&mut r, ROW));
                none(frame(&mut r, RING));
                // Another leg's end is not this caller's end.
                none(frame(&mut r, &end(8)));
            }
            untouched(&mut r, a, id, active);
            one(frame(&mut r, last), b, if listed { NUMBER } else { "" });
            none(frame(&mut r, last));
            none(frame(&mut r, EMPTY));
            untouched(&mut r, a, id, active);
            none(frame(&mut r, ROW));
            one(frame(&mut r, &end(9)), b, NUMBER);
            untouched(&mut r, a, id, active);
        }
    });
}

#[test]
fn a_circuit_caller_who_outlasts_the_conversation_rings_or_is_missed() {
    each(|a, b, ims, active| {
        for (rings_again, listed) in [(false, false), (true, false), (true, true)] {
            let (mut r, id, dial) = conversation(a, b, ims, active);
            none(r.frame(1, RING).unwrap());
            none(r.frame(2, ROW).unwrap());
            hang_up(&mut r, a, id, dial, 2);
            if rings_again {
                // The object exists before its announcement. Its end must not
                // also produce a record of the hidden attempt.
                none(r.frame(3, RING).unwrap());
                let ringing =
                    r.b.objects()
                        .find(|o| matches!(o.state, State::Call(Phase::Incoming, _)))
                        .unwrap();
                assert_eq!(ringing.owner, b);
                let ringing = ringing.id;
                if listed {
                    let u = r.frame(4, ROW).unwrap();
                    assert_eq!(u.announce[0], Some(ringing));
                    none(u);
                }
                none(r.frame(5, &end(9)).unwrap());
                assert_eq!(r.state(ringing), Phase::Ended);
                none(r.frame(6, EMPTY).unwrap());
            } else {
                let u = r.frame(3, &end(9)).unwrap();
                let seen = u.missed.expect("one missed caller");
                assert_eq!((seen.owner, seen.number.as_str()), (b, NUMBER));
                none(r.frame(4, &end(9)).unwrap());
            }
        }
    });
}

#[test]
fn a_worker_caller_on_the_line_of_a_circuit_call_is_missed_too() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        r.epoch = Some(EPOCH);
        let id = r.draft();
        let t = ticket(r.req(R::Start(id)).unwrap());
        let _ = r.cs_write(t);
        let _ = r.frame(1, ACTIVE).unwrap();
        r.online();
        r.b.drain().for_each(drop);
        let u = incoming(&mut r, Some(NUMBER));
        assert_eq!(u.automatic, Some(Automatic::Busy));
        assert!(u.peer_collision.is_none());
        none(u);
        let t = busy(&mut r);
        let _ = r.start(t);
        one(r.finish(t, Outcome::Confirmed), owner, NUMBER);
        assert_eq!(r.state(id), Phase::Active);
        assert_eq!(r.b.drain().count(), 0);
    }
}
