//! Synthetic bus messages only. The real decoder, generation view, route
//! gate and completion formatter run without a bus, sender or transport.
use super::*;
use dbus::arg::{ArgType, Variant};

fn invoke(slot: Slot, epoch: u64, method: &str, target: ObjectPath, serial: u32) -> Message {
    let args = if method == "Initiate" {
        vec![Variant("*100#".to_string())]
    } else {
        vec![]
    };
    let mut m = Message::new_method_call(MM, ROOT, EXT, "Invoke")
        .unwrap()
        .append3(modem(slot), epoch, target)
        .append2(method, args);
    m.set_serial(serial);
    m
}

fn decode(
    view: &View,
    backend: &Backend,
    request: &Message,
) -> std::result::Result<Command, Error> {
    api::decode_with_generation(
        backend,
        ROOT,
        EXT,
        "Invoke",
        request,
        #[cfg(not(feature = "service"))]
        false,
        |b, epoch| view.epoch(b.slot as usize, b.generation) == Some(epoch),
    )
}

fn failure_of(mut answer: Message, serial: u32, suffix: &str, reason: &str) {
    assert_eq!(answer.get_reply_serial(), Some(serial));
    assert_eq!(answer.msg_type(), MessageType::Error);
    let error = answer.as_result().unwrap_err();
    let expected = format!("{MM}.Error.Core.{suffix}");
    assert_eq!(error.name(), Some(expected.as_str()));
    assert_eq!(error.message(), Some(reason));
}

fn backend() -> Backend {
    let mut core = Backend::new(NonZeroU32::new(2).unwrap());
    for slot in Slot::ALL {
        core.update_line(Line {
            owner: Binding {
                slot,
                generation: 1,
            },
            state: LineState::Home,
        })
        .unwrap();
    }
    core
}

#[test]
fn request_requires_a_live_mm_owner_then_the_callers_existing_permission() {
    let mut request = Message::new_method_call(MM, ROOT, EXT, "GetSnapshot").unwrap();
    request.set_serial(18);
    let owner_gone =
        require_authority(false, || panic!("cannot check the caller after withdrawal"));
    failure_of(
        owner_gone.unwrap_err().to_message(&request),
        18,
        "WrongState",
        "operation refused",
    );
    for mutating in [false, true] {
        for uid in [None, Some(99), Some(7)] {
            for same in [false, true] {
                let allowed = require_authority(true, || {
                    view::authorize(
                        Some(":1.8"),
                        7,
                        mutating,
                        |_| uid,
                        |_| {
                            assert!(mutating && uid == Some(7));
                            same
                        },
                    )
                });
                if uid == Some(7) && (same || !mutating) {
                    assert!(allowed.is_ok());
                } else {
                    failure_of(
                        allowed.unwrap_err().to_message(&request),
                        18,
                        "Unauthorized",
                        "operation refused",
                    );
                }
            }
        }
    }
}

#[test]
fn radio_between_admission_and_completion_cannot_rebind_the_request_or_its_draft() {
    for slot in Slot::ALL {
        let mut b = backend();
        let owner = b.line(slot).owner;
        let mut grants = View::default();
        grants.refresh([1; 2]).unwrap();
        let draft = b
            .draft_sms(owner, "00001".into(), "fixture".into(), Default::default())
            .unwrap();
        let path = child(draft, b.object(draft).unwrap().state);
        let request = invoke(slot, 1, "Send", path.clone(), 32);
        let command = decode(&grants, &b, &request).unwrap();
        assert_eq!(command.owner, owner);
        let can_send = |view: &View| {
            route(&command.action, 0x47, |id| {
                assert_eq!(id, draft);
                view.child(slot as usize, owner.generation, id.raw())
                    .map(|_| ())
                    .ok_or(Error::WrongState)
            })
        };
        assert_eq!(can_send(&grants), Ok(()));
        let pending = Pending::capture(owner, request, true, || grants.generations());
        grants.observe_blocked(Some(true));
        assert_eq!(grants.generations(), [0; 2]);
        assert!(matches!(
            decode(&grants, &b, &pending.request),
            Err(Error::WrongState)
        ));
        assert_eq!(can_send(&grants), Err(Error::WrongState));
        grants.observe_blocked(Some(false));
        // Even a radio recovery before a second poll must retire serial 1.
        assert_eq!(grants.update([1; 2], Some(true), || draft.raw()), Ok(true));
        assert!(matches!(
            decode(&grants, &b, &pending.request),
            Err(Error::WrongState)
        ));
        let replacement = invoke(slot, 2, "Send", path, 33);
        assert!(decode(&grants, &b, &replacement).is_ok());
        assert_eq!(can_send(&grants), Err(Error::WrongState));
        let answer = pending
            .finish(
                Completion {
                    owner,
                    serial: 1,
                    result: Ok(api::Response::Empty),
                },
                b.line(slot).owner,
                &grants,
                grants.generations(),
            )
            .unwrap();
        failure_of(
            answer,
            32,
            "WrongState",
            a22x_sms_core::failure_message(Error::WrongState),
        );
        assert_eq!(b.object(draft).unwrap().owner, owner);
        assert_eq!(b.object(draft).unwrap().state, State::Sms(SmsState::Draft));
        assert!(b.unresolved().is_none());
    }
}

#[test]
fn late_paired_success_checks_both_slots_while_private_replies_keep_their_own_scope() {
    for slot in Slot::ALL {
        let b = backend();
        let owner = b.line(slot).owner;
        for paired in [false, true] {
            for changed in [None, Some(Slot::One), Some(Slot::Two)] {
                let mut v = View::default();
                v.refresh([1; 2]).unwrap();
                let request = invoke(slot, 1, "Initiate", modem(slot), 19);
                let command = decode(&v, &b, &request).unwrap();
                assert_eq!(route(&command.action, 0x47, |_| panic!()), Ok(()));
                let pending = Pending::capture(owner, request, paired, || {
                    assert!(paired);
                    v.generations()
                });
                if let Some(other) = changed {
                    let mut pair = [1; 2];
                    pair[other as usize] = 2;
                    v.refresh(pair).unwrap();
                }
                let physical = Binding {
                    slot,
                    generation: v.generations()[slot as usize],
                };
                let response = pending
                    .finish(
                        Completion {
                            owner,
                            serial: 41,
                            result: Ok(api::Response::Text("fixture".into())),
                        },
                        physical,
                        &v,
                        v.generations(),
                    )
                    .unwrap();
                if changed == Some(slot) || (paired && changed.is_some()) {
                    failure_of(response, 19, "WrongState", "operation refused");
                } else {
                    assert_eq!(response.get_reply_serial(), Some(19));
                    assert_eq!(response.msg_type(), MessageType::MethodReturn);
                    assert_eq!(response.iter_init().arg_type(), ArgType::Array);
                    let body = response.read1::<Vec<Variant<String>>>().unwrap();
                    assert_eq!(body.len(), 1);
                    assert_eq!(body[0].0, "fixture");
                }
            }
        }
    }
}

#[test]
fn completion_during_outage_preserves_inner_failure_but_never_a_success_body() {
    for slot in Slot::ALL {
        let mut b = backend();
        let owner = b.line(slot).owner;
        let draft = b
            .draft_sms(owner, "00001".into(), "fixture".into(), Default::default())
            .unwrap();
        for (verb, result, code, detail) in [
            (
                "Send",
                Err(Error::Aborted),
                "Aborted",
                a22x_sms_core::failure_message(Error::Aborted),
            ),
            (
                "Send",
                Err(Error::Timeout),
                "Timeout",
                a22x_sms_core::failure_message(Error::Timeout),
            ),
            (
                "Initiate",
                Ok(api::Response::UssdFailure("dialogue expired".into())),
                "Failed",
                "dialogue expired",
            ),
            (
                "Initiate",
                Ok(api::Response::Text("fixture".into())),
                "WrongState",
                "operation refused",
            ),
            (
                "Cancel",
                Ok(api::Response::Empty),
                "WrongState",
                "operation refused",
            ),
        ] {
            let mut view = View::default();
            view.refresh([1; 2]).unwrap();
            let target = if verb == "Send" {
                child(draft, b.object(draft).unwrap().state)
            } else {
                modem(slot)
            };
            let request = invoke(slot, 1, verb, target, 88);
            let cmd = decode(&view, &b, &request).unwrap();
            let flags = if verb == "Cancel" { 0x4f } else { 0x47 };
            route(&cmd.action, flags, |id| {
                assert_eq!(id, draft);
                assert_eq!(view.child(slot as usize, 1, id.raw()), Some(1));
                Ok(())
            })
            .unwrap();
            let pending = Pending::capture(owner, request, true, || view.generations());
            view.update([1; 2], None, || 0).unwrap();
            let answer = pending
                .finish(
                    Completion {
                        owner,
                        serial: 10,
                        result,
                    },
                    owner,
                    &view,
                    view.generations(),
                )
                .unwrap();
            failure_of(answer, 88, code, detail);
        }
    }
}

#[test]
fn ordinary_mm_completion_does_not_depend_on_the_adapters_grant() {
    let owner = Binding {
        slot: Slot::Two,
        generation: 1,
    };
    let mut request = Message::new_method_call(MM, modem(owner.slot), USSD, "Cancel").unwrap();
    request.set_serial(25);
    let pending = Pending::capture(owner, request, true, || panic!("ordinary method"));
    let v = View::default();
    let answer = pending
        .finish(
            Completion {
                owner,
                serial: 25,
                result: Ok(api::Response::Empty),
            },
            owner,
            &v,
            [0; 2],
        )
        .unwrap();
    assert_eq!(answer.get_reply_serial(), Some(25));
    assert_eq!(answer.msg_type(), MessageType::MethodReturn);
    assert_eq!(answer.iter_init().arg_type(), ArgType::Invalid);
}
