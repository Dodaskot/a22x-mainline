//! In-memory Authority1 requests, child publication and delayed SMS replies.
use super::super::sms_publication::{self, Published};
use super::*;
use a22x_sms_core::{Event, Request, State as Queue, Step};
use a22x_telephony::backend::Direction;
use dbus::arg::Variant;

fn invoke(owner: Binding, target: ObjectPath, action: &str, body: Vec<Value>) -> Message {
    let mut m = Message::new_method_call(MM, ROOT, EXT, "Invoke")
        .unwrap()
        .append3(modem(owner.slot), owner.generation, target)
        .append2(action, body);
    m.set_serial(18);
    m
}

fn decode(view: &View, b: &Backend, request: &Message) -> Command {
    api::decode_with_generation(
        b,
        ROOT,
        EXT,
        "Invoke",
        request,
        #[cfg(not(feature = "service"))]
        false,
        |owner, epoch| view.epoch(owner.slot as usize, owner.generation) == Some(epoch),
    )
    .unwrap()
}

#[test]
fn create_then_delayed_send_publishes_the_same_pinned_child_before_reply() {
    for slot in Slot::ALL {
        let mut b = Backend::new(NonZeroU32::MIN);
        let owners = Slot::ALL.map(|slot| {
            let owner = Binding {
                slot,
                generation: 7 + slot as u64,
            };
            b.update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
            owner
        });
        let owner = owners[slot as usize];
        let mut view = View::default();
        view.refresh(owners.map(|o| o.generation)).unwrap();
        let create = invoke(
            owner,
            modem(slot),
            "Create",
            vec![value(properties! {
                "number" => "00".to_owned(), "text" => "x".to_owned(),
                "delivery-report-request" => true
            })],
        );
        let command = decode(&view, &b, &create);
        assert_eq!(command.owner, owner);
        route(&command.action, 2, |_| panic!()).unwrap();
        let Action::Create(number, text, options) = command.action else {
            panic!()
        };
        let id = b.draft_sms(owner, number, text, options).unwrap();
        let object = b.object(id).unwrap();
        let path = child(id, object.state);
        let response = api::reply(&create, Ok(api::Response::Path(path.clone()))).unwrap();
        let paths = response.read1::<Vec<Variant<ObjectPath>>>().unwrap();
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].0, path);
        let mut published = Published::default();
        let events = published
            .membership(
                Some(owner),
                owner,
                id,
                Some(Direction::Outgoing),
                vec![path.clone()],
            )
            .unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].path().unwrap(), modem(slot));
        let (_, fields, _) = events[0].read3::<String, Props, Vec<String>>().unwrap();
        let listed = fields["Messages"]
            .0
            .as_iter()
            .unwrap()
            .map(|entry| entry.as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(listed, [&*path]);
        let (_, draft) = mm_child(object);
        assert_eq!(draft["PduType"].0.as_u64(), Some(2));
        assert_eq!(draft["State"].0.as_u64(), Some(0));
        let mut q = Queue::default();
        assert!(!q.pending(id));
        let mut send = invoke(owner, path.clone(), "Send", vec![]);
        send.set_serial(19);
        let command = decode(&view, &b, &send);
        route(&command.action, 2, |target| {
            assert_eq!(target, id);
            assert_eq!(
                view.child(slot as usize, owner.generation, id.raw()),
                Some(owner.generation)
            );
            Ok(())
        })
        .unwrap();
        assert!(matches!(command.action, Action::Send(target) if target == id));
        let pending = Pending::capture(owner, send, true, || view.generations());
        let job = q.prepare(&mut b, owner, 3, 0, id).unwrap();
        assert!(q.pending(id));
        assert!(published
            .status(b.object(id).unwrap(), SmsState::Sending)
            .is_some());
        let ticket = q.next(&mut b, 1).unwrap().unwrap();
        assert!(matches!(
            q.request(&mut b, ticket, 10, 1),
            Ok(Request::Lookup { .. })
        ));
        let centre = Event {
            slot,
            sequence: Some(11),
            command: 0x040a,
            kind: 2,
            data: &[1, 0x91, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        };
        assert_eq!(q.observe(&mut b, owner, 2, centre), Ok(Step::Ready));
        assert_eq!(q.next(&mut b, 3), Ok(Some(ticket)));
        assert!(matches!(
            q.request(&mut b, ticket, 11, 3),
            Ok(Request::Submit { .. })
        ));
        let receipt = |seq| Event {
            slot,
            sequence: Some(seq),
            command: 0x0401,
            kind: 3,
            data: &[0, 0, 0, 17],
        };
        assert_eq!(q.observe(&mut b, owner, 4, receipt(11)), Ok(Step::Ignored));
        assert!(q.pending(id) && q.pop_completion().is_none());
        assert_eq!(
            q.observe(&mut b, owner, job.deadline_ns - 1, receipt(12)),
            Ok(Step::Confirmed { reference: 17 })
        );
        let done = q.pop_completion().unwrap();
        assert_eq!(done.intent, job);
        assert!(!q.pending(id) && !q.uncertain(slot) && !done.uncertain);
        let object = b.object(id).unwrap();
        assert_eq!(object.owner, owner);
        assert_eq!(
            view.child(slot as usize, owner.generation, id.raw()),
            Some(owner.generation)
        );
        let state = q.state(&b, id).unwrap();
        assert_eq!(state, SmsState::Sent);
        let (_, mut pinned) = mm_child(object);
        sms_publication::project(&mut pinned, object.direction, state, None);
        let changed = published.status(object, state).unwrap();
        assert_eq!(changed.path().unwrap(), path);
        let (interface, changed, _) = changed.read3::<String, Props, Vec<String>>().unwrap();
        assert_eq!(interface, SMS);
        for (name, value) in [("State", 5), ("MessageReference", 17)] {
            assert_eq!(changed[name].0.as_u64(), Some(value));
            assert_eq!(pinned[name].0.as_u64(), Some(value));
        }
        assert_eq!(pinned["DeliveryState"].0.as_u64(), Some(0x100));
        assert!(published.status(object, state).is_none());
        let answer = pending
            .finish(
                Completion {
                    owner,
                    serial: done.intent.serial,
                    result: done
                        .result
                        .map(|reference| api::Response::SmsSent { id, reference }),
                },
                owner,
                &view,
                view.generations(),
            )
            .unwrap();
        assert_eq!(answer.get_reply_serial(), Some(19));
        assert!(answer.read1::<Vec<Variant<String>>>().unwrap().is_empty());
        assert!(q.pop_completion().is_none());
    }
}

#[test]
fn mismatched_send_completion_is_local_and_never_releases_the_other_result() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 1,
        };
        let id = api::sms_reply::fixture_id(owner);
        let mut view = View::default();
        view.refresh([1; 2]).unwrap();
        let current = view.generations();
        for wrong in [
            Binding {
                generation: 2,
                ..owner
            },
            Binding {
                slot: Slot::ALL[1 - slot as usize],
                ..owner
            },
        ] {
            for wrapped in [true, false] {
                for (result, expected) in [
                    (
                        Ok(api::Response::SmsSent { id, reference: 0 }),
                        Error::Aborted,
                    ),
                    (
                        Ok(api::Response::Text("fixture".to_owned())),
                        Error::Aborted,
                    ),
                    (Err(Error::Rejected), Error::Aborted),
                    (Err(Error::Aborted), Error::Aborted),
                    (Err(Error::Timeout), Error::Timeout),
                ] {
                    let path = child(id, State::Sms(SmsState::Sent));
                    let mut request = if wrapped {
                        invoke(owner, path, "Send", vec![])
                    } else {
                        Message::new_method_call(MM, path, SMS, "Send").unwrap()
                    };
                    request.set_serial(73);
                    let pending = Pending::capture(owner, request, true, || current);
                    let completion = Completion {
                        owner: wrong,
                        serial: 81,
                        result,
                    };
                    let mut reply = pending.finish(completion, owner, &view, current).unwrap();
                    assert_eq!(reply.get_reply_serial(), Some(73));
                    let failure = reply.as_result().unwrap_err();
                    let name = format!("{MM}.Error.Core.{}", expected.mm());
                    assert_eq!(failure.name(), Some(name.as_str()));
                    assert_eq!(
                        failure.message(),
                        Some(a22x_sms_core::failure_message(expected))
                    );
                }
            }
            // This exception is specific to Send, not a generic permission
            // to accept a mismatched reply on another service.
            let request = invoke(owner, modem(slot), "Cancel", vec![]);
            let pending = Pending::capture(owner, request, true, || current);
            let completion = Completion {
                owner: wrong,
                serial: 82,
                result: Err(Error::Timeout),
            };
            assert!(pending.finish(completion, owner, &view, current).is_err());
        }
    }
}

#[test]
fn replacement_keeps_only_the_send_uncertainty_and_no_previous_body() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 1,
        };
        let replacement = Binding {
            generation: 2,
            ..owner
        };
        let id = api::sms_reply::fixture_id(owner);
        for wrapped in [true, false] {
            for (result, expected) in [
                (Err(Error::Timeout), Error::Timeout),
                (Err(Error::Aborted), Error::Aborted),
                (
                    Ok(api::Response::SmsSent { id, reference: 0 }),
                    Error::Aborted,
                ),
                (
                    Ok(api::Response::Text("fixture".to_owned())),
                    Error::WrongState,
                ),
                (Err(Error::Rejected), Error::WrongState),
            ] {
                let target = child(id, State::Sms(SmsState::Sent));
                let mut m = if wrapped {
                    invoke(owner, target, "Send", vec![])
                } else {
                    Message::new_method_call(MM, target, SMS, "Send").unwrap()
                };
                m.set_serial(41);
                let mut view = View::default();
                view.refresh([1; 2]).unwrap();
                let pending = Pending::capture(owner, m, true, || view.generations());
                let mut generations = [1; 2];
                generations[slot as usize] = 2;
                view.refresh(generations).unwrap();
                let mut answer = pending
                    .finish(
                        Completion {
                            owner,
                            serial: 11,
                            result,
                        },
                        replacement,
                        &view,
                        view.generations(),
                    )
                    .unwrap();
                assert_eq!(answer.get_reply_serial(), Some(41));
                let error = answer.as_result().unwrap_err();
                let name = format!("{MM}.Error.Core.{}", expected.mm());
                assert_eq!(error.name(), Some(name.as_str()));
                assert_eq!(
                    error.message(),
                    Some(a22x_sms_core::failure_message(expected))
                );
            }
        }
    }
}
