//! In-memory calls and messages. Manager tests use a private bus and
//! optionally a local datagram fixture. No device is attached.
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

#[test]
fn the_call_publishes_no_waiting_permission_without_a_transport() -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let bus = crate::startup_tests::Fixture::new()?;
    let mut manager = Manager::new(
        &bus.owner,
        std::fs::metadata(".")?.uid(),
        None,
        None,
        #[cfg(not(feature = "guest"))]
        123,
    )?;
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, true);
        let active = r.group();
        let waiting = r.waiting();
        manager.backend = r.b;
        manager.work.voice = r.s;
        for id in [active, waiting] {
            let view = manager.object_view(manager.backend.object(id).unwrap());
            let fields = &view[CALL];
            let flag = fields
                .get("A22xCanAcceptWaiting")
                .expect("waiting permission");
            assert_eq!(flag.0.as_u64(), Some(0));
            assert_eq!(&*flag.0.signature(), "b");
        }
    }
    Ok(())
}

fn waiting_signal(m: Message, id: Id, expected: bool) {
    assert_eq!(m.path().unwrap(), call_path(id));
    assert_eq!(m.member().as_deref(), Some("PropertiesChanged"));
    let (interface, fields, invalid) = m.read3::<String, Props, Vec<String>>().unwrap();
    assert_eq!(interface, CALL);
    assert!(invalid.is_empty());
    assert_eq!(fields.len(), 1);
    let flag = &fields[CAN_ACCEPT_WAITING].0;
    assert_eq!(&*flag.signature(), "b");
    assert_eq!(flag.as_u64(), Some(u64::from(expected)));
}

#[test]
fn waiting_answer_is_withdrawn_before_replacing_a_peer_and_reoffered_only_once() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, true);
        let a = r.group();
        let b = r.waiting();
        let mut calls = PublishedCalls::default();
        let pair = || [(owner, a), (owner, b)].into_iter();
        calls.sync(owner.slot, Some(owner), pair());
        let mut offer = (
            12,
            WaitingOffer {
                peer: Some((a, CallState::Active)),
                worker: Some((74, 1)),
            },
        );
        waiting_signal(calls.offer_waiting(owner, b, offer).unwrap(), b, true);
        for next in [
            (
                12,
                WaitingOffer {
                    peer: Some((a, CallState::Held)),
                    ..offer.1
                },
            ),
            (
                12,
                WaitingOffer {
                    peer: None,
                    ..offer.1
                },
            ),
            (
                12,
                WaitingOffer {
                    peer: None,
                    worker: Some((74, 2)),
                },
            ),
            (
                13,
                WaitingOffer {
                    peer: None,
                    worker: Some((75, 2)),
                },
            ),
        ] {
            assert!(calls.offer_waiting(owner, b, offer).is_none());
            assert!(calls
                .revoke_waiting(Some(owner), |id| {
                    assert_eq!(id, b);
                    Some(offer)
                })
                .is_empty());
            let mut messages = calls.revoke_waiting(Some(owner), |_| Some(next));
            if offer.1.peer.is_some() && next.1.peer.is_none() {
                messages.extend(calls.sync(owner.slot, Some(owner), std::iter::once((owner, b))));
                assert_eq!(
                    messages[1].read3::<String, Props, Vec<String>>().unwrap().0,
                    VOICE
                );
                assert_eq!(messages[2].member().as_deref(), Some("CallDeleted"));
                assert!(calls.offer_waiting(owner, a, next).is_none());
            } else {
                assert_eq!(messages.len(), 1);
            }
            waiting_signal(messages.remove(0), b, false);
            assert!(calls.revoke_waiting(Some(owner), |_| None).is_empty());
            waiting_signal(calls.offer_waiting(owner, b, next).unwrap(), b, true);
            offer = next;
        }
        let fresh = Binding {
            generation: owner.generation + 1,
            ..owner
        };
        calls.sync(owner.slot, Some(fresh), std::iter::once((fresh, b)));
        assert!(calls.offer_waiting(owner, b, offer).is_none());
        waiting_signal(calls.offer_waiting(fresh, b, offer).unwrap(), b, true);
        assert!(calls.revoke_waiting(Some(owner), |_| None).is_empty());
        waiting_signal(
            calls.revoke_waiting(Some(fresh), |_| None).pop().unwrap(),
            b,
            false,
        );
    }
}

#[cfg(not(feature = "service"))]
#[test]
fn private_cs_waiting_permission_agrees_with_a_fresh_manager_view() -> Result<()> {
    use crate::{
        startup_tests,
        transport::Configuration,
        voice_fixture::{cs, gate, Event},
    };
    use std::{
        fs,
        os::unix::{
            fs::{DirBuilderExt, MetadataExt, PermissionsExt},
            net::UnixDatagram,
        },
    };
    let bus = startup_tests::Fixture::new()?;
    for slot in Slot::ALL {
        let root = std::env::temp_dir().join(format!("v{}-{}", std::process::id(), slot as usize));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let peer = UnixDatagram::bind(root.join("peer.sock"))?;
        fs::set_permissions(root.join("peer.sock"), fs::Permissions::from_mode(0o600))?;
        let mut m = Manager::new(
            &bus.owner,
            fs::metadata(&root)?.uid(),
            Some(Configuration::Datagram(&root)),
            None,
            41_333_789_012,
        )?;
        m.enable_voice_fixture(false)?;
        m.update(startup_tests::ready(), false)?;
        let owner = m.backend.line(slot).owner;
        m.work.voice.set_gate(gate());
        m.work
            .voice
            .registration(owner, true, false, false)
            .unwrap();
        let frame = |m: &mut Manager<'_>, seq, bytes: &[u8]| {
            let frame = cs::wire::Frame::new(seq, bytes).unwrap();
            m.work
                .voice
                .observe(
                    &mut m.backend,
                    owner,
                    seq,
                    Event::Cs(cs::Event::Frame(frame)),
                )
                .unwrap()
        };
        let _ = frame(&mut m, 1, &[2, 2, 3]);
        let _ = frame(&mut m, 2, &[2, 6, 2, 1, 0, 0, 7, 0, 5, 0, 0, 0]);
        let _ = frame(&mut m, 3, &[2, 6, 2, 1, 0, 0, 7, 0, 1, 0, 0, 0]);
        m.publish()?;
        let _ = frame(&mut m, 4, &[2, 2, 3]);
        let pair = &[2, 6, 2, 2, 0, 0, 7, 0, 1, 0, 0, 0, 0, 0, 8, 0, 6, 0, 0, 0];
        let b = frame(&mut m, 5, pair).announce[0].unwrap();
        let matches = |m: &Manager<'_>, expected: bool| {
            assert_eq!(m.calls.0[slot as usize].ids[&b].waiting.is_some(), expected);
            let view = m.object_view(m.backend.object(b).unwrap());
            assert_eq!(
                view[CALL][CAN_ACCEPT_WAITING].0.as_u64(),
                Some(u64::from(expected))
            );
        };
        m.publish()?;
        matches(&m, true);
        let _ = frame(&mut m, 6, &[2, 2, 3]);
        m.publish()?;
        matches(&m, false);
        let _ = frame(&mut m, 7, pair);
        m.publish()?;
        matches(&m, true);
        let _ = frame(&mut m, 8, &[2, 5, 3, 0, 0, 7, 4]);
        m.publish()?;
        matches(&m, false);
        drop(m);
        drop(peer);
        fs::remove_dir_all(&root)?;
    }
    Ok(())
}
