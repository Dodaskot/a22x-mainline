//! In-memory calls and messages only. No transport or bus connection.
use super::*;
use crate::voice_fixture::{token, Rig, E, N, ONE, R, TWO};

fn ringing(owner: Binding) -> (Rig, Id, PublishedCalls) {
    let mut r = Rig::new(owner, false);
    r.epoch = Some(74);
    r.online();
    let id = r.incoming();
    let mut calls = PublishedCalls::default();
    calls.sync(owner.slot, Some(owner), std::iter::once((owner, id)));
    let added = calls.announce(&r.b, &r.s, id).unwrap();
    assert_eq!(added.read1::<ObjectPath>().unwrap(), call_path(id));
    r.b.drain().for_each(drop);
    (r, id, calls)
}

fn check_reads(r: &Rig, id: Id, expected: u32) {
    let object = r.b.object(id).unwrap();
    for member in ["Get", "GetAll"] {
        let (interface, mut fields) = mm_child(object);
        terminal_reason(&r.b, &r.s, object, &mut fields);
        let mut m = Message::new_method_call(MM, call_path(id), PROPS, member)
            .unwrap()
            .append1(CALL);
        if member == "Get" {
            m = m.append1("StateReason");
        }
        m.set_serial(17);
        let reply =
            mm_properties::property(&m, member, Interfaces::from([(interface.into(), fields)]))
                .unwrap();
        let value = if member == "Get" {
            reply.read1::<Value>().unwrap()
        } else {
            reply
                .read1::<Props>()
                .unwrap()
                .remove("StateReason")
                .unwrap()
        };
        assert_eq!(value.0.as_i64(), Some(expected.into()));
    }
}

fn check_signals(pair: &[Message], id: Id, previous: i32, reason: u32) {
    assert_eq!(pair.len(), 2);
    assert!(pair.iter().all(|m| m.path().unwrap() == call_path(id)));
    assert_eq!(pair[0].member().as_deref(), Some("PropertiesChanged"));
    let (interface, fields, invalid) = pair[0].read3::<String, Props, Vec<String>>().unwrap();
    assert_eq!(interface, CALL);
    assert!(invalid.is_empty());
    assert_eq!(fields["State"].0.as_i64(), Some(7));
    assert_eq!(fields["StateReason"].0.as_i64(), Some(reason.into()));
    assert_eq!(pair[1].member().as_deref(), Some("StateChanged"));
    assert_eq!(
        pair[1].read3::<i32, i32, u32>().unwrap(),
        (previous, 7, reason)
    );
}

#[test]
fn ims_reason_is_identical_in_both_property_reads_and_both_signals() {
    for line in [ONE, TWO] {
        for (detail, expected) in [("busy", 5), ("declined", 5), ("remote", 4), ("failed", 6)] {
            for answer in [false, true] {
                let (mut r, id, mut calls) = ringing(line);
                if answer {
                    let t = token(r.req(R::Answer(id)).unwrap());
                    let _ = r.write(t);
                    let _ = r
                        .worker(Some(id), N::Voice(E::Active), Some(t.serial))
                        .unwrap();
                }
                let _ = r
                    .worker(Some(id), N::Voice(E::Ended(detail.into())), None)
                    .unwrap();
                check_reads(&r, id, expected);
                let mut messages = vec![];
                for event in r.b.drain() {
                    let Change::State {
                        id: target,
                        owner,
                        old: State::Call(old, prior),
                        new: State::Call(new, reason),
                    } = event
                    else {
                        panic!("unexpected call event")
                    };
                    assert_eq!((owner, target), (line, id));
                    messages.extend(
                        calls
                            .transition(owner, target, (old, prior), (new, reason))
                            .into_iter()
                            .flatten(),
                    );
                }
                if answer {
                    assert_eq!(messages[1].read3::<i32, i32, u32>().unwrap(), (3, 4, 3));
                    check_signals(&messages[2..], id, 4, expected);
                } else {
                    check_signals(&messages, id, 3, expected);
                }
            }
        }
    }
}

#[test]
fn retained_ims_cause_precedes_same_batch_delete_and_never_crosses_generations() {
    for line in [ONE, TWO] {
        let (mut r, id, mut calls) = ringing(line);
        let _ = r
            .worker(Some(id), N::Voice(E::Ended("declined".into())), None)
            .unwrap();
        let _ = r.req(R::Delete(id)).unwrap();
        let next = r.incoming();
        let _ = r
            .worker(Some(next), N::Voice(E::Ended("remote".into())), None)
            .unwrap();
        check_reads(&r, next, 4);
        let events: Vec<_> = r.b.drain().collect();
        for other in [
            if line == ONE { TWO } else { ONE },
            Binding {
                generation: line.generation + 1,
                ..line
            },
        ] {
            assert!(calls.before_removal(Some(other), &r.b, &events).is_empty());
        }
        let final_pair = calls.before_removal(Some(line), &r.b, &events);
        check_signals(&final_pair, id, 3, 5);
        let removed = calls.sync(line.slot, Some(line), std::iter::once((line, next)));
        assert_eq!(removed.len(), 2);
        assert_eq!(removed[1].member().as_deref(), Some("CallDeleted"));
        assert_eq!(removed[1].read1::<ObjectPath>().unwrap(), call_path(id));
        assert!(calls.before_removal(Some(line), &r.b, &events).is_empty());
    }
}
