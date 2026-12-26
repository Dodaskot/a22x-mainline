// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use a22x_telephony::subscription::Slot;

const S: u64 = 1_000_000_000;
/// The driver's window for a reply, in the record's own words.
const ACK: u16 = 0x8000;

fn owner(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 5,
    }
}

fn empty(slot: Slot) -> Record {
    Record {
        slot,
        run_ns: 7,
        card_epoch: 3,
        card_event: 5,
        id: 0,
        seq: 0,
        phase: Phase::None,
        kind: Kind::None,
        requested: 0,
        value: None,
        sent_ns: 0,
        active_ns: 0,
        received_ns: 0,
        faults: 0,
    }
}

fn reply(before: Record, ask: Ask, requested: u8, value: u16) -> Record {
    Record {
        id: before.id + 1,
        phase: Phase::Reply,
        kind: if ask == Ask::Set {
            Kind::Set
        } else {
            Kind::Get
        },
        requested,
        value: Some(value),
        ..before
    }
}

/// A modem which answers each command with `ack` and holds `held`.
struct Modem {
    record: Record,
    held: u16,
    ack: u16,
    takes: bool,
    sent: Vec<Ask>,
    now: u64,
}

impl Modem {
    fn new(slot: Slot, held: u16) -> Self {
        Self {
            record: empty(slot),
            held,
            ack: ACK,
            takes: true,
            sent: vec![],
            now: S,
        }
    }

    fn run(&mut self, wanted: u32) -> (Vec<Step>, End) {
        let mut change = Change::new(owner(self.record.slot), wanted, &self.record).unwrap();
        let mut steps = vec![];
        for _ in 0..200 {
            self.now += S / 10;
            let step = change.step(Some(&self.record), self.now);
            match step {
                Step::Wait => {}
                Step::Send(ask) => {
                    self.sent.push(ask);
                    change.sent(ask, self.record, self.now);
                    let requested = if ask == Ask::Set {
                        code(wanted).unwrap()
                    } else {
                        0
                    };
                    if ask == Ask::Set && self.takes {
                        self.held = requested.into();
                    }
                    let value = if ask == Ask::Set { self.ack } else { self.held };
                    self.record = reply(self.record, ask, requested, value);
                }
                Step::Taken => steps.push(step),
                Step::End(end) => return (steps, end),
            }
        }
        panic!("no end")
    }
}

#[test]
fn both_directions_send_one_command_and_read_it_back() {
    for slot in Slot::ALL {
        for (held, wanted, now) in [(75, 14, 11), (11, 30, 75), (11, 6, 3), (3, 14, 11)] {
            let mut m = Modem::new(slot, held);
            assert_eq!(
                m.run(wanted),
                (vec![Step::Taken], End::Holds { sent: true })
            );
            assert_eq!(m.sent, [Ask::Read, Ask::Set, Ask::Read]);
            assert_eq!(m.held, now);
        }
    }
}

/// 23.12.: the modem had taken 5G, the file said 4G, and every new request
/// for 5G was refused because the last record was that of a command.
#[test]
fn a_mode_which_the_modem_holds_already_needs_no_command() {
    let mut m = Modem::new(Slot::One, 75);
    m.record = reply(empty(Slot::One), Ask::Set, 75, ACK);
    m.record.id = 6;
    assert_eq!(m.run(30), (vec![], End::Holds { sent: false }));
    assert_eq!(m.sent, [Ask::Read]);
}

#[test]
fn a_mere_reading_never_sends_a_command() {
    let first = empty(Slot::Two);
    for held in [11, 75, 99] {
        let mut c = Change::new(owner(Slot::Two), 14, &first).unwrap().reading();
        assert_eq!(c.step(Some(&first), S), Step::Send(Ask::Read));
        c.sent(Ask::Read, first, S);
        let end = match held {
            11 => End::Holds { sent: false },
            75 => End::Other(Some(30)),
            _ => End::Other(None),
        };
        let answer = reply(first, Ask::Read, 0, held);
        assert_eq!(c.step(Some(&answer), 2 * S), Step::End(end));
    }
}

#[test]
fn a_refusal_and_another_result_are_not_taken_for_the_choice() {
    let mut m = Modem::new(Slot::Two, 11);
    (m.ack, m.takes) = (0x8001, false);
    assert_eq!(m.run(6), (vec![], End::Other(Some(14))));
    assert_eq!(m.sent, [Ask::Read, Ask::Set, Ask::Read]);
    let mut m = Modem::new(Slot::Two, 11);
    m.takes = false;
    assert_eq!(m.run(6), (vec![Step::Taken], End::Other(Some(14))));
    // Asked again before it is believed, the command never repeated.
    assert_eq!(m.sent.iter().filter(|a| **a == Ask::Set).count(), 1);
    assert_eq!(m.sent.len(), 5);
    let mut m = Modem::new(Slot::Two, 99);
    m.takes = false;
    assert_eq!(m.run(6).1, End::Other(None));
}

#[test]
fn a_dropped_command_is_repeated_and_a_silent_modem_ends_it() {
    let first = empty(Slot::One);
    let mut c = Change::new(owner(Slot::One), 14, &first).unwrap();
    for n in 0..TRIES {
        let at = u64::from(n) * S + S;
        assert_eq!(c.step(Some(&first), at), Step::Send(Ask::Read));
        c.sent(Ask::Read, first, at);
        assert_eq!(c.step(Some(&first), at + DROPPED_NS - 1), Step::Wait);
        let last = c.step(Some(&first), at + DROPPED_NS);
        let expected = if n + 1 < TRIES {
            Step::Wait
        } else {
            Step::End(End::Silent)
        };
        assert_eq!(last, expected);
    }
    // On its way and never answered: no second one.
    for phase in [Phase::Wait, Phase::Unconfirmed, Phase::Expired] {
        let mut c = Change::new(owner(Slot::One), 14, &first).unwrap();
        c.sent(Ask::Read, first, S);
        let mut open = reply(first, Ask::Read, 0, 0);
        (open.phase, open.value) = (phase, None);
        if phase != Phase::Expired {
            assert_eq!(c.step(Some(&open), 21 * S), Step::Wait);
        }
        assert_eq!(c.step(Some(&open), 22 * S), Step::End(End::Silent));
    }
}

/// 24.12.: the answer to a change came 5.9 s after the command. One which
/// never comes says nothing about what the modem holds either.
#[test]
fn a_slow_answer_counts_and_after_a_missing_one_the_modem_is_read_again() {
    let first = empty(Slot::One);
    let mut wait = reply(first, Ask::Set, 11, 0);
    (wait.phase, wait.value) = (Phase::Wait, None);
    let mut c = Change::new(owner(Slot::One), 14, &first).unwrap();
    c.sent(Ask::Set, first, S);
    assert_eq!(c.step(Some(&wait), 6 * S), Step::Wait);
    let taken = reply(first, Ask::Set, 11, ACK);
    assert_eq!(c.step(Some(&taken), 6 * S + 930_000_000), Step::Taken);
    // Without an answer, after the driver's limit or damaged at once.
    let mut lost = wait;
    lost.phase = Phase::Expired;
    let mut damaged = wait;
    (damaged.phase, damaged.faults) = (Phase::Ambiguous, 1);
    for (record, seen, again) in [(lost, 22 * S, 22 * S), (damaged, 2 * S, 7 * S)] {
        for held in [Some(11), Some(1), None] {
            let mut c = Change::new(owner(Slot::One), 14, &first).unwrap();
            c.sent(Ask::Set, first, S);
            assert_eq!(c.step(Some(&record), seen), Step::Wait);
            assert_eq!(c.step(Some(&record), again - 1), Step::Wait);
            assert_eq!(c.step(Some(&record), again), Step::Send(Ask::Read));
            c.sent(Ask::Read, record, again);
            let mut read = reply(record, Ask::Read, 0, held.unwrap_or(0));
            let end = match held {
                Some(11) => End::Holds { sent: true },
                Some(_) => End::Other(Some(2)),
                None => {
                    (read.phase, read.value) = (Phase::Expired, None);
                    End::Silent
                }
            };
            assert_eq!(c.step(Some(&read), again + 1), Step::End(end));
        }
    }
}

#[test]
fn a_taken_command_without_a_last_reading_stays_taken() {
    let first = empty(Slot::One);
    let mut c = Change::new(owner(Slot::One), 14, &first).unwrap();
    c.sent(Ask::Set, first, S);
    assert!(c.commanded());
    let taken = reply(first, Ask::Set, 11, ACK);
    assert_eq!(c.step(Some(&taken), 2 * S), Step::Taken);
    assert_eq!(c.step(Some(&taken), 2 * S), Step::Send(Ask::Read));
    c.sent(Ask::Read, taken, 2 * S);
    let mut lost = reply(taken, Ask::Read, 0, 0);
    (lost.phase, lost.value) = (Phase::Expired, None);
    assert_eq!(c.step(Some(&lost), 9 * S), Step::End(End::Taken));
}

#[test]
fn another_card_another_run_and_a_foreign_answer_are_told_apart() {
    let first = empty(Slot::One);
    for change in [
        |r: &mut Record| r.run_ns += 1,
        |r: &mut Record| r.card_epoch += 1,
        |r: &mut Record| r.card_event += 1,
        |r: &mut Record| r.slot = Slot::Two,
    ] {
        let mut c = Change::new(owner(Slot::One), 14, &first).unwrap();
        c.sent(Ask::Read, first, S);
        let mut other = reply(first, Ask::Read, 0, 11);
        change(&mut other);
        assert_eq!(c.step(Some(&other), S + 1), Step::End(End::Gone));
    }
    // An answer to somebody else's command proves nothing.
    let mut c = Change::new(owner(Slot::One), 14, &first).unwrap();
    c.sent(Ask::Set, first, S);
    let foreign = reply(first, Ask::Set, 75, ACK);
    assert_eq!(c.step(Some(&foreign), S + 1), Step::Wait);
    assert_eq!(c.step(Some(&foreign), S + 2), Step::Send(Ask::Read));
    assert_eq!(c.step(None, S + 3), Step::Wait);
    assert!(Change::new(owner(Slot::Two), 14, &first).is_none());
    assert!(Change::new(owner(Slot::One), 8, &first).is_none());
}
