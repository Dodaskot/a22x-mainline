//! In-memory D-Bus messages, the real two-line backend and the one SMS queue.
use super::*;
use crate::{
    api::{self, sms_reply, Action, Response},
    bus::{mm_child, MM},
};
use a22x_sms_core::{Event, Request, State as Queue, Step};
use a22x_telephony::{
    backend::Backend,
    subscription::{Line, LineState, Service, Slot},
    Error,
};
use std::num::NonZeroU32;

// The stand-alone fixture of sms-service has no engine.
#[cfg(feature = "service")]
#[path = "sms_slot_contract_tests.rs"]
mod slot_contract;

fn lines() -> (Backend, [Binding; 2]) {
    let mut backend = Backend::new(NonZeroU32::MIN);
    let owners = Slot::ALL.map(|slot| {
        let owner = Binding {
            slot,
            generation: 1 + slot as u64,
        };
        backend
            .update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
        owner
    });
    (backend, owners)
}

fn path(id: Id) -> ObjectPath {
    child(id, State::Sms(SmsState::Draft))
}

fn decode(backend: &Backend, request: &Message) -> Result<api::Command, Error> {
    api::decode(
        backend,
        &request.path().unwrap(),
        &request.interface().unwrap(),
        &request.member().unwrap(),
        request,
        #[cfg(not(feature = "service"))]
        false,
    )
}

fn create(backend: &mut Backend, owner: Binding) -> Id {
    // The .12 explicit profile has no legacy Send alias or mirror.
    backend.prefer(Service::Messaging, Slot::ALL[1 - owner.slot as usize]);
    let mut request = Message::new_method_call(MM, modem(owner.slot), MESSAGING, "Create")
        .unwrap()
        .append1(Props::from([
            ("number".into(), value("00 (12)".to_owned())),
            ("text".into(), value("test".to_owned())),
            ("delivery-report-request".into(), value(true)),
        ]));
    request.set_serial(50);
    let command = decode(backend, &request).unwrap();
    assert_eq!(command.owner, owner);
    let Action::Create(number, text, options) = command.action else {
        panic!("expected Create")
    };
    let id = backend.draft_sms(owner, number, text, options).unwrap();
    let object = backend.object(id).unwrap();
    assert_eq!(object.owner, owner);
    let (_, mut fields) = mm_child(object);
    project(&mut fields, object.direction, SmsState::Draft, None);
    assert_eq!(fields["Number"].0.as_str(), Some("0012"));
    assert_eq!(fields["PduType"].0.as_u64(), Some(2));
    assert_eq!(fields["Storage"].0.as_u64(), Some(0));
    assert_eq!(fields["State"].0.as_u64(), Some(0));
    assert!(object.sms_options.delivery_report_request);
    let reply = api::reply(&request, Ok(Response::Path(path(id)))).unwrap();
    assert_eq!(reply.get_reply_serial(), Some(50));
    assert_eq!(reply.read1::<ObjectPath>().unwrap(), path(id));
    id
}

fn properties(message: &Message, target: &str, interface: &str) -> Props {
    assert_eq!(&*message.path().unwrap(), target);
    assert_eq!(message.interface().as_deref(), Some(PROPS));
    assert_eq!(message.member().as_deref(), Some("PropertiesChanged"));
    let (name, fields, invalid) = message.read3::<String, Props, Vec<String>>().unwrap();
    assert_eq!(name, interface);
    assert!(invalid.is_empty());
    fields
}

fn listing(message: &Message, owner: Binding, expected: &[Id]) {
    let fields = properties(message, &modem(owner.slot), MESSAGING);
    assert_eq!(fields.len(), 1);
    let paths = fields["Messages"]
        .0
        .as_iter()
        .unwrap()
        .map(|p| p.as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        paths,
        expected
            .iter()
            .map(|&id| path(id).to_string())
            .collect::<Vec<_>>()
    );
}

fn added(cache: &mut Published, owner: Binding, id: Id, batch: &[Id], expected: &[Id]) {
    let signals = cache
        .membership(
            Some(owner),
            owner,
            id,
            Some(Direction::Outgoing),
            batch.iter().copied().map(path).collect(),
        )
        .unwrap();
    let [changed, event] = signals.as_slice() else {
        panic!("expected Messages then Added")
    };
    listing(changed, owner, expected);
    assert_eq!(event.path().unwrap(), modem(owner.slot));
    assert_eq!(event.member().as_deref(), Some("Added"));
    assert_eq!(
        event.read2::<ObjectPath, bool>().unwrap(),
        (path(id), false)
    );
}

#[test]
fn create_and_delete_on_two_modems_compare_the_actual_messages_list() {
    let (mut backend, [one, two]) = lines();
    let mut published = Published::default();
    let a = create(&mut backend, one);
    let b = create(&mut backend, two);
    let c = create(&mut backend, one);
    added(&mut published, one, a, &[a, c], &[a]);
    added(&mut published, two, b, &[b], &[b]);
    added(&mut published, one, c, &[a, c], &[a, c]);
    let delete = |owner: Binding, id| {
        Message::new_method_call(MM, modem(owner.slot), MESSAGING, "Delete")
            .unwrap()
            .append1(path(id))
    };
    assert_eq!(
        decode(&backend, &delete(one, b)).err(),
        Some(Error::InvalidArgs)
    );
    for (owner, id) in [(one, a), (one, c), (two, b)] {
        let command = decode(&backend, &delete(owner, id)).unwrap();
        assert_eq!(command.owner, owner);
        assert!(matches!(command.action, Action::Delete(target) if target == id));
        backend.delete(owner, id).unwrap();
        assert_eq!(
            decode(&backend, &delete(owner, id)).err(),
            Some(Error::NotFound)
        );
    }
    // All removals were committed before the same drain. Do not put an
    // already withdrawn path back into the list to animate the deletions.
    for (owner, id, changed) in [(one, a, true), (one, c, false), (two, b, true)] {
        let signals = published
            .membership(Some(owner), owner, id, None, vec![])
            .unwrap();
        assert_eq!(signals.len(), 1 + usize::from(changed));
        if changed {
            listing(&signals[0], owner, &[]);
        }
        let event = signals.last().unwrap();
        assert_eq!(event.path().unwrap(), modem(owner.slot));
        assert_eq!(event.member().as_deref(), Some("Deleted"));
        assert_eq!(event.read1::<ObjectPath>().unwrap(), path(id));
        assert!(published
            .membership(Some(owner), owner, id, None, vec![])
            .is_none());
    }
}

fn check_state(
    published: &mut Published,
    backend: &Backend,
    queue: &Queue,
    id: Id,
    expected: SmsState,
    reference: u32,
) {
    let object = backend.object(id).unwrap();
    let state = queue.state(backend, id).unwrap();
    assert_eq!(state, expected);
    let changed = published.status(object, state).unwrap();
    let fields = properties(&changed, &path(id), SMS);
    assert_eq!(fields["State"].0.as_u64(), Some(u64::from(expected.mm())));
    assert_eq!(
        fields
            .get("MessageReference")
            .map(|v| v.0.as_u64().unwrap()),
        (reference != 0).then_some(u64::from(reference))
    );
    assert_eq!(fields.len(), 1 + usize::from(reference != 0));
    let (_, mut view) = mm_child(object);
    project(&mut view, object.direction, state, None);
    assert_eq!(view["State"].0.as_u64(), fields["State"].0.as_u64());
    assert_eq!(
        view["MessageReference"].0.as_u64(),
        Some(u64::from(reference))
    );
    assert!(published.status(object, state).is_none());
}

fn submit(backend: &mut Backend, queue: &mut Queue, owner: Binding) {
    let ticket = queue.next(backend, 5).unwrap().unwrap();
    assert_eq!(ticket.owner(), owner);
    assert!(matches!(
        queue.request(backend, ticket, 10, 5),
        Ok(Request::Lookup { .. })
    ));
    let centre = Event {
        slot: owner.slot,
        sequence: Some(11),
        command: 0x040a,
        kind: 2,
        data: &[3, 0x91, 0x21, 0xf3, 0, 0, 0, 0, 0, 0, 0, 0],
    };
    assert_eq!(queue.observe(backend, owner, 6, centre), Ok(Step::Ready));
    assert_eq!(queue.next(backend, 7), Ok(Some(ticket)));
    assert!(matches!(
        queue.request(backend, ticket, 11, 7),
        Ok(Request::Submit { .. })
    ));
}

fn check_reply(completion: a22x_sms_core::Completion, expected: Result<u8, Error>) {
    assert_eq!(completion.result, expected);
    let mut request =
        Message::new_method_call(MM, path(completion.intent.id), SMS, "Send").unwrap();
    request.set_serial(completion.intent.serial as u32);
    let mut reply = sms_reply::reply(&request, completion.result.map(|_| Response::Empty))
        .unwrap_or_else(|error| error.to_message(&request));
    assert_eq!(reply.get_reply_serial(), request.get_serial());
    match expected {
        Ok(_) => assert!(reply.as_result().is_ok()),
        Err(code) => {
            let error = reply.as_result().unwrap_err();
            let name = format!("{MM}.Error.Core.{}", code.mm());
            assert_eq!(error.name(), Some(name.as_str()));
            assert_eq!(error.message(), Some(a22x_sms_core::failure_message(code)));
        }
    }
}

#[test]
fn sent_requires_the_same_live_published_object_for_direct_and_wrapped_replies() {
    use dbus::arg::Variant;
    for slot in Slot::ALL {
        for reference in [0u8, 41] {
            let (mut b, owners) = lines();
            let owner = owners[slot as usize];
            let other = owners[1 - slot as usize];
            let mut queue = Queue::default();
            let mut published = Published::default();
            let id = create(&mut b, owner);
            added(&mut published, owner, id, &[id], &[id]);
            let direct = Message::new_method_call(MM, path(id), SMS, "Send").unwrap();
            let wrapped = |line: Binding| {
                Message::new_method_call(MM, ROOT, EXT, "Invoke")
                    .unwrap()
                    .append3(modem(line.slot), 91u64, path(id))
                    .append2("Send", Vec::<Variant<String>>::new())
            };
            let requests = [direct, wrapped(owner)];
            let check = |cache: &Published, b: &Backend, q: &Queue, expected: Option<Id>| {
                for request in &requests {
                    assert_eq!(
                        cache
                            .sent(owner, request, id, reference, b, q)
                            .map(|o| o.id),
                        expected
                    );
                    assert!(cache.sent(other, request, id, reference, b, q).is_none());
                    assert!(cache
                        .sent(owner, request, id, reference ^ 1, b, q)
                        .is_none());
                }
                assert!(cache
                    .sent(owner, &wrapped(other), id, reference, b, q)
                    .is_none());
            };
            let job = queue.prepare(&mut b, owner, 1, 1, id).unwrap();
            check_state(&mut published, &b, &queue, id, SmsState::Sending, 0);
            submit(&mut b, &mut queue, owner);
            b.update_line(Line {
                owner,
                state: LineState::Searching,
            })
            .unwrap();
            assert_eq!(queue.expire(&mut b, job.deadline_ns - 2), Ok(Step::Ignored));
            assert_eq!(queue.delete(&mut b, owner, id), Err(Error::InProgress));
            check(&published, &b, &queue, None);
            let data = [0, 0, 0, reference];
            let receipt = Event {
                slot,
                sequence: Some(12),
                command: 0x0401,
                kind: 3,
                data: &data,
            };
            assert_eq!(
                queue.observe(&mut b, owner, job.deadline_ns - 1, receipt),
                Ok(Step::Confirmed { reference })
            );
            let done = queue.pop_completion().unwrap();
            assert_eq!((done.intent, done.result), (job, Ok(reference)));
            // The object has committed but the client has not seen State=5 yet.
            check(&published, &b, &queue, None);
            check_state(
                &mut published,
                &b,
                &queue,
                id,
                SmsState::Sent,
                reference.into(),
            );
            check(&published, &b, &queue, Some(id));
            // A matched status report announces DeliveryState once and
            // never touches State or MessageReference.
            assert!(published
                .status(b.object(id).unwrap(), SmsState::Sent)
                .is_none());
            for status in [0x20u8, 0] {
                b.set_sms_delivery(owner, id, status).unwrap();
                let message = published
                    .status(b.object(id).unwrap(), SmsState::Sent)
                    .unwrap();
                let fields = properties(&message, &path(id), SMS);
                assert_eq!(fields.len(), 1);
                assert_eq!(fields["DeliveryState"].0.as_u64(), Some(status.into()));
                assert!(published
                    .status(b.object(id).unwrap(), SmsState::Sent)
                    .is_none());
                let (_, view) = mm_child(b.object(id).unwrap());
                assert_eq!(view["DeliveryState"].0.as_u64(), Some(status.into()));
                assert_eq!(view["State"].0.as_u64(), Some(5));
            }
            b.update_line(Line {
                owner,
                state: LineState::Roaming,
            })
            .unwrap();
            assert!(published
                .status(b.object(id).unwrap(), SmsState::Sent)
                .is_none());
            check(&published, &b, &queue, Some(id));
            // Delete is now legal. Even before its signal drains the cached
            // receipt must not release a success for a vanished object.
            queue.delete(&mut b, owner, id).unwrap();
            check(&published, &b, &queue, None);
            let events = published
                .membership(Some(owner), owner, id, None, vec![])
                .unwrap();
            listing(&events[0], owner, &[]);
            assert_eq!(events[1].member().as_deref(), Some("Deleted"));
            check(&published, &b, &queue, None);
            assert!(queue.pop_completion().is_none());
        }
    }
}

#[test]
fn recycled_zero_reference_is_scoped_to_the_original_sent_path() {
    for slot in Slot::ALL {
        let (mut b, owners) = lines();
        let owner = owners[slot as usize];
        let mut queue = Queue::default();
        let mut published = Published::default();
        let first = create(&mut b, owner);
        let second = create(&mut b, owner);
        added(&mut published, owner, first, &[first, second], &[first]);
        added(
            &mut published,
            owner,
            second,
            &[first, second],
            &[first, second],
        );
        for (serial, id, sequence) in [(1, first, 12), (2, second, 13)] {
            let job = queue
                .prepare(&mut b, owner, serial, if serial == 1 { 1 } else { 9 }, id)
                .unwrap();
            check_state(&mut published, &b, &queue, id, SmsState::Sending, 0);
            if id == first {
                submit(&mut b, &mut queue, owner);
            } else {
                let ticket = queue.next(&mut b, 10).unwrap().unwrap();
                assert!(matches!(
                    queue.request(&mut b, ticket, 12, 10),
                    Ok(Request::Submit { .. })
                ));
            }
            let receipt = Event {
                slot,
                sequence: Some(sequence),
                command: 0x0401,
                kind: 3,
                data: &[0; 4],
            };
            let now = if id == first { 8 } else { 11 };
            assert_eq!(
                queue.observe(&mut b, owner, now, receipt),
                Ok(Step::Confirmed { reference: 0 })
            );
            let done = queue.pop_completion().unwrap();
            assert_eq!((done.intent, done.result), (job, Ok(0)));
            check_state(&mut published, &b, &queue, id, SmsState::Sent, 0);
        }
        for (target, wrong) in [(first, second), (second, first)] {
            let request = Message::new_method_call(MM, path(target), SMS, "Send").unwrap();
            assert!(published
                .sent(owner, &request, wrong, 0, &b, &queue)
                .is_none());
            // A second callback cannot overwrite the published reference.
            let late = Object {
                id: target,
                owner,
                direction: Direction::Outgoing,
                number: String::new(),
                text: None,
                sms_options: Default::default(),
                sms_reference: Some(19),
                delivery_status: None,
                sms_class: None,
                sms_replace: None,
                sms_report: false,
                state: State::Sms(SmsState::Sent),
            };
            assert!(published.status(&late, SmsState::Sent).is_none());
            assert_eq!(
                published
                    .sent(owner, &request, target, 0, &b, &queue)
                    .map(|o| o.id),
                Some(target)
            );
            assert!(published
                .sent(owner, &request, target, 19, &b, &queue)
                .is_none());
        }
        assert!(queue.pop_completion().is_none());
    }
}

#[test]
fn reconciliation_without_a_reference_cannot_satisfy_an_expired_send() {
    use a22x_telephony::backend::Outcome;
    for slot in Slot::ALL {
        let (mut b, owners) = lines();
        let owner = owners[slot as usize];
        let mut queue = Queue::default();
        let mut published = Published::default();
        let id = create(&mut b, owner);
        added(&mut published, owner, id, &[id], &[id]);
        let request = Message::new_method_call(MM, path(id), SMS, "Send").unwrap();
        let job = queue.prepare(&mut b, owner, 1, 1, id).unwrap();
        check_state(&mut published, &b, &queue, id, SmsState::Sending, 0);
        submit(&mut b, &mut queue, owner);
        let issued = queue.issued(&b).unwrap();
        b.update_line(Line {
            owner,
            state: LineState::Searching,
        })
        .unwrap();
        assert_eq!(queue.expire(&mut b, job.deadline_ns), Ok(Step::Timeout));
        check_state(&mut published, &b, &queue, id, SmsState::Uncertain, 0);
        check_reply(queue.pop_completion().unwrap(), Err(Error::Timeout));
        assert!(published.sent(owner, &request, id, 0, &b, &queue).is_none());
        // Independent later evidence can settle the fence, but a missing
        // reference must remain distinct from an actual zero reference.
        queue
            .reconcile(&mut b, issued.ticket, 1, Outcome::Confirmed)
            .unwrap();
        assert_eq!(b.object(id).unwrap().sms_reference, None);
        check_state(&mut published, &b, &queue, id, SmsState::Sent, 0);
        assert!(published.sent(owner, &request, id, 0, &b, &queue).is_none());
        assert!(queue.pop_completion().is_none());
    }
}

#[test]
fn refusal_finishes_once_then_only_the_queued_line_gets_its_delayed_reference() {
    for reference in [0u8, 41] {
        let (mut backend, [one, two]) = lines();
        let mut published = Published::default();
        let mut queue = Queue::default();
        let [a, b] = [one, two].map(|owner| {
            let id = create(&mut backend, owner);
            added(&mut published, owner, id, &[id], &[id]);
            let serial = owner.generation;
            queue
                .prepare(&mut backend, owner, serial, serial, id)
                .unwrap();
            check_state(&mut published, &backend, &queue, id, SmsState::Sending, 0);
            assert_eq!(
                queue.delete(&mut backend, owner, id),
                Err(Error::InProgress)
            );
            id
        });
        assert_eq!(
            backend.object(b).unwrap().state,
            State::Sms(SmsState::Draft)
        );
        let ticket = queue.next(&mut backend, 3).unwrap().unwrap();
        assert_eq!(queue.refuse(&mut backend, ticket, 4), Ok(Step::Rejected));
        check_state(&mut published, &backend, &queue, a, SmsState::Failed, 0);
        check_reply(queue.pop_completion().unwrap(), Err(Error::Rejected));
        assert!(published
            .status(backend.object(a).unwrap(), SmsState::Sending)
            .is_none());
        submit(&mut backend, &mut queue, two);
        let result = [0, 0, 0, reference];
        let response = |sequence| Event {
            slot: two.slot,
            sequence: Some(sequence),
            command: 0x0401,
            kind: 3,
            data: &result,
        };
        assert_eq!(
            queue.observe(&mut backend, two, 8, response(11)),
            Ok(Step::Ignored)
        );
        assert!(published
            .status(backend.object(b).unwrap(), SmsState::Sending)
            .is_none());
        assert!(queue.pop_completion().is_none());
        assert_eq!(
            queue.observe(&mut backend, two, 9, response(12)),
            Ok(Step::Confirmed { reference })
        );
        check_state(
            &mut published,
            &backend,
            &queue,
            b,
            SmsState::Sent,
            reference.into(),
        );
        check_reply(queue.pop_completion().unwrap(), Ok(reference));
        assert!(queue.pop_completion().is_none());
        assert!(published
            .status(backend.object(b).unwrap(), SmsState::Sending)
            .is_none());
    }
}

#[test]
fn timeout_closes_both_deferred_requests_without_reusing_the_old_generation() {
    let (mut backend, [one, two]) = lines();
    let mut published = Published::default();
    let mut queue = Queue::default();
    let [first, follower] = [one, two].map(|owner| {
        let id = create(&mut backend, owner);
        added(&mut published, owner, id, &[id], &[id]);
        let serial = owner.generation;
        let job = queue
            .prepare(&mut backend, owner, serial, serial, id)
            .unwrap();
        check_state(&mut published, &backend, &queue, id, SmsState::Sending, 0);
        job
    });
    submit(&mut backend, &mut queue, one);
    assert_eq!(
        queue.expire(&mut backend, first.deadline_ns),
        Ok(Step::Timeout)
    );
    for (job, state) in [(first, SmsState::Uncertain), (follower, SmsState::Failed)] {
        check_state(&mut published, &backend, &queue, job.id, state, 0);
        let reply = queue.pop_completion().unwrap();
        assert_eq!(reply.intent, job);
        check_reply(reply, Err(Error::Timeout));
        // Even a refused follower whose native object remains Draft cannot
        // go back to Sending after its terminal callback.
        assert!(published
            .status(backend.object(job.id).unwrap(), SmsState::Sending)
            .is_none());
    }
    assert!(queue.pop_completion().is_none());
    assert_eq!(queue.require_resolved(), Err(Error::WrongState));
    let next = Binding {
        generation: 3,
        ..two
    };
    backend
        .update_line(Line {
            owner: next,
            state: LineState::Home,
        })
        .unwrap();
    assert!(published
        .membership(Some(next), two, follower.id, None, vec![])
        .is_none());
    let new = create(&mut backend, next);
    added(&mut published, next, new, &[new], &[new]);
    assert!(published
        .membership(Some(next), two, follower.id, None, vec![path(new)])
        .is_none());
    let late = Event {
        slot: one.slot,
        sequence: Some(12),
        command: 0x0401,
        kind: 3,
        data: &[0, 0, 0, 41],
    };
    assert_eq!(
        queue.observe(&mut backend, one, first.deadline_ns + 1, late),
        Ok(Step::Ignored)
    );
    assert!(queue.pop_completion().is_none());
    for (id, expected) in [(first.id, SmsState::Uncertain), (new, SmsState::Draft)] {
        assert_eq!(queue.state(&backend, id), Ok(expected));
        assert!(published
            .status(backend.object(id).unwrap(), expected)
            .is_none());
    }
    assert_eq!(queue.require_resolved(), Err(Error::WrongState));
}
