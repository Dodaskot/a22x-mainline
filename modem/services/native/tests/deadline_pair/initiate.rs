//! The pending Initiate belongs to its original owner and client serial.
use super::*;
#[path = "cases.rs"]
mod cases;
#[path = "compare.rs"]
mod compare;
#[path = "reply.rs"]
mod headers;

#[test]
fn initiate_acceptance_and_expiry() {
    compare::check(&["Initiate"], |case, limit| {
        let slot = Slot::try_from(case.slot).unwrap();
        let sent = Instant::now();
        let now = sent + Duration::from_millis(case.ms);
        let mut active = session(slot, true, sent);
        assert_eq!(active.wait_at(sent), limit);
        assert!(active.take_reply(OWNER, &response(OTHER, 53)).is_none());
        let reply = if case.rejected() {
            headers::refusal(OWNER, 53)
        } else {
            response(OWNER, 53)
        };
        let answer = if let Some(expired) = active.take_expired(now) {
            assert!(now >= sent + limit);
            expired
        } else {
            let pending = active.take_reply(OWNER, &reply).unwrap();
            assert_eq!(pending.key, key(slot));
            pending.complete(&reply, true, now)
        };
        if answer.msg_type() == MessageType::MethodReturn {
            let (kind, dbus::arg::Variant(text)) = answer
                .read2::<String, dbus::arg::Variant<String>>()
                .unwrap();
            assert_eq!((kind.as_str(), text.as_str()), ("USSD", "ok"));
        }
        assert!(active.take_reply(OWNER, &reply).is_none());
        assert!(active.take_expired(sent + limit).is_none());
        (headers::outcome(answer, CLIENT, 18), "-")
    });
}
