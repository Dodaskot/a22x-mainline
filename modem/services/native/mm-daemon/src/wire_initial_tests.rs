//! Pure snapshots with no transport or command writer.
use super::*;

fn snapshot(first: u32, last: u32) -> Ring {
    use std::fmt::Write;
    let mut raw = String::new();
    for n in first..=last {
        writeln!(raw, "{n} 3 ipc{} 8001/2 0c07032481", n % 2).unwrap();
    }
    Ring::parse(raw.into_bytes(), Kind::Sec).unwrap()
}

#[test]
fn an_empty_open_then_a_full_ring_skips_only_pre_owner_history() {
    let opened = Ring::parse(Vec::new(), Kind::Sec).unwrap().head();
    assert_eq!(opened, 0);
    let at_bind = snapshot(2, 65);
    assert_eq!(at_bind.count, events::MAX_ROWS);
    // Reproduce the old scan's failure from the open-time cursor. The
    // strict check used to authorize a write must still reject that gap.
    assert!(matches!(at_bind.since(opened), Err(Error::Aborted)));
    let mut initial = InitialSec::default();
    initial.bind(at_bind.head(), true, true);
    let floor = initial.passive_floor(opened, true);
    assert_eq!(floor, 65);
    assert!(at_bind.since(floor).unwrap().is_empty());
    assert_eq!(initial.passive_floor(opened, false), opened);
    assert!(Ring::passive(Err(Error::InProgress), Kind::Sec, floor)
        .unwrap()
        .is_none());

    // Bind the other slot after a post-cut refusal on the first one.
    // The second slot's later initial head cannot swallow that receipt.
    initial.bind(snapshot(3, 66).head(), false, true);
    let later = snapshot(4, 67);
    let fresh = later.since(initial.passive_floor(opened, true)).unwrap();
    let [first, second] = fresh else {
        panic!("both fresh rows must survive")
    };
    assert_eq!((first.sequence, second.sequence), (66, 67));
    assert_eq!(later.fields(first).next(), Some(b"ipc0".as_slice()));
    assert_eq!(later.fields(second).next(), Some(b"ipc1".as_slice()));
    assert_eq!(later.fields(first).last(), Some(b"0c07032481".as_slice()));
    assert!(later
        .since(initial.passive_floor(67, true))
        .unwrap()
        .is_empty());

    // With SIM2 first, a SIM1 bind at 67 must still retain SIM2's 67.
    let mut reversed = InitialSec::default();
    reversed.bind(66, true, true);
    reversed.bind(67, false, true);
    assert_eq!(
        later.since(reversed.passive_floor(opened, true)).unwrap(),
        &[*second]
    );
}

#[test]
fn an_empty_first_binding_is_final_even_when_the_last_slot_is_replaced() {
    let mut initial = InitialSec::default();
    initial.bind(0, true, true);
    initial.bind(5, false, true);
    initial.bind(10, true, true);
    assert_eq!(initial.passive_floor(0, true), 0);
    assert_eq!(initial.passive_floor(3, true), 3);
    let next = snapshot(1, 10);
    assert_eq!(
        next.since(initial.passive_floor(0, true)).unwrap().len(),
        10
    );
    assert!(matches!(
        snapshot(2, 10).since(initial.passive_floor(0, true)),
        Err(Error::Aborted)
    ));
}

#[test]
fn old_owners_uncertainty_and_post_binding_gaps_cannot_be_reseeded() {
    for (vacant, idle) in [(false, true), (true, false), (false, false)] {
        let mut initial = InitialSec::default();
        initial.bind(65, vacant, idle);
        initial.bind(75, true, true);
        assert_eq!(initial.passive_floor(1, true), 1);
    }
    let mut initial = InitialSec::default();
    initial.bind(65, true, true);
    initial.bind(80, true, true);
    let floor = initial.passive_floor(0, true);
    assert_eq!(floor, 65);
    assert!(matches!(snapshot(67, 80).since(floor), Err(Error::Aborted)));
    assert!(matches!(snapshot(62, 64).since(floor), Err(Error::Stale)));
    assert!(matches!(
        snapshot(72, 81).since(initial.passive_floor(70, true)),
        Err(Error::Aborted)
    ));
}
