//! The MM Send response only permits inspection. State=5 is the proof
//! of success and a terminal child is visible until the idle turn.
use super::*;
#[path = "cases.rs"]
mod cases;
#[path = "compare.rs"]
mod compare;

#[test]
fn send_ack_and_idle_withdrawal() {
    compare::check(&["Send"], |case, limit| {
        let slot = Slot::try_from(case.slot).unwrap();
        let sent = Instant::now();
        let now = sent + Duration::from_millis(case.ms);
        let mut queue = create::fixture::submitted(slot, sent);
        let item = queue.pending.as_mut().unwrap();
        assert_eq!(item.deadline, sent + limit);
        let (key, path) = (item.key, item.path.clone());
        let err = case
            .rejected()
            .then_some("org.freedesktop.ModemManager1.Error.Core.Failed");
        let reply = ack(OWNER, 31, err);
        assert!(item.take_ack(OWNER, &ack(":1.49", 31, err)).is_none());
        assert_eq!(item.serial, Some(31));
        visible_state(&queue, key, &path, "pending");
        let (initial, gets) = receipts::acknowledge(&mut queue, now, &reply, Some(0));
        let changed = if case.rejected() {
            assert_eq!(gets, 0);
            initial.unwrap()
        } else {
            assert_eq!(gets, 1);
            assert!(initial.is_none());
            visible_state(&queue, key, &path, "pending");
            receipts::change(&mut queue, now, Some(5), Some(5)).unwrap()
        };
        let (field, Variant(state)) = changed.read2::<String, Variant<String>>().unwrap();
        assert_eq!(field, "State");
        let state = match state.as_str() {
            "sent" => "sent",
            "failed" => "failed",
            _ => panic!("missing terminal State"),
        };
        visible_state(&queue, key, &path, state);
        assert!(queue.finish(Completion::Failed).is_none());
        let removed = queue.idle(true).unwrap();
        assert_eq!(removed.member().as_deref(), Some("MessageRemoved"));
        assert_eq!(removed.read1::<ObjectPath>().unwrap(), path);
        assert!(queue.listing(key).is_empty() && queue.idle(true).is_none());
        (state, "-")
    });
}
