//! Two independent IMS owners, no transport, real time or subscriber data.
mod common;
use a22x_ims_control::{fallback::Decision, *};
use client::{CallEvent, Fallback};
use common::*;
use service::EventKind as Event;

const REASONS: [Fallback; 3] = [
    Fallback::NotRegistered,
    Fallback::NotFullNumber,
    Fallback::IncomingCollision,
];

fn incoming_notice(owner: Binding) -> Notice {
    public(owner, NoticeKind::Voice(Event::Incoming(None)))
}

fn offer(c: &mut Control, serial: u64, reason: Fallback) {
    c.observe(&voice(c.binding(), serial, CallEvent::Fallback(reason)))
        .unwrap();
}

fn stale(c: &mut Control, serial: u64, reason: Fallback) {
    let candidate = candidate(c.binding(), serial, reason);
    assert!(
        matches!(c.fallback(candidate, route(candidate)), Err(Error::Stale)),
        "MT must retire the offer before a CS authorization"
    );
}

fn permitted(c: &mut Control, serial: u64, reason: Fallback) {
    let candidate = candidate(c.binding(), serial, reason);
    offer(c, serial, reason);
    let Ok(Decision::Allow(permit)) = c.fallback(candidate, route(candidate)) else {
        panic!("independent offer should remain eligible")
    };
    assert_eq!(permit.into_candidate(), candidate);
    stale(c, serial, reason);
}

#[test]
fn incoming_revokes_an_untaken_cs_offer_and_preserves_the_other_line() {
    for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
        for reason in REASONS {
            let mut c = Control::new(owner).unwrap();
            let mut independent = Control::new(other).unwrap();
            offer(&mut c, 5, reason);
            offer(&mut independent, 5, reason);
            assert!(matches!(c.accept(1, incoming_notice(owner)),
                Ok(Effect::Forward(Notice { binding, kind: NoticeKind::Voice(Event::Incoming(None)), .. })) if binding == owner));
            stale(&mut c, 5, reason);
            permitted(&mut independent, 5, reason);
            c.observe(&public(
                owner,
                NoticeKind::Voice(Event::Ended("remote".into())),
            ))
            .unwrap();
            offer(&mut c, 5, reason);
            stale(&mut c, 5, reason);
            permitted(&mut c, 6, reason);
        }
    }
}

#[test]
fn delayed_outgoing_offer_during_mt_cannot_be_replayed_after_its_end() {
    for owner in [ONE, TWO] {
        for reason in REASONS {
            let mut c = Control::new(owner).unwrap();
            c.observe(&incoming_notice(owner)).unwrap();
            offer(&mut c, 5, reason);
            stale(&mut c, 5, reason);
            c.observe(&public(owner, NoticeKind::Voice(Event::Active)))
                .unwrap();
            offer(&mut c, 6, reason);
            stale(&mut c, 6, reason);
            c.observe(&public(
                owner,
                NoticeKind::Voice(Event::Ended("remote".into())),
            ))
            .unwrap();
            offer(&mut c, 6, reason);
            stale(&mut c, 6, reason);
            permitted(&mut c, 7, reason);
        }
    }
}

#[test]
fn cp_preparation_revokes_candidates_before_ringing_is_announced() {
    for owner in [ONE, TWO] {
        let mut c = Control::new(owner).unwrap();
        offer(&mut c, 5, Fallback::IncomingCollision);
        let step = reserve(&mut c, 0, plan(owner, 1, incoming(owner)));
        stale(&mut c, 5, Fallback::IncomingCollision);
        offer(&mut c, 6, Fallback::NotFullNumber);
        stale(&mut c, 6, Fallback::NotFullNumber);
        let submission = c.authorize(step, 1, 0, 0).unwrap();
        assert_eq!(submission.intent.command, cp::Command::CallInfo);
        assert!(matches!(c.authorize(step, 2, 0, 0), Err(Error::WrongState)));
    }
}

#[test]
fn old_sdp_release_and_delayed_ended_do_not_unlock_a_new_preparation() {
    for owner in [ONE, TWO] {
        let old = Binding {
            generation: owner.generation - 1,
            ..owner
        };
        let released = |binding, dialog| {
            action(
                owner,
                Output::SdpVersion {
                    binding,
                    dialog,
                    version: 2,
                },
            )
        };
        let mut c = Control::new(owner).unwrap();
        c.observe(&released(owner, 3)).unwrap();
        reserve(&mut c, 0, plan(owner, 1, incoming(owner)));
        assert_eq!(c.observe(&released(old, 4)), Err(Error::Stale));
        c.observe(&released(owner, 3)).unwrap();
        c.observe(&public(
            owner,
            NoticeKind::Voice(Event::Ended("remote".into())),
        ))
        .unwrap();
        offer(&mut c, 5, Fallback::IncomingCollision);
        stale(&mut c, 5, Fallback::IncomingCollision);
        c.observe(&incoming_notice(owner)).unwrap();
        c.observe(&released(owner, 4)).unwrap();
        offer(&mut c, 6, Fallback::IncomingCollision);
        stale(&mut c, 6, Fallback::IncomingCollision);
        c.observe(&public(owner, NoticeKind::Voice(Event::MultiDone)))
            .unwrap();
        permitted(&mut c, 7, Fallback::NotRegistered);
    }
}

fn forwarded(c: &mut Control, now: u64) {
    let owner = c.binding();
    let before = (c.deadline_ns(), c.published(), c.confirmed(), c.uncertain());
    assert!(
        matches!(c.accept(now,incoming_notice(owner)),Ok(Effect::Forward(Notice{
        binding,serial:None,operation:None,kind:NoticeKind::Voice(Event::Incoming(None)),
    })) if binding==owner)
    );
    assert_eq!(
        before,
        (c.deadline_ns(), c.published(), c.confirmed(), c.uncertain())
    );
}

#[test]
fn each_registration_step_forwards_an_already_announced_call_without_changing_cp() {
    use cp::Registration::*;
    use dispatch::control::{Driver, Output as Update};
    let mut cases = 0;
    for owner in [ONE, TWO] {
        for (reg, count) in [
            (ApplicationStart, 1),
            (SetRegistered(false), 5),
            (SetRegistered(true), 3),
            (ApplicationStop { stopped: true }, 2),
        ] {
            for at in 0..count {
                for phase in 0..3 {
                    let mut d = Driver::new(owner).unwrap();
                    let mut c = Control::new(owner).unwrap();
                    let plan = cp::ims_state(reg, 0).unwrap();
                    d.enqueue(owner, 1, 0, plan).unwrap();
                    let mut now = 0;
                    let mut out = d.step(owner, now, 0, None).unwrap();
                    for n in 0..count {
                        assert_eq!(out.len(), 1);
                        let Update::Submit(intent) = out.pop().unwrap() else {
                            panic!()
                        };
                        let step = reserve(&mut c, now, action(owner, Output::Cp(intent)));
                        assert_eq!(step.step, n);
                        if n == at && phase == 0 {
                            forwarded(&mut c, now);
                        }
                        let issued = c.authorize(step, now, 1000, n as u64).unwrap();
                        if n == at && phase == 1 {
                            forwarded(&mut c, now);
                        }
                        let Input::Cp(sent) = c.submitted(step, now, Outcome::Confirmed).unwrap()
                        else {
                            panic!()
                        };
                        assert!(d.step(owner, now, 0, Some(sent)).unwrap().is_empty());
                        if n == at && phase == 2 {
                            forwarded(&mut c, now);
                        }
                        out = match issued.intent.wait {
                            cp::Wait::Verdict { .. } => {
                                let reply = ack(&issued.intent, n as u64 + 1, true);
                                let Input::Cp(record) = c.record(step, now, &reply).unwrap() else {
                                    panic!()
                                };
                                d.step(owner, now, 0, Some(record)).unwrap()
                            }
                            cp::Wait::Delay => {
                                now = d.deadline_ns().unwrap();
                                assert_eq!(c.timer(now), Ok(Some(Timer::Pump(owner))));
                                d.step(owner, now, 0, None).unwrap()
                            }
                            _ => panic!("unexpected immediate registration"),
                        };
                    }
                    assert_eq!(out.len(), 1);
                    let Update::Complete { serial, report } = out.pop().unwrap() else {
                        panic!()
                    };
                    assert_eq!(report.results().count(), count as usize);
                    assert!(report.all_ok());
                    let receipt = Output::ControlReceipt {
                        key: Key {
                            binding: owner,
                            serial,
                        },
                        report,
                    };
                    assert!(matches!(
                        c.accept(now, action(owner, receipt)),
                        Ok(Effect::Receipt(_))
                    ));
                    assert!(c.drained() && d.deadline_ns().is_none());
                    cases += 1;
                }
            }
        }
    }
    assert_eq!(cases, 66);
    println!("CP registration interleavings passed {cases}");
}
