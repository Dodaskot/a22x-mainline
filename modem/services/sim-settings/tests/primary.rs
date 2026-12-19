// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_sim_settings::*;

const OWNER: u32 = 7;
const LINE: Binding = Binding {
    slot: Slot::One,
    generation: 11,
};
const FOREIGN: Binding = Binding {
    slot: Slot::Two,
    generation: 11,
};

fn primary(lock: Lock) -> State {
    let mut state = State::new(LINE, OWNER).unwrap();
    let update = state
        .observe(LINE, OWNER, 1, Event::Primary { lock, events: 2 })
        .unwrap();
    assert_eq!(update.properties.unwrap().unlock_required, lock as u32);
    assert!(update.query.is_none() && update.reply.is_none());
    state
}

fn start(state: &mut State, required: Lock) -> Query {
    let change = state
        .prepare(LINE, OWNER, 1, 2, Request::ConfirmPrimary { required })
        .unwrap();
    let query = change.query.unwrap();
    assert_eq!(query.mode, Mode::Primary);
    assert_eq!(query.op(), None);
    assert_eq!(state.deadline_ns(), Some(8_000_000_002));
    assert!(change.reply.is_none());
    query
}

fn response(query: Query, lock: Lock, events: u64) -> Event {
    Event::Result {
        query,
        observed_ns: 3,
        reading: Reading::Primary { lock, events },
    }
}

#[test]
fn mm_masks_and_secondary_locks_do_not_imply_a_primary_transition() {
    for value in 0..=6 {
        let lock = Lock::from_mm(value);
        assert_eq!(lock.permits_registration(), matches!(value, 1 | 3 | 5));
        assert_eq!(lock as u32, if value <= 5 { value } else { 0 });
    }
    for status in [
        Status::Unknown,
        Status::NoReport,
        Status::Absent,
        Status::Error,
        Status::Blocked,
        Status::Locked,
    ] {
        assert_eq!(Lock::from_status(status), Lock::Unknown);
    }
    assert_eq!(Lock::from_status(Status::Ready), Lock::Ready);
    assert_eq!(Lock::from_status(Status::Pin), Lock::Pin);
    assert_eq!(Lock::from_status(Status::Puk), Lock::Puk);
    assert!(matches!(State::new(LINE, 0), Err(Error::InvalidArgs)));
    assert!(matches!(
        State::new(
            Binding {
                generation: 0,
                ..LINE
            },
            OWNER
        ),
        Err(Error::InvalidArgs)
    ));
}

#[test]
fn only_fresh_ready_yields_one_success_for_the_original_invocation() {
    for required in [Lock::Pin, Lock::Puk] {
        let mut state = primary(required);
        let query = start(&mut state, required);
        assert!(matches!(
            state.prepare(LINE, OWNER, 2, 2, Request::ConfirmPrimary { required }),
            Err(Error::InProgress)
        ));
        let done = state
            .observe(LINE, OWNER, 4, response(query, Lock::Ready, 3))
            .unwrap();
        assert_eq!(
            done.reply,
            Some(Reply {
                binding: LINE,
                owner_epoch: OWNER,
                serial: 1,
                result: Ok(())
            })
        );
        assert_eq!(done.properties.unwrap().unlock_required, 1);
        assert_eq!(state.deadline_ns(), None);
        assert!(matches!(
            state.observe(LINE, OWNER, 5, response(query, Lock::Ready, 4)),
            Err(Error::Stale)
        ));
        assert!(state
            .observe(LINE, OWNER, 6, Event::Tick)
            .unwrap()
            .reply
            .is_none());
    }
}

#[test]
fn stale_or_unknown_status_never_becomes_a_success() {
    for (lock, events, expected) in [
        (Lock::Ready, 2, Failure::Failed),
        (Lock::Ready, 1, Failure::Failed),
        (Lock::Unknown, 3, Failure::Aborted),
        (Lock::Pin, 3, Failure::StillLocked),
        (Lock::Puk, 3, Failure::StillLocked),
        (Lock::Pin2, 3, Failure::Failed),
        (Lock::Puk2, 3, Failure::Failed),
    ] {
        let mut state = primary(Lock::Pin);
        let query = start(&mut state, Lock::Pin);
        let result = state
            .observe(LINE, OWNER, 4, response(query, lock, events))
            .unwrap();
        assert_eq!(result.reply.unwrap().result, Err(expected));
        assert!(result.query.is_none());
    }
    assert_eq!(
        Failure::StillLocked.mm(),
        "MobileEquipment.IncorrectPassword"
    );
}

#[test]
fn scoped_queries_and_timeouts_are_consumed_once() {
    let mut state = primary(Lock::Pin);
    let query = start(&mut state, Lock::Pin);
    for forged in [
        Query { serial: 2, ..query },
        Query {
            owner_epoch: OWNER + 1,
            ..query
        },
        Query {
            binding: FOREIGN,
            ..query
        },
        Query {
            mode: Mode::Readback,
            ..query
        },
        Query {
            deadline_ns: query.deadline_ns + 1,
            ..query
        },
        Query {
            issued_ns: query.issued_ns + 1,
            ..query
        },
    ] {
        assert!(matches!(
            state.observe(LINE, OWNER, 4, response(forged, Lock::Ready, 3)),
            Err(Error::Stale)
        ));
    }
    assert!(matches!(
        state.observe(FOREIGN, OWNER, 4, Event::Tick),
        Err(Error::Stale)
    ));
    assert!(matches!(
        state.observe(LINE, OWNER + 1, 4, Event::Tick),
        Err(Error::Stale)
    ));
    let late = state
        .observe(
            LINE,
            OWNER,
            query.deadline_ns,
            response(query, Lock::Ready, 3),
        )
        .unwrap();
    assert_eq!(late.reply.unwrap().result, Err(Failure::Failed));
    assert_eq!(state.properties().unlock_required, 2);
    assert!(matches!(
        state.prepare(
            LINE,
            OWNER,
            2,
            query.deadline_ns,
            Request::ConfirmPrimary {
                required: Lock::Pin
            }
        ),
        Err(Error::WrongState)
    ));
    assert!(state
        .observe(LINE, OWNER, query.deadline_ns + 1, Event::Tick)
        .unwrap()
        .reply
        .is_none());
}

#[test]
fn unsupported_wrong_state_and_loss_are_distinct() {
    let mut state = primary(Lock::Puk);
    assert!(matches!(
        state.prepare(
            LINE,
            OWNER,
            1,
            1,
            Request::ConfirmPrimary {
                required: Lock::Ready
            }
        ),
        Err(Error::Unsupported)
    ));
    assert!(matches!(
        state.prepare(
            LINE,
            OWNER,
            1,
            1,
            Request::ConfirmPrimary {
                required: Lock::Pin
            }
        ),
        Err(Error::WrongState)
    ));
    let query = start(&mut state, Lock::Puk);
    assert!(matches!(
        state.observe(LINE, OWNER, 1, Event::Tick),
        Err(Error::Protocol)
    ));
    assert!(matches!(state.interrupt(FOREIGN), Err(Error::Stale)));
    let loss = state.interrupt(LINE).unwrap();
    assert_eq!(loss.reply.unwrap().result, Err(Failure::Aborted));
    assert_eq!(loss.properties.unwrap(), Properties::default());
    assert!(matches!(
        state.observe(LINE, OWNER, 4, response(query, Lock::Ready, 3)),
        Err(Error::Stale)
    ));
}

#[test]
fn expiration_cannot_hide_a_concurrent_status_update() {
    let mut state = primary(Lock::Pin);
    let query = start(&mut state, Lock::Pin);
    let update = state
        .observe(
            LINE,
            OWNER,
            query.deadline_ns,
            Event::Primary {
                lock: Lock::Puk,
                events: 4,
            },
        )
        .unwrap();
    assert_eq!(update.properties.unwrap().unlock_required, 4);
    assert_eq!(update.reply.unwrap().result, Err(Failure::Failed));
}
