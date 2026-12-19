use super::*;
use a22x_telephony::{
    backend::{Action as Submit, Change, Outcome, Reason, Start},
    subscription::{Line, LineState, Selection},
};
use std::num::NonZeroU32;

fn roster() -> Backend {
    let mut b = Backend::new(NonZeroU32::MIN);
    for slot in Slot::ALL {
        b.update_line(Line {
            owner: Binding {
                slot,
                generation: 7,
            },
            state: LineState::Home,
        })
        .unwrap();
    }
    b
}

#[test]
fn live_overlay_preserves_registration_and_nonzero_modem_state() {
    for slot in Slot::ALL {
        let mut absent = Interfaces::new();
        overlay(
            slot,
            &mut absent,
            Some(Props::new()),
            Props::new(),
            Props::new(),
        );
        assert!(absent.is_empty());
        for (state, unlock) in [(0i32, 1u32), (0, 2), (3, 1), (8, 1), (11, 1)] {
            let mut fields = Interfaces::from([
                (
                    MODEM.into(),
                    Props::from([
                        ("State".into(), value(state)),
                        ("UnlockRequired".into(), value(unlock)),
                    ]),
                ),
                (
                    REG.into(),
                    Props::from([("RegistrationState".into(), value(4u32))]),
                ),
            ]);
            for index in 1..=2u32 {
                let path: ObjectPath = format!("{ROOT}/Call/{index}").into();
                let voice = Props::from([("Calls".into(), value(vec![path.clone()]))]);
                overlay(
                    slot,
                    &mut fields,
                    Some(voice),
                    Props::new(),
                    Props::from([("State".into(), value(index))]),
                );
                let enabled = slot == Slot::Two && state == 0 && unlock == 1;
                let expected = if enabled { 6 } else { i64::from(state) };
                assert_eq!(fields[MODEM]["State"].0.as_i64(), Some(expected));
                assert_eq!(fields[REG]["RegistrationState"].0.as_u64(), Some(4));
                assert_eq!(fields[USSD]["State"].0.as_u64(), Some(u64::from(index)));
                assert_eq!(
                    fields[VOICE]["Calls"]
                        .0
                        .as_iter()
                        .unwrap()
                        .next()
                        .unwrap()
                        .as_str(),
                    Some(&*path)
                );
                assert_eq!(fields.len(), 5);
                assert_eq!(fields[MODEM].contains_key("Plugin"), slot == Slot::Two);
            }
        }
    }
}

#[test]
fn rebind_retires_old_children_before_replacement_and_keeps_sibling() {
    for slot in Slot::ALL {
        let mut b = roster();
        let line = b.line(slot);
        let sibling = Slot::ALL[1 - slot as usize];
        let keep = b
            .create_sms(Selection::Explicit(sibling), "002".into(), "fixture".into())
            .unwrap();
        let call = b
            .create_call(Selection::Explicit(slot), "001".into())
            .unwrap();
        let text = b
            .create_sms(Selection::Explicit(slot), "002".into(), "fixture".into())
            .unwrap();
        let mut paths = Vec::new();
        for (id, voice) in [(call, true), (text, false)] {
            let path = child(id, b.object(id).unwrap().state);
            assert_eq!(object(&b, &path), Ok((line.owner, id, voice)));
            paths.push(path);
        }
        b.drain().for_each(drop);
        b.update_line(line).unwrap();
        assert_eq!(b.drain().count(), 0);
        let new = Line {
            owner: Binding {
                slot,
                generation: 8,
            },
            ..line
        };
        b.update_line(new).unwrap();
        let changes: Vec<_> = b.drain().collect();
        assert!(matches!(changes.as_slice(), [
            Change::Removed { id: c, owner: a, .. },
            Change::Removed { id: t, owner: z, .. },
            Change::Line { old, new: now },
        ] if (*c,*t,*a,*z,*old,*now) == (call,text,line.owner,line.owner,line,new)));
        for path in paths {
            assert_eq!(object(&b, &path), Err(Error::NotFound));
        }
        assert_eq!(b.object(keep).unwrap().owner, b.line(sibling).owner);
        assert_eq!(
            require(&b, slot, None, Some(line.owner)),
            Err(Error::WrongState)
        );
        assert_eq!(
            require(&b, slot, Some(line.owner), Some(new.owner)),
            Err(Error::WrongState)
        );
        assert_eq!(require(&b, slot, None, None), Ok(new.owner));
        assert!(b.unresolved().is_none());
    }
}

#[test]
fn signals_follow_only_the_exported_voice_binding() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 3,
        };
        let path: ObjectPath = format!("{ROOT}/Call/29").into();
        for removed in [false, true] {
            for hidden in [
                None,
                Some(Binding {
                    slot,
                    generation: 4,
                }),
                Some(Binding {
                    slot: Slot::ALL[1 - slot as usize],
                    ..owner
                }),
            ] {
                assert!(call_signal(hidden, owner, removed, path.clone()).is_none());
            }
            let zero = Binding {
                slot,
                generation: 0,
            };
            assert!(call_signal(Some(zero), zero, removed, path.clone()).is_none());
            let signal = call_signal(Some(owner), owner, removed, path.clone()).unwrap();
            assert_eq!(signal.path().unwrap(), modem(slot));
            assert_eq!(signal.interface().as_deref(), Some(VOICE));
            assert_eq!(
                signal.member().as_deref(),
                Some(if removed { "CallDeleted" } else { "CallAdded" })
            );
            assert_eq!(signal.read1::<ObjectPath>().unwrap(), path);
        }
    }
}

#[test]
fn local_start_refusal_ends_only_the_unattempted_draft() {
    for slot in Slot::ALL {
        let mut b = roster();
        let owner = b.line(slot).owner;
        let sibling = Slot::ALL[1 - slot as usize];
        let id = b
            .create_call(Selection::Explicit(slot), "0".repeat(31))
            .unwrap();
        b.drain().for_each(drop);
        let other = b.line(sibling).owner;
        assert_eq!(
            check_dial(&mut b, other, id, |_| unreachable!()),
            Err(Error::WrongState)
        );
        assert_eq!(
            check_dial(&mut b, owner, id, |_| Err(Error::Aborted)),
            Err(Error::Aborted)
        );
        assert!(b.drain().next().is_none());
        assert_eq!(
            check_dial(&mut b, owner, id, |number| {
                assert_eq!(number.len(), 31);
                Err(Error::InvalidArgs)
            }),
            Err(Error::InvalidArgs)
        );
        let ended = State::Call(CallState::Ended, Reason::Failed);
        assert_eq!(b.object(id).unwrap().state, ended);
        assert!(matches!(b.drain().collect::<Vec<_>>().as_slice(),
            [Change::State { id: affected, new, .. }] if *affected == id && *new == ended));
        assert!(b.unresolved().is_none());
        assert_eq!(
            check_dial(&mut b, owner, id, |_| unreachable!()),
            Err(Error::WrongState)
        );
        assert!(b
            .create_call(Selection::Explicit(sibling), "002".into())
            .is_ok());
    }
}

#[test]
fn private_ready_waits_for_the_same_published_worker_before_start() {
    use a22x_voice_service::{
        self as voice,
        ims::{self, EventKind, Notice, NoticeKind},
    };

    for slot in Slot::ALL {
        let mut b = roster();
        let owner = b.line(slot).owner;
        let other = b.line(Slot::ALL[1 - slot as usize]).owner;
        let mut v = voice::Service::new(false, false);
        v.set_gate(voice::Gate {
            owns_bus_name: true,
            present: true,
            local_audio_ready: true,
            ..Default::default()
        });
        let publish = |v: &mut voice::Service, b: &mut Backend, binding, epoch, event| {
            let n = Notice {
                binding,
                serial: None,
                operation: None,
                kind: NoticeKind::Publish(event),
            };
            let _ = v.observe_worker(b, binding, 1, epoch, None, &n).unwrap();
        };
        for (binding, epoch) in [(owner, 7), (other, 8)] {
            v.seed(binding, 0).unwrap();
            v.registration(binding, true, false, false).unwrap();
            publish(&mut v, &mut b, binding, epoch, EventKind::Ready);
        }
        publish(&mut v, &mut b, other, 8, EventKind::Registered);
        v.refresh_worker(other, 8, true, true, true).unwrap();
        let id = v
            .prepare(&mut b, owner, 1, 1, voice::cs::Request::Create("0008"))
            .unwrap()
            .created
            .unwrap();
        b.drain().for_each(drop);
        v.refresh_worker(owner, 7, false, true, true).unwrap();
        assert_eq!(v.ims_start_ready(owner), Ok(false));
        assert_eq!(v.ims_start_ready(other), Ok(true));
        assert_eq!(
            start_call(&mut b, &v, other, id, true, |_| unreachable!()),
            Err(Error::WrongState)
        );
        assert_eq!(
            start_call(&mut b, &v, owner, id, true, |_| unreachable!()),
            Err(Error::InProgress)
        );
        assert_eq!(
            b.object(id).unwrap().state,
            State::Call(CallState::Draft, Reason::None)
        );
        assert_eq!(b.unresolved(), None);
        assert!(!v.pending(id) && !v.action_pending(id));
        assert_eq!(b.drain().count(), 0);

        publish(&mut v, &mut b, owner, 7, EventKind::Registered);
        v.refresh_worker(owner, 7, false, true, true).unwrap();
        assert_eq!(v.ims_start_ready(owner), Ok(true));
        start_call(&mut b, &v, owner, id, true, |number| {
            assert_eq!(number, "0008");
            Ok(())
        })
        .unwrap();
        let update = v
            .prepare(&mut b, owner, 2, 2, voice::cs::Request::Start(id))
            .unwrap();
        let Some(voice::Intent::Ims(t)) = update.intent else {
            panic!()
        };
        let voice::Operation::Single(ticket) = t.operation else {
            panic!()
        };
        assert_eq!(
            (ticket.owner(), ticket.object(), ticket.action()),
            (owner, id, Submit::Start)
        );
        let mut issued = 0;
        let update = v
            .dispatch_ims(&mut b, t, 3, |binding, serial, command| {
                assert_eq!((binding, serial), (owner, 2));
                assert!(matches!(command, ims::Command::Dial("0008")));
                issued += 1;
                Ok(ims::Receipt {
                    key: ims::Key {
                        binding,
                        serial: 31,
                    },
                    serial: Some(serial),
                    delivery: ims::Delivery::Unknown,
                })
            })
            .unwrap();
        assert_eq!(update.reply.unwrap().result, Err(Error::Timeout));
        assert_eq!(issued, 1);
        assert_eq!(b.unresolved(), Some(ticket));
        assert_eq!(
            start_call(&mut b, &v, owner, id, false, |_| unreachable!()),
            Err(Error::InProgress)
        );
        assert_eq!(v.take_ims(&b, t, 4).err(), Some(Error::Stale));
        assert_eq!(b.unresolved(), Some(ticket));
    }
}

#[test]
fn pending_or_uncertain_start_never_reenters_preflight() {
    let mut b = roster();
    let owner = b.line(Slot::Two).owner;
    let id = b
        .create_call(Selection::Explicit(owner.slot), "001".into())
        .unwrap();
    check_dial(&mut b, owner, id, |_| Ok(())).unwrap();
    let Start::Submit(ticket) = b.begin(id, Submit::Start, 7).unwrap() else {
        panic!()
    };
    b.drain().for_each(drop);
    for lost in [false, true] {
        if lost {
            assert_eq!(b.finish(ticket, Outcome::Unknown, 8), Err(Error::Timeout));
        }
        assert_eq!(
            check_dial(&mut b, owner, id, |_| unreachable!()),
            Err(Error::InProgress)
        );
        assert!(b.unresolved() == Some(ticket));
        assert_eq!(
            b.object(id).unwrap().state,
            State::Call(CallState::Draft, Reason::None)
        );
        assert!(b.drain().next().is_none());
    }
}

#[test]
fn other_ussd_invocation_and_primary_ussi_own_the_shared_dialogue() {
    for slot in Slot::ALL {
        for other_idle in [false, true] {
            for invocation in [None, Some(Slot::One), Some(Slot::Two)] {
                for ussi in [false, true] {
                    let free = other_idle
                        && (invocation.is_none() || invocation == Some(slot))
                        && (slot == Slot::One || !ussi);
                    assert_eq!(ussd_busy(slot, other_idle, invocation, ussi), !free);
                }
            }
        }
    }
}

#[test]
fn live_methods_and_properties_are_declared_once_under_their_own_interfaces() {
    for slot in Slot::ALL {
        let b = roster();
        let owner = b.line(slot).owner;
        for voice in [false, true] {
            let mut fields = Interfaces::from([(
                MODEM.into(),
                Props::from([("Sim".into(), value(sim(slot)))]),
            )]);
            overlay(
                slot,
                &mut fields,
                voice.then(|| Props::from([("Calls".into(), value(Vec::<ObjectPath>::new()))])),
                Props::from([("Messages".into(), value(Vec::<ObjectPath>::new()))]),
                Props::from([("State".into(), value(1u32))]),
            );
            let xml = describe(&fields, &[], methods, signals);
            assert_eq!(fields[MODEM]["Sim"].0.as_str(), Some(&*sim(slot)));
            for (iface, property, method) in [
                (VOICE, "Calls", "ListCalls"),
                (MESSAGING, "Messages", "List"),
                (USSD, "State", "Cancel"),
            ] {
                let expected = usize::from(iface != VOICE || voice);
                for tag in [
                    format!("<interface name=\"{iface}\">"),
                    format!("<property name=\"{property}\" "),
                    format!("<method name=\"{method}\">"),
                ] {
                    assert_eq!(xml.matches(&tag).count(), expected);
                }
            }
            let request = Message::new_method_call(MM, modem(slot), USSD, "Cancel").unwrap();
            let decoded = decode(
                &b,
                &modem(slot),
                USSD,
                "Cancel",
                &request,
                #[cfg(not(feature = "service"))]
                false,
            )
            .unwrap();
            assert_eq!(decoded.owner, owner);
            assert!(matches!(decoded.action, Action::Cancel));
            for target in [sim(slot), ROOT.into()] {
                let invalid = decode(
                    &b,
                    &target,
                    USSD,
                    "Cancel",
                    &request,
                    #[cfg(not(feature = "service"))]
                    false,
                );
                assert!(matches!(invalid, Err(Error::NotFound)));
            }
        }
    }
}

#[test]
fn deferred_success_needs_one_fresh_check_on_the_same_slot() {
    use dbus::arg::Variant;
    for slot in Slot::ALL {
        let mut b = roster();
        let owner = b.line(slot).owner;
        let sms = b
            .create_sms(Selection::Explicit(slot), "002".into(), "fixture".into())
            .unwrap();
        let call = b
            .create_call(Selection::Explicit(slot), "001".into())
            .unwrap();
        let sms = child(sms, b.object(sms).unwrap().state);
        let call = child(call, b.object(call).unwrap().state);
        let invoke = || Message::new_method_call(MM, ROOT, EXT, "Invoke").unwrap();
        for mut request in [
            Message::new_method_call(MM, modem(slot), USSD, "Cancel").unwrap(),
            Message::new_method_call(MM, call, CALL, "Hangup").unwrap(),
            Message::new_method_call(MM, sms.clone(), SMS, "Send").unwrap(),
            invoke()
                .append3(modem(slot), owner.generation, sms)
                .append2("Send", Vec::<Variant<String>>::new()),
            invoke()
                .append3(modem(slot), owner.generation, modem(slot))
                .append2("Initiate", vec![Variant("fixture")]),
        ] {
            request.set_serial(55);
            let text = request
                .read4::<ObjectPath, u64, ObjectPath, &str>()
                .is_ok_and(|(_, _, _, method)| method == "Initiate");
            let sent = request.interface().as_deref() == Some(SMS)
                || request
                    .read4::<ObjectPath, u64, ObjectPath, &str>()
                    .is_ok_and(|(_, _, _, method)| method == "Send");
            for fresh in [
                None,
                Some(owner),
                Some(Binding {
                    generation: 8,
                    ..owner
                }),
                Some(b.line(Slot::ALL[1 - slot as usize]).owner),
            ] {
                let mut completed = Completion {
                    owner,
                    serial: 16,
                    result: Ok(if text {
                        Response::Text("fixture".into())
                    } else {
                        Response::Empty
                    }),
                };
                let mut count = 0;
                guard_reply(owner, &request, &mut completed, |expected| {
                    assert_eq!(expected, owner);
                    count += 1;
                    fresh == Some(expected)
                });
                assert_eq!(count, 1);
                assert_eq!(completed.serial, 16);
                let reply = sms_reply::reply(&request, completed.result);
                let m = if fresh == Some(owner) {
                    reply.unwrap()
                } else {
                    let error = reply.unwrap_err();
                    assert!(error.errorname().ends_with(".Core.Aborted"));
                    if sent {
                        assert_eq!(
                            error.description(),
                            "SMS result is unknown. Do not retry automatically."
                        );
                    }
                    error.to_message(&request)
                };
                assert_eq!(m.get_reply_serial(), Some(55));
                assert_eq!(
                    m.msg_type() == dbus::MessageType::MethodReturn,
                    fresh == Some(owner)
                );
            }
        }
        assert!(b.unresolved().is_none());
    }
}

#[test]
fn stale_receipts_unknown_results_and_other_interfaces_never_reenter_io() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 1,
        };
        let request = Message::new_method_call(MM, modem(slot), USSD, "Respond").unwrap();
        for error in [
            Error::Timeout,
            Error::Aborted,
            Error::InProgress,
            Error::Rejected,
        ] {
            let mut c = Completion {
                owner,
                serial: 1,
                result: Err(error),
            };
            guard_reply(owner, &request, &mut c, |_| panic!());
            assert_eq!(c.result.err(), Some(error));
        }
        let mut c = Completion {
            owner,
            serial: 2,
            result: Ok(Response::UssdFailure("dialogue expired".into())),
        };
        guard_reply(owner, &request, &mut c, |_| panic!());
        assert!(matches!(c.result, Ok(Response::UssdFailure(ref s)) if s == "dialogue expired"));
        c.result = Ok(Response::Empty);
        guard_reply(
            Binding {
                generation: 2,
                ..owner
            },
            &request,
            &mut c,
            |_| panic!(),
        );
        for (interface, method) in [(SIMPLE, "Connect"), (MODEM, "Enable"), (EXT, "GetSnapshot")] {
            let other = Message::new_method_call(MM, modem(slot), interface, method).unwrap();
            guard_reply(owner, &other, &mut c, |_| panic!());
            assert!(matches!(c.result, Ok(Response::Empty)));
        }
        c.owner.generation = 0;
        guard_reply(c.owner, &request, &mut c, |_| panic!());
        assert_eq!(c.result.err(), Some(Error::Aborted));
    }
}
