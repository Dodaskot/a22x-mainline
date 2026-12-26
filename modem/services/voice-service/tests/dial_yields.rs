// SPDX-License-Identifier: GPL-2.0-or-later
//! A caller on one SIM while the other SIM has an unanswered outgoing call.
//! In-memory events only. The order of the phone's own Android is the measure.
mod support;
use a22x_telephony::backend::Direction;
use support::*;

const EPOCH: u64 = 17;

fn bench(dialing: Binding, called: Binding, number: &str) -> (Rig, Id, u64) {
    let mut r = Rig::new(called, false);
    r.epoch = Some(EPOCH);
    r.online();
    r.owner = dialing;
    r.online();
    let id = r.req(R::Create(number)).unwrap().created.unwrap();
    let t = token(r.req(R::Start(id)).unwrap());
    let _ = r.write(t);
    r.owner = called;
    r.b.drain().for_each(drop);
    (r, id, t.serial)
}

fn settle(r: &mut Rig) -> Update<'static> {
    let owner = r.owner;
    r.s.settle_deferred(&mut r.b, owner, r.now).unwrap()
}

/// The daemon ends the asked call through the ordinary Hangup.
fn end(r: &mut Rig, dial: Yielding) {
    let called = std::mem::replace(&mut r.owner, dial.owner);
    let t = token(r.req(R::Hangup(dial.id)).unwrap());
    let _ = r.write(t);
    r.owner = called;
}

fn orders(check: impl Fn(Binding, Binding)) {
    check(ONE, TWO);
    check(TWO, ONE);
}

#[test]
fn an_unanswered_call_ends_and_the_caller_rings() {
    orders(|dialing, called| {
        for ringing in [false, true] {
            let (mut r, dial, serial) = bench(dialing, called, "+55 55");
            if ringing {
                r.owner = dialing;
                let _ = r.out(serial, CallEvent::Ringing);
                r.owner = called;
                assert_eq!(r.state(dial), Phase::Alerting);
            }
            let u = r.send(E::Incoming(Some("+555".into())));
            assert_eq!(
                u.yielding,
                Some(Yielding {
                    owner: dialing,
                    id: dial
                })
            );
            assert!(u.automatic.is_none() && u.missed.is_none() && u.announce == [None; 2]);
            // Not before the attempt is over, and never a second request.
            assert!(settle(&mut r).announce == [None; 2] && r.s.defers(called));
            assert!(r.send(E::Incoming(Some("+555".into()))).yielding.is_none());
            end(&mut r, u.yielding.unwrap());
            assert_eq!((r.state(dial), r.why(dial)), (Phase::Ended, Reason::Ended));
            let mut u = settle(&mut r);
            let id =
                r.s.take_worker_announcement(&r.b, called, EPOCH, &mut u)
                    .unwrap()
                    .unwrap();
            let call = r.b.object(id).unwrap();
            assert_eq!((call.owner, call.direction), (called, Direction::Incoming));
            assert_eq!(call.number, "+555");
            assert_eq!(r.state(id), Phase::Incoming);
            assert!(!r.s.defers(called) && settle(&mut r).announce == [None; 2]);
            // The end of the attempt arrives late and touches nothing.
            r.owner = dialing;
            let late = E::Outgoing {
                dial: serial,
                event: CallEvent::Ended("local".into()),
            };
            let _ = r.worker(Some(dial), N::Voice(late), Some(serial)).unwrap();
            r.owner = called;
            let t = token(r.req(R::Answer(id)).unwrap());
            let _ = r.start(t);
            let _ = r.finish(t, Outcome::Confirmed);
            let _ = r
                .worker(Some(id), N::Voice(E::Active), Some(t.serial))
                .unwrap();
            assert_eq!(r.s.active(&r.b), Some((called, id)));
        }
    });
}

#[test]
fn an_answer_that_was_faster_keeps_its_conversation() {
    orders(|dialing, called| {
        let (mut r, dial, serial) = bench(dialing, called, "+55 55");
        let u = r.send(E::Incoming(None));
        assert!(u.yielding.is_some());
        r.owner = dialing;
        let _ = r.out(serial, CallEvent::Active);
        r.owner = called;
        let u = settle(&mut r);
        assert_eq!(u.automatic, Some(Automatic::Busy));
        assert!(u.announce == [None; 2] && !r.s.defers(called));
        assert_eq!(r.s.active(&r.b), Some((dialing, dial)));
        assert!(settle(&mut r).automatic.is_none(), "Busy once");
        let busy = token(r.req(Request::Automatic(Automatic::Busy)).unwrap());
        assert_eq!(busy.binding, called);
    });
}

#[test]
fn a_call_that_cannot_be_ended_leaves_busy_and_one_record() {
    orders(|dialing, called| {
        let (mut r, dial, _) = bench(dialing, called, "+55 55");
        let u = r.send(E::Incoming(Some("+555".into())));
        r.s.refuse_deferred(u.yielding.unwrap());
        assert_eq!(settle(&mut r).automatic, Some(Automatic::Busy));
        assert_eq!(r.state(dial), Phase::Dialing);
        let busy = token(r.req(Request::Automatic(Automatic::Busy)).unwrap());
        let _ = r.start(busy);
        let missed = r.finish(busy, Outcome::Confirmed).missed.unwrap();
        assert_eq!((missed.owner, missed.number.as_str()), (called, "+555"));
    });
}

#[test]
fn a_caller_who_leaves_first_is_missed_once_and_never_rings() {
    orders(|dialing, called| {
        let (mut r, dial, _) = bench(dialing, called, "+55 55");
        let u = r.send(E::Incoming(Some("+555".into())));
        let left = r.send(E::Ended("remote".into()));
        let missed = left.missed.unwrap();
        assert_eq!((missed.owner, missed.number.as_str()), (called, "+555"));
        assert!(!r.s.defers(called));
        end(&mut r, u.yielding.unwrap());
        let u = settle(&mut r);
        assert!(u.announce == [None; 2] && u.automatic.is_none() && u.missed.is_none());
        assert_eq!(r.state(dial), Phase::Ended);
        // The next caller of that line is a new one.
        let _ = r.incoming();
    });
}

#[test]
fn an_emergency_call_never_gives_way() {
    orders(|dialing, called| {
        for number in ["112", "110", "911", "103"] {
            let (mut r, dial, _) = bench(dialing, called, number);
            r.b.emergency_country(dialing, Some(255));
            let u = r.send(E::Incoming(Some("+555".into())));
            assert_eq!((u.yielding, u.automatic), (None, Some(Automatic::Busy)));
            assert_eq!(r.state(dial), Phase::Dialing);
        }
    });
}

#[test]
fn a_lost_worker_or_a_replaced_card_forgets_the_waiting_caller() {
    orders(|dialing, called| {
        let (mut r, dial, _) = bench(dialing, called, "+55 55");
        let _ = r.send(E::Incoming(Some("+555".into())));
        let gone = r
            .notice(
                N::Withdraw(E::Exited {
                    code: Some(1),
                    signal: None,
                    planned: false,
                }),
                None,
            )
            .unwrap();
        assert!(gone.missed.is_some() && !r.s.defers(called));
        assert_eq!(r.state(dial), Phase::Dialing, "the other line is untouched");
        let (mut r, ..) = bench(dialing, called, "+55 55");
        let _ = r.send(E::Incoming(None));
        r.s.interrupt(called);
        assert!(!r.s.defers(called));
    });
}
