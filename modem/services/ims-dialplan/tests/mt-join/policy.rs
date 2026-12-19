//! Control cases with the same offers as the successful paths.
use super::*;
use a22x_ims_dispatch::{cp, Input, Outcome, Output};
use a22x_telephony::{
    backend::{CallState, Reason, State},
    subscription::Selection,
};
use a22x_voice_service::Automatic;

#[test]
fn admission_and_ownership_are_independent_of_display() {
    for owner in [worker::ONE, worker::TWO] {
        for caller in [&HIDDEN, &LOCAL] {
            for case in [
                "absent",
                "blocked",
                "lost-owner",
                "draft",
                "epoch",
                "generation",
            ] {
                let mut mm = Objects::registered(owner, false);
                let mut d = Dialog::registered(owner);
                let action = d.offer(&mut mm.wire, &caller.packet(1, "INVITE"));
                let ring = d.ring(action, 1, caller.display, None);
                let line = mm.wire.report(&ring).unwrap();
                let mut event = d.publish(mm.wire.public(&line).unwrap());
                let mut gate = objects::gate();
                let mut epoch = objects::EPOCH;
                let mut draft = None;
                match case {
                    "absent" => gate.present = false,
                    "blocked" => gate.blocked = true,
                    "lost-owner" => gate.owns_bus_name = false,
                    "epoch" => epoch += 1,
                    "generation" => event.binding.generation += 1,
                    "draft" => {
                        draft = Some(
                            mm.b.create_call(Selection::Explicit(owner.slot), "0008".into())
                                .unwrap(),
                        );
                    }
                    _ => unreachable!(),
                }
                mm.voice.set_gate(gate);
                let result = mm.deliver(event, None, epoch);
                let observed = if matches!(case, "epoch" | "generation") {
                    assert!(matches!(result, Err(Error::Stale)));
                    "stale"
                } else {
                    let u = result.unwrap();
                    assert!(u.intent.is_none());
                    if let Some(old) = draft {
                        // Evaluate the draft policy separately from number
                        // presentation. The before/after traces name the policy.
                        let prior = mm.b.object(old).unwrap().state;
                        if let [Some(id), None] = u.announce {
                            assert!(u.automatic.is_none() && id != old);
                            assert_eq!(prior, State::Call(CallState::Ended, Reason::Failed));
                            let new = mm.b.object(id).unwrap();
                            assert_eq!(new.owner, owner);
                            assert_eq!(
                                new.state,
                                State::Call(CallState::Incoming, Reason::Incoming)
                            );
                            assert!(new.number == caller.display.unwrap_or_default());
                            "draft-retired"
                        } else {
                            assert!(u.announce == [None, None]);
                            assert!(matches!(u.automatic, Some(Automatic::Busy)));
                            assert_eq!(prior, State::Call(CallState::Draft, Reason::None));
                            mm.b.incoming(
                                owner,
                                1,
                                caller.display.unwrap_or_default().into(),
                                None,
                            )
                            .unwrap();
                            "busy-backend-admits"
                        }
                    } else {
                        assert!(u.announce == [None, None]);
                        assert!(matches!(u.automatic, Some(Automatic::Busy)));
                        "busy"
                    }
                };
                println!(
                    "MT\tgate\t{}\t{}\t{case}\t{observed}",
                    owner.slot.number(),
                    caller.label
                );
            }
        }
    }
}

#[test]
fn uncertain_effect_prohibits_another_attempt() {
    for owner in [worker::ONE, worker::TWO] {
        for caller in [&HIDDEN, &LOCAL] {
            for case in ["sip", "cp", "feedback"] {
                let mut mm = Objects::registered(owner, false);
                let mut d = Dialog::registered(owner);
                let action = d.offer(&mut mm.wire, &caller.packet(1, "INVITE"));
                let start = d.start(action, None);
                if case == "feedback" {
                    let report = d.ring_from(start, 1, caller.display);
                    let serial = mm.wire.serial + 1;
                    let client = &mut mm.wire.client;
                    let mut count = 0;
                    let status =
                        client.observe(owner, serial, 0, report.as_observation(), |line| {
                            count += 1;
                            Ok(line.len() - 1)
                        });
                    assert_eq!(status, Ok(client::Delivery::Unknown));
                    assert_eq!(count, 1);
                    assert_eq!(client.uncertain(), Some((owner, serial)));
                    assert_eq!(
                        client.reconcile(owner, serial, client::Outcome::Unknown),
                        Err(Error::InvalidArgs)
                    );
                    assert_eq!(
                        client.observe(owner, serial + 1, 0, report.as_observation(), |_| panic!(
                            "repeat"
                        )),
                        Err(Error::WrongState)
                    );
                    assert!(!client.ready());
                } else {
                    let [Output::Send { key, .. }] = start.as_slice() else {
                        panic!("expected Trying")
                    };
                    let t = &mut d.0;
                    let failed = if case == "cp" {
                        assert!(t
                            .take(Input::Delivery {
                                key: *key,
                                outcome: Outcome::Confirmed
                            })
                            .is_empty());
                        let cp = t.take(Input::Tick);
                        let [Output::Cp(i)] = cp.as_slice() else {
                            panic!("expected CP")
                        };
                        t.take(Input::Cp(cp::Event::SendUnknown(i.token)))
                    } else {
                        t.take(Input::Delivery {
                            key: *key,
                            outcome: Outcome::Unknown,
                        })
                    };
                    assert!(failed
                        .iter()
                        .any(|o| matches!(o,Output::Declined(f) if f.uncertain)));
                    assert!(!failed
                        .iter()
                        .any(|o| matches!(o, Output::Cp(_) | Output::Send { .. })));
                    assert!(t.d.uncertain().is_some() && t.d.deadline_ns().is_none());
                    assert!(t
                        .d
                        .step(owner, t.now, 5000, Input::Tick, &mut t.port)
                        .is_err());
                }
                println!(
                    "MT\tunknown\t{}\t{}\t{case}\tfenced",
                    owner.slot.number(),
                    caller.label
                );
            }
        }
    }
}

#[test]
fn simultaneous_bindings_share_one_voice_resource() {
    // Deliberately reuse dialog serials, stream serials and caller displays.
    // MM must not merge or terminate objects across different SIMs.
    for (a, b) in [(worker::ONE, worker::TWO), (worker::TWO, worker::ONE)] {
        for first in [&HIDDEN, &LOCAL] {
            for next in [&HIDDEN, &LOCAL] {
                let mut mm = Objects::registered(a, false);
                let (mut second, events) = Channel::registered(b, true);
                for e in events {
                    let u = mm.deliver_as(b, e, None, objects::EPOCH).unwrap();
                    assert!(u.intent.is_none() && u.announce == [None, None]);
                }
                mm.voice
                    .refresh_worker(b, objects::EPOCH, true, true, true)
                    .unwrap();
                let mut one = Dialog::registered(a);
                let mut two = Dialog::registered(b);
                let left = one.offer(&mut mm.wire, &first.packet(1, "INVITE"));
                let right = two.offer(&mut second, &next.packet(1, "INVITE"));
                assert_eq!(left.serial, right.serial);
                let r1 = one.ring(left, 1, first.display, None);
                let r2 = two.ring(right, 1, next.display, None);
                let first_line = mm.wire.report(&r1).unwrap();
                let second_line = second.report(&r2).unwrap();
                let event = one.publish(mm.wire.public(&first_line).unwrap());
                let id = mm.incoming(event, first.display);
                let event = two.publish(second.public(&second_line).unwrap());
                let u = mm.deliver_as(b, event, None, objects::EPOCH).unwrap();
                assert!(u.intent.is_none() && u.announce == [None, None]);
                assert!(matches!(u.automatic, Some(Automatic::Busy)));
                let cancel = two.cancel(1, next);
                let line = second.report(&cancel).unwrap();
                let event = two.publish(second.public(&line).unwrap());
                let u = mm.deliver_as(b, event, None, objects::EPOCH).unwrap();
                assert!(u.intent.is_none() && u.announce == [None, None]);
                assert_eq!(mm.b.object(id).unwrap().owner, a);
                assert_eq!(mm.voice.current_call(&mm.b, a).unwrap(), Some(id));
                assert!(mm.wire.client.owns_voice() && !second.client.owns_voice());
                let cancel = one.cancel(1, first);
                let line = mm.wire.report(&cancel).unwrap();
                let event = one.publish(mm.wire.public(&line).unwrap());
                mm.end(event, id);
                let action = two.offer(&mut second, &next.packet(2, "INVITE"));
                let r = two.ring(action, 2, next.display, None);
                let line = second.report(&r).unwrap();
                let event = two.publish(second.public(&line).unwrap());
                let u = mm.deliver_as(b, event, None, objects::EPOCH).unwrap();
                let [Some(new_id), None] = u.announce else {
                    panic!("new owner not admitted")
                };
                assert_ne!(id, new_id);
                assert_eq!(mm.b.object(new_id).unwrap().owner, b);
                assert!(u.automatic.is_none() && u.intent.is_none());
                println!(
                    "MT\tconcurrent\t{}\t{}.{}\t{}\tbusy-then-published",
                    a.slot.number(),
                    first.label,
                    next.label,
                    b.slot.number()
                );
            }
        }
    }
}
