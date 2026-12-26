//! Synthetic events on a private bus, with a private Unix datagram for
//! the dispatch test. No public owner or device.
use super::*;
use std::os::unix::fs::MetadataExt;

#[test]
fn an_unattributed_remote_end_has_no_local_decline() -> Result<()> {
    let bus = crate::startup_tests::Fixture::new()?;
    let mut m = Manager::new(
        &bus.owner,
        std::fs::metadata(".")?.uid(),
        None,
        None,
        #[cfg(not(feature = "guest"))]
        123,
    )?;
    for slot in Slot::ALL {
        let (mut b, owner, id) = super::announcement_tests::incoming(slot);
        b.call_observed(owner, id, CallState::Ended, Reason::Ended)
            .unwrap();
        m.backend = b;
        let view = m.object_view(m.backend.object(id).unwrap());
        assert_eq!(view[CALL]["StateReason"].0.as_i64(), Some(4));
        let flag = view[CALL]
            .get("A22xLocalDecline")
            .expect("local decline attribution");
        assert_eq!(&*flag.0.signature(), "b");
        assert_eq!(flag.0.as_u64(), Some(0));
    }
    Ok(())
}

fn reply(owner: Binding, serial: u64) -> api::Completion {
    api::Completion {
        owner,
        serial,
        result: Ok(api::Response::Empty),
    }
}

fn ringing(slot: Slot, waiting: bool) -> (Backend, Binding, Id, PublishedCalls) {
    let (mut b, owner, id) = super::announcement_tests::incoming(slot);
    if waiting {
        b.call_observed(owner, id, CallState::Waiting, Reason::Incoming)
            .unwrap();
    }
    b.drain().for_each(drop);
    let mut calls = PublishedCalls::default();
    calls.sync(slot, Some(owner), std::iter::once((owner, id)));
    (b, owner, id, calls)
}

#[test]
fn same_batch_decline_is_visible_before_state_changed_and_deletion() {
    for slot in Slot::ALL {
        for waiting in [false, true] {
            let (mut b, owner, id, mut calls) = ringing(slot, waiting);
            let cmd = api::Command {
                owner,
                action: api::Action::Hangup(id),
            };
            assert_eq!(calls.end_target(&b, &cmd), Some((id, LocalEnd::Decline)));
            calls.request_end(&b, owner, id, 43, LocalEnd::Decline);
            calls.finish_local_ends(&[], &[]);
            assert_eq!(calls.local_end(owner, id), None);
            b.call_observed(owner, id, CallState::Ended, Reason::Ended)
                .unwrap();
            b.delete(owner, id).unwrap();
            let events = b.drain().collect::<Vec<_>>();
            calls.finish_local_ends(&events, &[reply(owner, 42), reply(owner, 43)]);
            let mut messages = calls.before_removal(Some(owner), &b, &events);
            messages.extend(calls.sync(slot, Some(owner), std::iter::empty()));
            assert_eq!(messages.len(), 4);
            let (interface, fields, invalid) =
                messages[0].read3::<String, Props, Vec<String>>().unwrap();
            assert_eq!(interface, CALL);
            assert!(invalid.is_empty());
            assert_eq!(fields["State"].0.as_i64(), Some(7));
            assert_eq!(fields["StateReason"].0.as_i64(), Some(4));
            assert_eq!(fields[LOCAL_DECLINE].0.as_u64(), Some(1));
            assert_eq!(messages[1].member().as_deref(), Some("StateChanged"));
            assert_eq!(
                messages[1].read3::<i32, i32, u32>().unwrap(),
                (if waiting { 6 } else { 3 }, 7, 4)
            );
            assert_eq!(
                messages[2].read3::<String, Props, Vec<String>>().unwrap().0,
                VOICE
            );
            assert_eq!(messages[3].member().as_deref(), Some("CallDeleted"));
            assert_eq!(calls.local_end(owner, id), None);
        }
    }
}

#[test]
fn explicit_hangup_needs_the_exact_reply_and_an_unanswered_terminal_event() {
    for slot in Slot::ALL {
        for waiting in [false, true] {
            for scenario in [
                "error",
                "duplicate",
                "other",
                "early",
                "late",
                "wrong",
                "active",
                "failed",
                "busy",
                "retired",
            ] {
                let (mut b, owner, id, mut calls) = ringing(slot, waiting);
                let other = Binding {
                    generation: owner.generation + 1,
                    ..owner
                };
                for action in [
                    api::Action::DeleteCall(id),
                    api::Action::HangupAll,
                    api::Action::Answer(id),
                ] {
                    assert!(calls
                        .end_target(&b, &api::Command { owner, action })
                        .is_none());
                }
                assert!(calls
                    .end_target(
                        &b,
                        &api::Command {
                            owner: other,
                            action: api::Action::Hangup(id)
                        }
                    )
                    .is_none());
                calls.request_end(&b, owner, id, 43, LocalEnd::Decline);
                let mut results = vec![reply(owner, 43)];
                match scenario {
                    "error" => results[0].result = Err(a22x_telephony::Error::Rejected),
                    "duplicate" => results.push(reply(owner, 43)),
                    "other" => results[0].owner = other,
                    "early" => {
                        calls.finish_local_ends(&[], &results);
                        results.clear();
                    }
                    "late" => results.clear(),
                    "wrong" => results[0].serial = 44,
                    "active" => {
                        b.call_observed(owner, id, CallState::Active, Reason::Accepted)
                            .unwrap();
                        assert_eq!(
                            calls.end_target(
                                &b,
                                &api::Command {
                                    owner,
                                    action: api::Action::Hangup(id)
                                }
                            ),
                            Some((id, LocalEnd::Hangup(CallState::Active)))
                        );
                    }
                    "retired" => {
                        calls.sync(slot, Some(other), std::iter::once((other, id)));
                    }
                    _ => (),
                }
                b.call_observed(
                    owner,
                    id,
                    CallState::Ended,
                    if scenario == "failed" {
                        Reason::Failed
                    } else {
                        Reason::Ended
                    },
                )
                .unwrap();
                if scenario == "busy" {
                    b.record_ims_decline(owner, id);
                }
                let events = b.drain().collect::<Vec<_>>();
                calls.finish_local_ends(&events, &results);
                calls.finish_local_ends(&[], &[reply(owner, 43)]);
                assert_eq!(calls.local_end(owner, id), None, "{scenario}");
                assert_eq!(calls.local_end(other, id), None);
            }
        }
    }
}

#[cfg(not(feature = "service"))]
#[test]
fn private_mm_dispatch_attributes_only_the_confirmed_incoming_hangup() -> Result<()> {
    dispatch_hangup(CallState::Incoming, false)
}

#[cfg(not(feature = "service"))]
#[test]
fn private_mm_dispatch_confirms_direct_active_and_held_hangup() -> Result<()> {
    for phase in [CallState::Active, CallState::Held] {
        dispatch_hangup(phase, false)?;
    }
    Ok(())
}

#[cfg(not(feature = "service"))]
#[test]
fn private_mm_dispatch_hangup_after_remote_release_succeeds_without_a_write() -> Result<()> {
    for phase in [CallState::Active, CallState::Held] {
        dispatch_hangup(phase, true)?;
    }
    Ok(())
}

#[cfg(not(feature = "service"))]
fn dispatch_hangup(phase: CallState, remote_first: bool) -> Result<()> {
    use crate::{
        mm_wait, ownership, startup_tests,
        transport::{Configuration, Event},
        voice_fixture::{cs, gate, Event as Voice},
    };
    use std::{
        fs,
        os::unix::{
            fs::{DirBuilderExt, PermissionsExt},
            net::UnixDatagram,
        },
    };
    let bus = startup_tests::Fixture::new()?;
    ownership::claim(&bus.owner, &[MM], None)?;
    bus.observer.add_match_no_cb(&format!(
        "type='signal',sender='{}'",
        bus.owner.unique_name()
    ))?;
    for slot in Slot::ALL {
        let root = std::env::temp_dir().join(format!(
            "d{}-{}-{}-{}",
            std::process::id(),
            slot as usize,
            phase.mm(),
            u8::from(remote_first)
        ));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let peer = UnixDatagram::bind(root.join("peer.sock"))?;
        peer.set_read_timeout(Some(Duration::from_secs(2)))?;
        fs::set_permissions(root.join("peer.sock"), fs::Permissions::from_mode(0o600))?;
        let mut m = Manager::new(
            &bus.owner,
            fs::metadata(&root)?.uid(),
            Some(Configuration::Datagram(&root)),
            None,
            41_333_789_012,
        )?;
        m.update(startup_tests::ready(), false)?;
        let owner = m.backend.line(slot).owner;
        m.work.voice.set_gate(gate());
        m.work
            .voice
            .registration(owner, true, false, false)
            .unwrap();
        let ring = cs::wire::Frame::new(1, &[2, 2, 3]).unwrap();
        let _ = m
            .work
            .voice
            .observe(&mut m.backend, owner, 1, Voice::Cs(cs::Event::Frame(ring)))
            .unwrap();
        let id = m
            .work
            .voice
            .current_call(&m.backend, owner)
            .unwrap()
            .unwrap();
        m.publish()?;
        let established = phase != CallState::Incoming;
        if established {
            let code = if phase == CallState::Active { 1 } else { 2 };
            let bytes = [2, 6, 2, 1, 0, 0, 1, 2, code, 0, 0, 0];
            let frame = cs::wire::Frame::new(2, &bytes).unwrap();
            let _ = m
                .work
                .voice
                .observe(&mut m.backend, owner, 2, Voice::Cs(cs::Event::Frame(frame)))
                .unwrap();
            m.publish()?;
        }
        assert!(
            matches!(m.backend.object(id).unwrap().state,State::Call(state,_) if phase == state)
        );
        let serial = bus
            .observer
            .send(Message::new_method_call(MM, call_path(id), CALL, "Hangup")?)
            .map_err(|_| "private observer")?;
        bus.observer.channel().flush();
        let until = mm_wait::Deadline::after(|| Duration::from_secs(3))?;
        loop {
            let (msg, _) = mm_wait::wait(bus.owner.channel(), until, &[])?;
            let msg = msg.ok_or("private bus timeout")?;
            if msg.msg_type() == MessageType::MethodCall {
                assert_eq!(msg.get_serial(), Some(serial));
                if remote_first {
                    // The client has sent Hangup. The peer leaves before MM handles it.
                    let end = cs::wire::Frame::new(3, &[2, 5, 3, 0, 0, 1, 4]).unwrap();
                    let _ = m
                        .work
                        .voice
                        .observe(&mut m.backend, owner, 3, Voice::Cs(cs::Event::Frame(end)))
                        .unwrap();
                    m.publish()?;
                }
                m.accept(msg)?;
                break;
            }
        }
        assert_eq!(m.calls.local_end(owner, id), None);
        let mut frame = [0u8; 64];
        if remote_first {
            peer.set_nonblocking(true)?;
            assert_eq!(
                peer.recv(&mut frame).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        } else {
            assert_eq!(peer.recv(&mut frame)?, 32);
            assert_eq!(frame[8], 3);
            let tag = u64::from_le_bytes(frame[20..28].try_into().unwrap());
            m.work
                .event(
                    &mut m.backend,
                    Event {
                        owner,
                        tag,
                        kind: 1,
                        command: 0,
                        sequence: 0,
                        stamp_ms: 0,
                        sec: None,
                        data: vec![],
                    },
                )
                .unwrap();
        }
        m.publish()?;
        let declined = !established && !remote_first;
        let hung_up = established && !remote_first;
        assert_eq!(
            m.calls.local_end(owner, id) == Some(LocalEnd::Decline),
            declined
        );
        let view = m.object_view(m.backend.object(id).unwrap());
        assert_eq!(view[CALL]["StateReason"].0.as_i64(), Some(4));
        assert_eq!(
            view[CALL][LOCAL_DECLINE].0.as_u64(),
            Some(u64::from(declined))
        );
        assert_eq!(
            view[CALL]["A22xLocalHangup"].0.as_u64(),
            Some(u64::from(hung_up))
        );
        assert!(m.pending.is_empty());
        bus.owner.channel().flush();
        let mut order = vec![];
        loop {
            let (msg, _) = mm_wait::wait(bus.observer.channel(), until, &[])?;
            let msg = msg.ok_or("private reply timeout")?;
            if msg.get_reply_serial() == Some(serial) {
                assert_eq!(msg.msg_type(), MessageType::MethodReturn);
                assert_eq!(order, ["property", "state"]);
                break;
            }
            if msg.path() != Some(call_path(id)) {
                continue;
            }
            match msg.member().as_deref() {
                Some("PropertiesChanged") => {
                    let (interface, fields, _) = msg.read3::<String, Props, Vec<String>>().unwrap();
                    if interface == CALL
                        && fields.get("State").is_some_and(|s| s.0.as_i64() == Some(7))
                    {
                        assert_eq!(fields["State"].0.as_i64(), Some(7));
                        assert_eq!(fields["StateReason"].0.as_i64(), Some(4));
                        assert_eq!(
                            fields.get(LOCAL_DECLINE).map(|p| p.0.as_u64()),
                            declined.then_some(Some(1))
                        );
                        assert_eq!(
                            fields.get("A22xLocalHangup").map(|p| p.0.as_u64()),
                            hung_up.then_some(Some(1))
                        );
                        order.push("property");
                    }
                }
                Some("StateChanged") => {
                    let state = msg.read3::<i32, i32, u32>().unwrap();
                    if state.1 != 7 {
                        assert_eq!(state.0, CallState::Incoming.mm());
                        assert_eq!(state.1, phase.mm());
                        continue;
                    }
                    assert_eq!(state, (phase.mm(), 7, 4));
                    order.push("state");
                }
                _ => (),
            }
        }
        drop(m);
        drop(peer);
        fs::remove_dir_all(&root)?;
    }
    Ok(())
}

#[test]
fn remote_release_of_established_call_has_no_local_hangup() -> Result<()> {
    let bus = crate::startup_tests::Fixture::new()?;
    let mut m = Manager::new(
        &bus.owner,
        std::fs::metadata(".")?.uid(),
        None,
        None,
        #[cfg(not(feature = "guest"))]
        123,
    )?;
    for slot in Slot::ALL {
        for phase in [CallState::Active, CallState::Held] {
            let (mut b, owner, id, calls) = ringing(slot, false);
            b.call_observed(owner, id, CallState::Active, Reason::Accepted)
                .unwrap();
            if phase == CallState::Held {
                b.call_observed(owner, id, phase, Reason::None).unwrap();
            }
            b.call_observed(owner, id, CallState::Ended, Reason::Ended)
                .unwrap();
            m.backend = b;
            m.calls = calls;
            let view = m.object_view(m.backend.object(id).unwrap());
            assert_eq!(view[CALL]["StateReason"].0.as_i64(), Some(4));
            assert_eq!(view[CALL][LOCAL_DECLINE].0.as_u64(), Some(0));
            let flag = view[CALL]
                .get("A22xLocalHangup")
                .expect("local hangup attribution");
            assert_eq!(&*flag.0.signature(), "b");
            assert_eq!(flag.0.as_u64(), Some(0));
        }
    }
    Ok(())
}

fn established(slot: Slot, phase: CallState) -> (Backend, Binding, Id, PublishedCalls) {
    let (mut b, owner, id, calls) = ringing(slot, false);
    b.call_observed(owner, id, CallState::Active, Reason::Accepted)
        .unwrap();
    if phase == CallState::Held {
        b.call_observed(owner, id, phase, Reason::None).unwrap();
    }
    b.drain().for_each(drop);
    (b, owner, id, calls)
}

#[test]
fn direct_hangup_requires_a_unique_matching_success_and_the_original_phase() {
    use a22x_telephony::backend::{Action, Outcome, Start};
    for slot in Slot::ALL {
        for phase in [CallState::Active, CallState::Held] {
            for scenario in [
                "success",
                "removed",
                "rejected",
                "ambiguous",
                "duplicate_reply",
                "duplicate_end",
                "early",
                "late",
                "different_serial",
                "different_generation",
                "retired",
                "phase_changed",
                "busy",
                "failed",
                "unrelated_receipt",
            ] {
                let (mut b, owner, id, mut calls) = established(slot, phase);
                let cmd = api::Command {
                    owner,
                    action: api::Action::Hangup(id),
                };
                let kind = LocalEnd::Hangup(phase);
                assert_eq!(calls.end_target(&b, &cmd), Some((id, kind)));
                let other = Binding {
                    generation: owner.generation + 1,
                    ..owner
                };
                assert_eq!(
                    calls.end_target(
                        &b,
                        &api::Command {
                            owner: other,
                            action: api::Action::Hangup(id)
                        }
                    ),
                    None
                );
                for action in [
                    api::Action::HangupAll,
                    api::Action::DeleteCall(id),
                    api::Action::Answer(id),
                ] {
                    assert_eq!(calls.end_target(&b, &api::Command { owner, action }), None);
                }
                let Start::Submit(ticket) = b.begin(id, Action::Hangup, 1).unwrap() else {
                    panic!("ticket")
                };
                assert_eq!(calls.end_target(&b, &cmd), None);
                calls.request_end(&b, owner, id, 43, kind);
                calls.finish_local_ends(&[], &[]);
                assert_eq!(calls.local_end(owner, id), None);
                assert_eq!(
                    b.call_observed(owner, id, CallState::Ended, Reason::Ended),
                    Err(a22x_telephony::Error::InProgress)
                );
                let mut results = vec![reply(owner, 43)];
                if scenario == "early" {
                    calls.finish_local_ends(&[], &results);
                    results.clear();
                }
                if scenario == "retired" {
                    calls.sync(slot, Some(other), std::iter::once((other, id)));
                }
                if matches!(
                    scenario,
                    "rejected" | "ambiguous" | "phase_changed" | "failed"
                ) {
                    let outcome = if scenario == "ambiguous" {
                        Outcome::Unknown
                    } else {
                        Outcome::Rejected
                    };
                    let error = b.finish(ticket, outcome, 2).unwrap_err();
                    if scenario == "ambiguous" {
                        assert_eq!(error, a22x_telephony::Error::Timeout);
                        b.reconcile(ticket, Outcome::Confirmed).unwrap();
                    } else {
                        if scenario == "phase_changed" {
                            let (to, why) = if phase == CallState::Active {
                                (CallState::Held, Reason::None)
                            } else {
                                (CallState::Active, Reason::Accepted)
                            };
                            b.call_observed(owner, id, to, why).unwrap();
                        }
                        b.call_observed(
                            owner,
                            id,
                            CallState::Ended,
                            if scenario == "failed" {
                                Reason::Failed
                            } else {
                                Reason::Ended
                            },
                        )
                        .unwrap();
                    }
                    if matches!(scenario, "rejected" | "ambiguous") {
                        results[0].result = Err(error);
                    }
                } else {
                    b.finish(ticket, Outcome::Confirmed, 2).unwrap();
                }
                match scenario {
                    "removed" => b.delete(owner, id).unwrap(),
                    "duplicate_reply" => results.push(reply(owner, 43)),
                    "different_serial" => results[0].serial = 22,
                    "different_generation" => results[0].owner = other,
                    "late" => results.clear(),
                    "busy" => b.record_ims_decline(owner, id),
                    "unrelated_receipt" => {
                        results[0].result = Ok(api::Response::Path(call_path(id)))
                    }
                    _ => (),
                }
                let mut events = b.drain().collect::<Vec<_>>();
                if scenario == "duplicate_end" {
                    events.push(events[0]);
                }
                calls.finish_local_ends(&events, &results);
                calls.finish_local_ends(&[], &[reply(owner, 43)]);
                assert_eq!(
                    calls.local_end(owner, id),
                    matches!(scenario, "success" | "removed").then_some(kind),
                    "{scenario}"
                );
                assert_eq!(calls.local_end(other, id), None);
                if scenario == "removed" {
                    let mut messages = calls.before_removal(Some(owner), &b, &events);
                    messages.extend(calls.sync(slot, Some(owner), std::iter::empty()));
                    assert_eq!(messages.len(), 4);
                    let (_, fields, invalid) =
                        messages[0].read3::<String, Props, Vec<String>>().unwrap();
                    assert!(invalid.is_empty());
                    assert_eq!(fields["State"].0.as_i64(), Some(7));
                    assert_eq!(fields["StateReason"].0.as_i64(), Some(4));
                    assert_eq!(fields[LOCAL_HANGUP].0.as_u64(), Some(1));
                    assert!(!fields.contains_key(LOCAL_DECLINE));
                    assert_eq!(
                        messages[1].read3::<i32, i32, u32>().unwrap(),
                        (phase.mm(), 7, 4)
                    );
                    assert_eq!(messages[3].member().as_deref(), Some("CallDeleted"));
                    assert_eq!(calls.local_end(owner, id), None);
                }
            }
        }
    }
}

#[test]
fn direct_ims_handoff_is_distinct_from_a_delayed_group_release() {
    use crate::voice_fixture::{token, LegState, Rig, A, ONE, R, TWO};
    for owner in [ONE, TWO] {
        for grouped in [false, true] {
            let mut r = Rig::new(owner, grouped);
            let id = if grouped {
                r.group()
            } else {
                r.online();
                r.active()
            };
            r.b.drain().for_each(drop);
            let mut calls = PublishedCalls::default();
            calls.sync(owner.slot, Some(owner), std::iter::once((owner, id)));
            let cmd = api::Command {
                owner,
                action: api::Action::Hangup(id),
            };
            let (_, kind) = calls.end_target(&r.b, &cmd).unwrap();
            let t = token(r.req(R::Hangup(id)).unwrap());
            let receipt = r.write(t).reply.unwrap();
            assert_eq!(receipt.binding, owner);
            assert_eq!(receipt.result, Ok(()));
            assert!(r.b.unresolved().is_none());
            calls.request_end(&r.b, owner, id, receipt.serial, kind);
            if grouped {
                assert_eq!(r.state(id), CallState::Active);
                assert!(r.s.closing());
                // Both changes can reach the same publication, but the
                // accepted group operation did not commit this end.
                let _ = r.leg(A, LegState::Ended, None);
            }
            assert_eq!(r.state(id), CallState::Ended);
            let events = r.b.drain().collect::<Vec<_>>();
            calls.finish_local_ends(&events, &[reply(owner, receipt.serial)]);
            assert_eq!(
                calls.local_end(owner, id),
                (!grouped).then_some(LocalEnd::Hangup(CallState::Active))
            );
            assert_eq!(calls.end_target(&r.b, &cmd), None);
            let repeated = r.req(R::Hangup(id)).unwrap();
            assert!(repeated.intent.is_none());
            assert_eq!(repeated.reply.unwrap().result, Ok(()));
        }
    }
}
