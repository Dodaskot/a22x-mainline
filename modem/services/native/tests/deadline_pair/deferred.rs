//! Complete the owner Create and Cancel tickets in memory. Successful
//! Create must reach exactly one Send before the path is returned.
use super::*;
#[path = "cases.rs"]
mod cases;
#[path = "compare.rs"]
mod compare;
#[path = "reply.rs"]
mod headers;

fn exercise(c: cases::Case, limit: Duration) -> (&'static str, &'static str) {
    let slot = Slot::try_from(c.slot).unwrap();
    let cancel = c.method == "Cancel";
    let before = Instant::now();
    let t = ticket(slot, cancel);
    let start = t.deadline - limit;
    assert!(start >= before && start <= Instant::now());
    let now = start + Duration::from_millis(c.ms);
    let deadline = t.deadline;
    let mut q = Queue::default();
    let serial = t.serial;
    let draft: ObjectPath = "/org/freedesktop/ModemManager1/SMS/7".into();
    let message = if c.rejected() {
        headers::refusal(OWNER, serial)
    } else if cancel {
        cancelled()
    } else {
        reply(OWNER, serial).append1(vec![value(draft.clone())])
    };
    if cancel {
        q.cancel = Some(t);
        assert!(q.take_cancel(OWNER, &reply(REPLACEMENT, serial)).is_none());
        if c.held() {
            let mut caller = Message::new_method_call(OFONO, "/line", OF_USSD, "Initiate")
                .unwrap()
                .append1("*123#");
            caller.set_sender(Some(CLIENT.into()));
            caller.set_serial(22);
            q.hold_cancel_failure(
                of_error(Error::Rejected).to_message(&caller),
                MethodErr::from(("org.ofono.Error.Terminated", "cancelled")).to_message(&caller),
                deadline,
            )
            .unwrap();
        }
    } else {
        q.create = Some((t, vec![]));
        assert!(q.take_create(OWNER, &reply(REPLACEMENT, serial)).is_none());
    }
    assert_eq!(q.wait(start), limit);
    assert_eq!(q.wait(now), deadline.saturating_duration_since(now));
    let mut expired = q.take_expired(now);
    let current = !c.lost();
    let (answer, original) = if now >= deadline {
        assert_eq!(expired.len(), 1 + usize::from(c.held()));
        (expired.pop().unwrap(), expired.pop())
    } else if cancel {
        assert!(expired.is_empty());
        let t = q.take_cancel(OWNER, &message).unwrap();
        // The synthetic queue check above owns the time transition. The
        // regular completion path still validates the frame and idle state.
        let result = t.cancellation(current, &message, || {
            assert!(current && !c.rejected());
            true
        });
        let (original, terminate) = q.resolve_cancel(current, &result);
        assert_eq!(terminate, !current || !c.rejected());
        let answer = t.answer(result);
        if answer.msg_type() == MessageType::MethodReturn {
            assert_eq!(answer.iter_init().arg_type(), dbus::arg::ArgType::Invalid);
        }
        (answer, original)
    } else {
        assert!(expired.is_empty());
        let (t, before) = q.take_create(OWNER, &message).unwrap();
        let mut io = sms::create::fixture::Trace::new(t.key, now, current);
        let answer = sms::create::submit_created(&mut io, t, &before, &message);
        io.verify(&answer, current && !c.rejected());
        (answer, None)
    };
    assert!(!q.busy_create() && !q.busy_cancel());
    assert!(q.take_create(OWNER, &message).is_none());
    assert!(q.take_cancel(OWNER, &message).is_none());
    let late = headers::refusal(OWNER, serial);
    assert!(q.take_create(OWNER, &late).is_none() && q.take_cancel(OWNER, &late).is_none());
    assert!(q.original(false).is_none());
    assert!(q.take_expired(deadline).is_empty());
    (
        headers::outcome(answer, CLIENT, if cancel { 19 } else { 18 }),
        original.map_or("-", |msg| headers::outcome(msg, CLIENT, 22)),
    )
}

#[test]
fn create_and_cancel_preserve_original_invocations() {
    compare::check(&["Create", "Cancel"], exercise);
}
