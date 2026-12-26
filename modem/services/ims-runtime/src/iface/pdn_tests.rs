//! Anonymous calls1 snapshots, no files, clocks, descriptors or devices.
use super::*;
use crate::iface::Plan;
use std::collections::VecDeque;

const LINE: Binding = Binding {
    slot: Slot::Two,
    generation: 3,
};
const OTHER: Binding = Binding {
    slot: Slot::One,
    ..LINE
};
const GENERATION: Generation = Generation {
    run_ns: 8,
    epoch: 5,
    card_event: 1,
};
const SAMPLE: Sample = Sample {
    generation: GENERATION,
    sim_ready: true,
    ps_act: 33,
    ps: 2,
    helper_running: false,
    link: Link::Missing,
};
const DEFINE: [u8; 8] = [0x80, 1, 2, 0x0d, 1, 3, 0, 0x80];
const ACTIVATE: [u8; 8] = [0x80, 1, 2, 0x0d, 4, 3, 0, 0x80];
const OTHER_ROW: &[u8] = &[0x02, 0x00, 0x03];

#[derive(Default)]
struct Synthetic {
    writes: Vec<(Reservation, Action)>,
    reads: Vec<u32>,
    rows: VecDeque<Row>,
    submit_result: Option<Result<Delivery, Error>>,
    final_error: bool,
}
impl Port for Synthetic {
    fn submit(&mut self, key: Reservation, command: Command<'_>) -> Result<Delivery, Error> {
        let action = match command {
            Command::Ims2Define => Action::Define,
            Command::Ims2Activate => Action::Activate,
            _ => panic!("unexpected command class"),
        };
        self.writes.push((key, action));
        self.submit_result.take().unwrap_or(Ok(Delivery::Written))
    }
    fn next(&mut self, after: u32) -> Result<Option<Row>, Error> {
        self.reads.push(after);
        if self.rows.is_empty() && self.final_error {
            Err(Error::Aborted)
        } else {
            Ok(self.rows.pop_front())
        }
    }
}

fn reserve(m: &mut Interface, action: Action) -> Reservation {
    let (serial, tag, floor, at) = match action {
        Action::Define => (10, 70, 5, 1),
        Action::Activate => (11, 71, 8, 8),
        _ => unreachable!(),
    };
    Reservation {
        intent: m.issue(LINE, serial, at, SAMPLE, action).unwrap(),
        tag,
        channel: FileName::Calls1,
        floor,
        deadline_ns: at + 20,
    }
}

fn begin() -> (Interface, Reservation, Synthetic) {
    let mut m = Interface::new(LINE).unwrap();
    let key = reserve(&mut m, Action::Define);
    let mut port = Synthetic::default();
    assert_eq!(
        m.submit_pdn(key, 2, SAMPLE, &mut port),
        Ok(Delivery::Written)
    );
    (m, key, port)
}

fn defined() -> (Interface, Reservation, Synthetic) {
    let (mut m, key, mut port) = begin();
    port.rows.push_back(Row::parse(key, 6, &DEFINE));
    assert_eq!(
        m.poll_pdn(key, 3, Some(SAMPLE), &mut port),
        Ok(Some(Outcome::Confirmed))
    );
    m.complete(key.intent, Outcome::Confirmed).unwrap();
    (m, key, port)
}

#[test]
fn written_is_pending_until_one_current_verdict_for_each_separately_admitted_stage() {
    let (mut m, first, mut port) = begin();
    assert_eq!(
        m.complete(first.intent, Outcome::Confirmed),
        Err(Error::InProgress)
    );
    assert_eq!(m.plan(LINE, 2, Some(SAMPLE)), Ok(Plan::Blocked));
    assert_eq!(m.submit_pdn(first, 2, SAMPLE, &mut port), Err(Error::Stale));
    assert_eq!(m.poll_pdn(first, 3, Some(SAMPLE), &mut port), Ok(None));
    port.rows.push_back(Row::parse(first, 6, OTHER_ROW));
    assert_eq!(m.poll_pdn(first, 4, Some(SAMPLE), &mut port), Ok(None));
    port.rows.push_back(Row::parse(first, 7, &DEFINE));
    port.rows.push_back(Row::parse(first, 8, OTHER_ROW));
    assert_eq!(
        m.poll_pdn(first, 5, Some(SAMPLE), &mut port),
        Ok(Some(Outcome::Confirmed))
    );
    assert_eq!(port.reads, [5, 5, 6, 6, 7, 8]);
    assert_eq!(
        m.poll_pdn(first, 5, Some(SAMPLE), &mut port),
        Err(Error::Stale)
    );
    assert_eq!(m.plan(LINE, 6, Some(SAMPLE)), Ok(Plan::Blocked));
    m.complete(first.intent, Outcome::Confirmed).unwrap();
    assert_eq!(
        m.complete(first.intent, Outcome::Confirmed),
        Err(Error::Stale)
    );
    assert_eq!(
        m.plan(LINE, 7, Some(SAMPLE)),
        Ok(Plan::Request(Action::Activate))
    );
    let second = reserve(&mut m, Action::Activate);
    assert_eq!(
        m.submit_pdn(second, 9, SAMPLE, &mut port),
        Ok(Delivery::Written)
    );
    let alias = Sample {
        link: Link::Alias,
        ..SAMPLE
    };
    assert_eq!(m.poll_pdn(second, 10, Some(alias), &mut port), Ok(None));
    assert_eq!(
        m.poll_pdn(first, 10, Some(alias), &mut port),
        Err(Error::Stale)
    );
    port.rows.push_back(Row::parse(second, 9, &ACTIVATE));
    assert_eq!(
        m.poll_pdn(second, 11, Some(alias), &mut port),
        Ok(Some(Outcome::Confirmed))
    );
    m.complete(second.intent, Outcome::Confirmed).unwrap();
    assert_eq!(
        m.plan(LINE, 12, Some(alias)),
        Ok(Plan::Request(Action::Configure))
    );
    assert_eq!(
        port.writes,
        [(first, Action::Define), (second, Action::Activate)]
    );
}

fn fenced(mut m: Interface, key: Reservation, mut port: Synthetic) {
    let reads = port.reads.len();
    assert_eq!(
        m.complete(key.intent, Outcome::Confirmed),
        Err(Error::InProgress)
    );
    m.complete(key.intent, Outcome::Unknown).unwrap();
    assert_eq!(m.uncertain(), Some(key.intent));
    assert_eq!(
        m.reconcile(key.intent, Outcome::Confirmed),
        Err(Error::InProgress)
    );
    assert_eq!(
        m.plan(LINE, 1_000_000_000_000, Some(SAMPLE)),
        Ok(Plan::Blocked)
    );
    assert_eq!(
        m.poll_pdn(key, 1_000_000_000_000, Some(SAMPLE), &mut port),
        Err(Error::Stale)
    );
    assert_eq!(reads, port.reads.len());
    m.interrupt(LINE).unwrap();
    assert_eq!(
        m.rebind(Binding {
            generation: 4,
            ..LINE
        }),
        Err(Error::InProgress)
    );
}

#[test]
fn receipts_of_the_data_session_neither_end_nor_replace_our_own() {
    // The other session's receipt of another step alone proves nothing.
    let (mut m, key, mut port) = begin();
    port.rows.push_back(Row::parse(key, 6, &ACTIVATE));
    assert_eq!(m.poll_pdn(key, 3, Some(SAMPLE), &mut port), Ok(None));
    port.rows.push_back(Row::parse(key, 7, &DEFINE));
    port.rows.push_back(Row::parse(key, 8, &DEFINE));
    port.rows.push_back(Row::parse(key, 9, &ACTIVATE));
    assert_eq!(
        m.poll_pdn(key, 4, Some(SAMPLE), &mut port),
        Ok(Some(Outcome::Confirmed))
    );
    m.complete(key.intent, Outcome::Confirmed).unwrap();
}

#[test]
fn no_permission_from_truncation_wrong_kind_noncanonical_status_or_gap() {
    for bytes in [
        &DEFINE[..1],
        &DEFINE[..3],
        &DEFINE[..7],
        &[0x80, 1, 3, 0x0d, 1, 3, 0, 0x80],
        &[0x80, 1, 2, 0x0d, 1, 2, 0, 0x80],
        &[0x80, 1, 2, 0x0d, 1, 3, 0x80, 0],
        &[0x80, 1, 2, 0x0d, 1, 3, 1, 0x80],
        &[0x80, 1, 2, 0x0d, 1, 3, 0, 0x80, 0],
    ] {
        let (mut m, key, mut port) = begin();
        port.rows.push_back(Row::parse(key, 6, bytes));
        assert_eq!(
            m.poll_pdn(key, 3, Some(SAMPLE), &mut port),
            Ok(Some(Outcome::Unknown))
        );
        fenced(m, key, port);
    }
    for mode in 2..5 {
        let (mut m, key, mut port) = begin();
        port.rows.push_back(Row::parse(key, 6, &DEFINE));
        match mode {
            2 => port.rows.push_back(Row::parse(key, 8, OTHER_ROW)),
            3 => port.rows.push_back(Row::parse(key, 6, OTHER_ROW)),
            _ => port.final_error = true,
        }
        assert_eq!(
            m.poll_pdn(key, 3, Some(SAMPLE), &mut port),
            Ok(Some(Outcome::Unknown))
        );
        fenced(m, key, port);
    }
}

#[test]
fn mismatched_owner_channel_or_journal_row_cannot_satisfy_an_intent() {
    for mode in 0..12 {
        let (mut m, key, mut port) = begin();
        let mut row = key;
        let mut sequence = 6;
        match mode {
            0 => row.intent.binding = OTHER,
            1 => row.intent.binding.generation += 1,
            2 => row.intent.generation.run_ns += 1,
            3 => row.intent.generation.epoch += 1,
            4 => row.intent.generation.card_event += 1,
            5 => row.intent.serial += 1,
            6 => row.tag += 1,
            7 => row.channel = FileName::Calls,
            8 => row.floor += 1,
            9 => row.deadline_ns += 1,
            10 => sequence = 5,
            _ => sequence = 7,
        }
        port.rows.push_back(Row::parse(row, sequence, &DEFINE));
        assert_eq!(
            m.poll_pdn(key, 3, Some(SAMPLE), &mut port),
            Ok(Some(Outcome::Unknown))
        );
        fenced(m, key, port);
    }
}

#[test]
fn unknown_write_timeout_and_withdrawal_hold_the_original_reservation() {
    for receipt in [Ok(Delivery::Unknown), Err(Error::Aborted)] {
        let mut m = Interface::new(LINE).unwrap();
        let key = reserve(&mut m, Action::Define);
        let mut port = Synthetic {
            submit_result: Some(receipt),
            ..Default::default()
        };
        assert_eq!(m.submit_pdn(key, 2, SAMPLE, &mut port), receipt);
        port.rows.push_back(Row::parse(key, 6, &DEFINE));
        assert_eq!(
            m.poll_pdn(key, 3, Some(SAMPLE), &mut port),
            Ok(Some(Outcome::Unknown))
        );
        assert_eq!(port.writes.len(), 1);
        assert!(port.reads.is_empty());
        fenced(m, key, port);
    }
    for (stamp, sample) in [
        (1, Some(SAMPLE)),
        (21, Some(SAMPLE)),
        (4, None),
        (
            4,
            Some(Sample {
                sim_ready: false,
                ..SAMPLE
            }),
        ),
        (
            4,
            Some(Sample {
                helper_running: true,
                ..SAMPLE
            }),
        ),
        (4, Some(Sample { ps: 6, ..SAMPLE })),
        (
            4,
            Some(Sample {
                link: Link::Alias,
                ..SAMPLE
            }),
        ),
    ] {
        let (mut m, key, mut port) = begin();
        port.rows.push_back(Row::parse(key, 6, &DEFINE));
        // A sample that moved only postpones the reading. The deadline then
        // ends the wait, and the receipt is never read under another sample.
        if stamp == 4 {
            assert_eq!(m.poll_pdn(key, stamp, sample, &mut port), Ok(None));
            assert!(port.reads.is_empty());
        }
        let end = if stamp == 4 { 21 } else { stamp };
        assert_eq!(
            m.poll_pdn(key, end, sample, &mut port),
            Ok(Some(Outcome::Unknown))
        );
        assert!(port.reads.is_empty());
        fenced(m, key, port);
    }
}

#[test]
fn a_sample_that_settles_again_gives_the_receipt_and_another_card_ends_the_wait() {
    let (mut m, key, mut port) = begin();
    port.rows.push_back(Row::parse(key, 6, &DEFINE));
    assert_eq!(m.poll_pdn(key, 4, None, &mut port), Ok(None));
    assert_eq!(
        m.poll_pdn(key, 5, Some(SAMPLE), &mut port),
        Ok(Some(Outcome::Confirmed))
    );
    let (mut m, key, mut port) = begin();
    port.rows.push_back(Row::parse(key, 6, &DEFINE));
    let mut other = SAMPLE;
    other.generation.card_event += 1;
    assert_eq!(
        m.poll_pdn(key, 4, Some(other), &mut port),
        Ok(Some(Outcome::Unknown))
    );
    assert!(port.reads.is_empty());
}

#[test]
fn bare_completion_or_changed_sample_cannot_authorize_the_operational_activate() {
    let mut m = Interface::new(LINE).unwrap();
    let first = reserve(&mut m, Action::Define);
    m.complete(first.intent, Outcome::Confirmed).unwrap();
    let second = reserve(&mut m, Action::Activate);
    let mut port = Synthetic::default();
    assert_eq!(
        m.submit_pdn(second, 9, SAMPLE, &mut port),
        Err(Error::WrongState)
    );
    assert!(port.writes.is_empty());

    for change in [
        None,
        Some(Sample { ps: 6, ..SAMPLE }),
        Some(Sample {
            generation: Generation {
                card_event: 9,
                ..GENERATION
            },
            ..SAMPLE
        }),
        Some(Sample {
            ps_act: 0,
            ..SAMPLE
        }),
    ] {
        let (mut m, _, port) = defined();
        let _ = m.plan(LINE, 4, change).unwrap();
        assert_ne!(
            m.plan(LINE, 5, Some(SAMPLE)),
            Ok(Plan::Request(Action::Activate))
        );
        assert_eq!(port.writes.len(), 1);
    }
    for mode in 0..5 {
        let (mut m, first, mut port) = defined();
        let mut key = reserve(&mut m, Action::Activate);
        match mode {
            0 => key.floor = first.floor,
            1 => key.tag = first.tag,
            2 => key.channel = FileName::Sec,
            3 => key.intent.serial = first.intent.serial,
            _ => key.deadline_ns = 9,
        }
        assert!(m.submit_pdn(key, 9, SAMPLE, &mut port).is_err());
        assert_eq!(port.writes.len(), 1);
    }
}

#[test]
fn no_write_on_wrong_boundary_stale_marker_or_missing_current_packet_evidence() {
    for mode in 0..10 {
        let mut m = Interface::new(LINE).unwrap();
        let mut key = reserve(&mut m, Action::Define);
        let mut sample = SAMPLE;
        match mode {
            0 => key.channel = FileName::Calls,
            1 => key.floor = u32::MAX,
            2 => key.tag = 0,
            3 => key.intent.binding = OTHER,
            4 => key.intent.action = Action::Configure,
            5 => key.intent.generation.epoch += 1,
            6 => sample.generation.card_event += 1,
            7 => sample.sim_ready = false,
            8 => sample.ps_act = 2,
            _ => sample.ps = 6,
        }
        let mut port = Synthetic::default();
        assert!(m.submit_pdn(key, 2, sample, &mut port).is_err());
        assert!(port.writes.is_empty() && port.reads.is_empty());
    }
}

#[test]
fn all_rows_must_fit_the_same_bounded_snapshot() {
    for count in [MAX_ROWS, MAX_ROWS + 1] {
        let (mut m, key, mut port) = begin();
        for n in 1..=count {
            let frame = if n == 1 { &DEFINE[..] } else { OTHER_ROW };
            port.rows
                .push_back(Row::parse(key, key.floor + n as u32, frame));
        }
        let result = if count == MAX_ROWS {
            Outcome::Confirmed
        } else {
            Outcome::Unknown
        };
        assert_eq!(
            m.poll_pdn(key, 3, Some(SAMPLE), &mut port),
            Ok(Some(result))
        );
        m.complete(key.intent, result).unwrap();
        assert_eq!(m.uncertain().is_some(), result == Outcome::Unknown);
    }
}

#[test]
fn a_session_which_never_had_an_address_is_followed_once_without_a_pause() {
    const S: u64 = 1_000_000_000;
    let alias = Sample {
        link: Link::Alias,
        ..SAMPLE
    };
    let (mut m, _, mut port) = defined();
    let active = reserve(&mut m, Action::Activate);
    m.submit_pdn(active, 9, SAMPLE, &mut port).unwrap();
    assert_eq!(m.retire_dead_pdn(LINE, 9, SAMPLE, 1), Err(Error::Stale));
    port.rows.push_back(Row::parse(active, 9, &ACTIVATE));
    let done = m.poll_pdn(active, 10, Some(alias), &mut port);
    assert_eq!(done, Ok(Some(Outcome::Confirmed)));
    m.complete(active.intent, Outcome::Confirmed).unwrap();
    assert!(m.plan(LINE, 11, Some(alias)).is_ok());
    // Neither the ordinary way nor another count or card.
    assert_eq!(m.retire_pdn(LINE, 12 * S, SAMPLE, 1), Err(Error::Stale));
    assert_eq!(
        m.retire_dead_pdn(LINE, 12 * S, SAMPLE, 2),
        Err(Error::Stale)
    );
    let mut other = SAMPLE;
    other.generation.card_event += 1;
    assert_eq!(m.retire_dead_pdn(LINE, 12 * S, other, 1), Err(Error::Stale));
    m.retire_dead_pdn(LINE, 12 * S, SAMPLE, 1).unwrap();
    assert_eq!(
        m.retire_dead_pdn(LINE, 12 * S, SAMPLE, 1),
        Err(Error::Stale)
    );
    assert_eq!(
        m.plan(LINE, 12 * S, Some(SAMPLE)),
        Ok(Plan::Request(Action::Define))
    );
}

#[test]
fn closed_cid6_requires_receipted_activation_then_ready_on_the_original_line() {
    let ready = Sample {
        link: Link::Ready,
        ..SAMPLE
    };
    let denied = |m: &mut Interface, at| {
        assert_eq!(m.retire_pdn(LINE, at, SAMPLE, 1), Err(Error::Stale));
    };
    let mut adopted = Interface::new(LINE).unwrap();
    assert_eq!(adopted.plan(LINE, 1, Some(ready)), Ok(Plan::Ready));
    denied(&mut adopted, 2);
    let (mut m, _, mut port) = defined();
    denied(&mut m, 4);
    let active = reserve(&mut m, Action::Activate);
    m.submit_pdn(active, 9, SAMPLE, &mut port).unwrap();
    denied(&mut m, 9);
    port.rows.push_back(Row::parse(active, 9, &ACTIVATE));
    assert_eq!(
        m.poll_pdn(active, 10, Some(ready), &mut port),
        Ok(Some(Outcome::Confirmed))
    );
    denied(&mut m, 10);
    m.complete(active.intent, Outcome::Confirmed).unwrap();
    denied(&mut m, 10);
    assert_eq!(m.plan(LINE, 11, Some(ready)), Ok(Plan::Ready));
    for n in [0, 2, u32::MAX] {
        assert_eq!(m.retire_pdn(LINE, 12, SAMPLE, n), Err(Error::Stale));
    }
    for defect in 0..11 {
        let (mut b, mut at, mut s) = (LINE, 12, SAMPLE);
        match defect {
            0 => b.slot = Slot::One,
            1 => b.generation += 1,
            2 => at = 10,
            3 => s.generation.run_ns += 1,
            4 => s.generation.epoch += 1,
            5 => s.generation.card_event += 1,
            6 => s.ps = 1,
            7 => s.ps_act = 36,
            8 => s.sim_ready = false,
            9 => s.helper_running = true,
            _ => s.link = Link::Alias,
        }
        assert_eq!(m.retire_pdn(b, at, s, 1), Err(Error::Stale));
    }
    m.retire_pdn(LINE, 12, SAMPLE, 1).unwrap();
    denied(&mut m, 13);
    assert_eq!(m.retire_pdn(LINE, 13, SAMPLE, 2), Err(Error::Stale));
    assert_eq!(
        m.plan(LINE, 13, Some(SAMPLE)),
        Ok(Plan::Until(60_000_000_001))
    );
    let at = 60_000_000_001;
    let key = Reservation {
        intent: m.issue(LINE, 12, at, SAMPLE, Action::Define).unwrap(),
        tag: 72,
        floor: 9,
        deadline_ns: at + 20,
        channel: FileName::Calls1,
    };
    assert_eq!(
        m.submit_pdn(key, at, SAMPLE, &mut port),
        Ok(Delivery::Written)
    );
    assert_eq!(m.submit_pdn(key, at, SAMPLE, &mut port), Err(Error::Stale));
    assert_eq!(port.writes.len(), 3);
    fenced(m, key, port);
}

/// 23.12., r7.8: the service started anew beside the open session of SIM2. An
/// hour later the network closed it, and SIM2 had no VoLTE until a reboot.
#[test]
fn a_session_of_an_earlier_service_has_a_known_end_as_well() {
    let ready = Sample {
        link: Link::Ready,
        ..SAMPLE
    };
    for before in [0, 3] {
        let mut m = Interface::new(LINE).unwrap();
        assert_eq!(m.plan(LINE, 1, Some(ready)), Ok(Plan::Ready));
        m.count_pdn(LINE, 1, ready, before).unwrap();
        for n in [0, before, before + 2, u32::MAX] {
            assert_eq!(m.retire_pdn(LINE, 2, SAMPLE, n), Err(Error::Stale));
        }
        m.retire_pdn(LINE, 2, SAMPLE, before + 1).unwrap();
        // Once, and the next session starts without a pause of the old one.
        let again = m.retire_pdn(LINE, 3, SAMPLE, before + 1);
        assert_eq!(again, Err(Error::Stale));
        assert_eq!(
            m.plan(LINE, 3, Some(SAMPLE)),
            Ok(Plan::Request(Action::Define))
        );
    }
}

/// SIM2 was on 5G for a moment before the session closed. The count of the
/// module still names the session.
#[test]
fn a_counted_session_keeps_its_name_through_a_gap() {
    let ready = Sample {
        link: Link::Ready,
        ..SAMPLE
    };
    let gap = Sample {
        ps_act: 36,
        ..ready
    };
    let mut m = Interface::new(LINE).unwrap();
    m.count_pdn(LINE, 1, ready, 0).unwrap();
    assert_eq!(m.plan(LINE, 2, Some(gap)), Ok(Plan::Idle));
    assert_eq!(m.plan(LINE, 3, None), Ok(Plan::Idle));
    let mut other = SAMPLE;
    other.generation.card_event += 1;
    assert_eq!(m.retire_pdn(LINE, 4, other, 1), Err(Error::Stale));
    m.retire_pdn(LINE, 4, SAMPLE, 1).unwrap();
}

#[test]
fn nothing_is_counted_beside_an_open_request_or_without_an_address() {
    let ready = Sample {
        link: Link::Ready,
        ..SAMPLE
    };
    let mut m = Interface::new(LINE).unwrap();
    assert_eq!(m.count_pdn(LINE, 1, SAMPLE, 0), Err(Error::Stale));
    let alias = Sample {
        link: Link::Alias,
        ..SAMPLE
    };
    assert_eq!(m.count_pdn(LINE, 1, alias, 0), Err(Error::Stale));
    let (mut m, _, mut port) = defined();
    let active = reserve(&mut m, Action::Activate);
    assert_eq!(m.count_pdn(LINE, 9, ready, 0), Err(Error::InProgress));
    m.submit_pdn(active, 9, SAMPLE, &mut port).unwrap();
    assert_eq!(m.count_pdn(LINE, 9, ready, 0), Err(Error::InProgress));
}

/// 24.12.: the service begins, or begins this line again, when the session
/// of the card has already ended.
#[test]
fn an_end_which_came_before_this_owner_is_followed_as_well() {
    for closed in [1, 4] {
        let mut m = Interface::new(LINE).unwrap();
        assert_eq!(m.retire_pdn(LINE, 1, SAMPLE, closed), Err(Error::Stale));
        for n in [0, u32::MAX] {
            assert_eq!(m.adopt_closed(LINE, 1, SAMPLE, n), Err(Error::Stale));
        }
        let ready = Sample {
            link: Link::Ready,
            ..SAMPLE
        };
        assert_eq!(m.adopt_closed(LINE, 1, ready, closed), Err(Error::Stale));
        m.adopt_closed(LINE, 1, SAMPLE, closed).unwrap();
        // Once. From here on this owner counts by itself.
        assert_eq!(m.adopt_closed(LINE, 2, SAMPLE, closed), Err(Error::Stale));
        assert_eq!(
            m.plan(LINE, 2, Some(SAMPLE)),
            Ok(Plan::Request(Action::Define))
        );
    }
    // Not beside a session which this owner knows.
    let ready = Sample {
        link: Link::Ready,
        ..SAMPLE
    };
    let mut m = Interface::new(LINE).unwrap();
    m.count_pdn(LINE, 1, ready, 0).unwrap();
    assert_eq!(m.adopt_closed(LINE, 2, SAMPLE, 3), Err(Error::Stale));
}
