// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use a22x_telephony::subscription::Slot;

const S: u64 = SECOND;

fn owner(generation: u64) -> Binding {
    Binding {
        slot: Slot::Two,
        generation,
    }
}

fn line() -> History {
    let mut h = History::default();
    h.follow(Some(owner(1)));
    h.state(Some(false), S);
    h
}

fn attempt(h: &mut History, at: u64, notes: &[Note]) {
    h.entry(Entry::Try(Kind::Initial), at);
    for note in notes {
        h.entry(Entry::Note(*note), at);
    }
}

#[test]
fn each_refusal_moves_the_next_try_as_the_worker_does() {
    let mut h = line();
    assert_eq!(h.next(S), None);
    let mut at = 10 * S;
    for pause in RETRY {
        // The question of the network, its refusal, the removal.
        attempt(
            &mut h,
            at,
            &[Note::Status(401), Note::Agreed, Note::Status(403)],
        );
        assert_eq!((h.attempt, h.why), (Some(at), Some(Why::Refused)));
        assert_eq!(h.next(at), Some(at + pause * S));
        h.entry(Entry::Try(Kind::Withdraw), at + S);
        h.entry(Entry::Note(Note::Withdrawn), at + 2 * S);
        // Removing a binding is no try, but the pause begins after it.
        assert_eq!(h.attempt, Some(at));
        assert_eq!(h.next(at + 2 * S), Some(at + (2 + pause) * S));
        at += (2 + pause) * S;
        assert_eq!(h.next(at), None);
    }
    // Never accepted: from now on once an hour.
    attempt(&mut h, at, &[Note::Timeout]);
    assert_eq!(h.why, Some(Why::NoAnswer));
    assert_eq!(h.next(at), Some(at + UNKNOWN_CARD * S));
    attempt(&mut h, at, &[Note::Registered(3600)]);
    h.state(Some(true), at);
    assert_eq!((h.why, h.next(at), h.changed), (None, None, Some(at)));
    // The first pause again.
    attempt(&mut h, at + S, &[Note::Status(503)]);
    h.state(Some(false), at + S);
    assert_eq!(h.next(at + S), Some(at + (1 + RETRY[0]) * S));
}

#[test]
fn a_try_with_two_endings_counts_once_and_a_question_is_no_refusal() {
    let mut h = line();
    attempt(&mut h, S, &[Note::Status(401)]);
    assert!(h.trying() && h.why.is_none());
    h.entry(
        Entry::Note(Note::Refused(a22x_ims_access::Error::Challenge)),
        S,
    );
    h.entry(Entry::Note(Note::Status(500)), S);
    assert_eq!((h.why, h.failures), (Some(Why::Sim), 1));
    // Refused with keys is a refusal, also with 401.
    attempt(
        &mut h,
        S,
        &[Note::Status(401), Note::Agreed, Note::Status(401)],
    );
    assert_eq!((h.why, h.failures), (Some(Why::Refused), 2));
}

#[test]
fn another_card_a_new_worker_and_a_gap_keep_the_times_apart() {
    let mut h = line();
    attempt(&mut h, 5 * S, &[Note::Status(403)]);
    // A moment without a reading is neither a loss nor a new time.
    h.state(Some(true), 6 * S);
    h.state(None, 7 * S);
    h.state(Some(true), 8 * S);
    assert_eq!(h.changed, Some(6 * S));
    h.state(Some(false), 9 * S);
    assert_eq!(h.changed, Some(9 * S));
    h.ended(Some(40 * S));
    assert_eq!(h.next(9 * S), Some(40 * S));
    h.worker(2);
    h.state(Some(false), 41 * S);
    assert_eq!((h.next(41 * S), h.failures), (None, 0));
    attempt(&mut h, 42 * S, &[Note::Status(403)]);
    // The timer of the removed card does not reach the next one.
    h.follow(Some(owner(2)));
    assert!(h.owned(owner(2)) && !h.owned(owner(1)));
    assert_eq!((h.why, h.attempt, h.next(42 * S)), (None, None, None));
}
