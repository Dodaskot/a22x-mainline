// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;

const LINE: Binding = Binding {
    slot: Slot::Two,
    generation: 2,
};
const OWNER: u32 = 8;
const CHECK: Request = Request::ConfirmFacility { expected: false };

fn feed(state: &mut State, now: u64, event: Event) -> Update {
    state.observe(LINE, OWNER, now, event).unwrap()
}

fn issue(state: &mut State, serial: u64, now: u64, request: Request) -> Query {
    state
        .prepare(LINE, OWNER, serial, now, request)
        .unwrap()
        .query
        .unwrap()
}

fn ready() -> State {
    let mut state = State::new(LINE, OWNER).unwrap();
    let observation = Observation::parse(b"version=2 run_ns=9 channel=195 boundary=1 card_event=1 cs_event=0 ps_event=0 epoch=1 events=1 status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n").unwrap();
    let event = Event::Secondary {
        observation,
        confirmed_transition: false,
    };
    let _ = feed(&mut state, 1, event);
    state
}

fn result(query: Query, reading: Reading, observed_ns: u64) -> Event {
    Event::Result {
        query,
        observed_ns,
        reading,
    }
}

fn ack(serial: u64, observed_ns: u64) -> Event {
    Event::Acknowledged {
        serial,
        observed_ns,
        outcome: Outcome::Confirmed,
    }
}

fn inspected() -> (State, Query) {
    let mut state = ready();
    let mut query = issue(&mut state, 1, 10, Request::Inspect);
    for (op, now, reading) in [
        (3, 12, Reading::Packet { reg: 2, act: 33 }),
        (2, 14, Reading::Circuit { reg: 2, act: 1 }),
    ] {
        assert_eq!(query.op(), Some(op));
        let response = feed(&mut state, now, result(query, reading, now - 1));
        query = response.query.unwrap();
    }
    assert_eq!(query.op(), Some(1));
    let done = feed(&mut state, 14, result(query, Reading::Facility(true), 14));
    assert!(done.query.is_none() && done.reply.is_none());
    assert_eq!(state.facility(), Some(true));
    (state, query)
}

#[test]
fn two_facility_reads_cannot_share_a_wire_identity() {
    let (mut state, prior) = inspected();
    assert!(matches!(
        state.prepare(LINE, OWNER, 2, prior.issued_ns, CHECK),
        Err(Error::Stale)
    ));
    assert_eq!(state.deadline_ns(), None);
    let check = issue(&mut state, 2, 15, CHECK);
    assert_eq!(check.op(), prior.op());
    assert_ne!(check.packet().unwrap().bytes, prior.packet().unwrap().bytes);
    assert!(matches!(
        state.prepare(LINE, OWNER, 3, 15, CHECK),
        Err(Error::InProgress)
    ));
    let checked = feed(&mut state, 17, result(check, Reading::Facility(true), 16));
    assert!(checked.query.is_none() && checked.reply.is_none());
    let read = feed(&mut state, 19, ack(2, 18));
    assert!(read.reply.is_none());
    let read = read.query.unwrap();
    assert_eq!(read.op(), Some(1));
    assert_eq!(state.facility(), Some(true));
    assert!(matches!(
        state.observe(LINE, OWNER, 19, ack(2, 18)),
        Err(Error::Stale)
    ));
    let done = feed(&mut state, 21, result(read, Reading::Facility(false), 20));
    assert_eq!(done.reply.unwrap().result, Ok(()));
    assert_eq!(state.facility(), Some(false));
    let repeated = Request::ConfirmFacility { expected: true };
    assert_eq!(
        state.prepare(LINE, OWNER, 3, 22, repeated).err(),
        Some(Error::WrongState)
    );
}

#[test]
fn stale_callbacks_at_each_deadline_leave_one_timeout_for_the_matching_owner() {
    for phase in 0..3 {
        let (mut state, _) = inspected();
        let check = issue(&mut state, 2, 15, CHECK);
        let mut pending = Some(check);
        if phase != 0 {
            pending = feed(&mut state, 17, result(check, Reading::Facility(true), 16)).query;
            assert!(pending.is_none() && state.awaiting_acknowledgement());
        }
        if phase == 2 {
            pending = feed(&mut state, 19, ack(2, 18)).query;
            assert_eq!(pending.map(|q| q.mode), Some(Mode::Readback));
        }
        let end = state.deadline_ns().unwrap();
        let foreign = Query {
            serial: 3,
            ..pending.unwrap_or(check)
        };
        for stale in [
            ack(3, end - 1),
            result(foreign, Reading::Facility(false), end - 1),
        ] {
            assert!(matches!(
                state.observe(LINE, OWNER, end, stale),
                Err(Error::Stale)
            ));
            assert_eq!(state.deadline_ns(), Some(end));
            assert_eq!(state.facility(), Some(true));
        }
        let late = match pending {
            Some(q) => result(q, Reading::Facility(phase == 0), end - 1),
            None => ack(2, end - 1),
        };
        let expired = feed(&mut state, end, late);
        assert!(expired.query.is_none() && expired.refresh.is_none());
        assert_eq!(
            expired.reply,
            Some(Reply {
                binding: LINE,
                owner_epoch: OWNER,
                serial: 2,
                result: Err(Failure::Failed)
            })
        );
        assert_eq!(state.deadline_ns(), None);
        assert_eq!(state.facility(), None);
        assert!(feed(&mut state, end, Event::Tick).reply.is_none());
    }
}

#[test]
fn reserved_values_do_not_spend_the_read_and_pre_run_results_cannot_advance_it() {
    let invalid = Binding {
        generation: u64::MAX,
        ..LINE
    };
    assert_eq!(State::new(LINE, u32::MAX).err(), Some(Error::InvalidArgs));
    assert_eq!(State::new(invalid, OWNER).err(), Some(Error::InvalidArgs));
    let mut state = ready();
    assert!(matches!(
        state.prepare(LINE, OWNER, u64::MAX, 10, Request::Inspect),
        Err(Error::Stale)
    ));
    assert!(matches!(
        state.prepare(LINE, OWNER, 1, u64::MAX - SECONDARY_NS, Request::Inspect),
        Err(Error::Protocol)
    ));
    assert_eq!(state.deadline_ns(), None);
    let valid = issue(&mut state, 1, 10, Request::Inspect);
    assert!(valid.packet().is_ok());

    let mut state = ready();
    let early = issue(&mut state, 1, 8, Request::Inspect);
    let packet = Reading::Packet { reg: 2, act: 33 };
    let rejected = feed(&mut state, 12, result(early, packet, 11));
    assert!(matches!(rejected.domain, Some(DomainEvent::Clear)));
    assert!(rejected.query.is_none());
    assert_eq!(state.deadline_ns(), None);
}

#[test]
fn check_cannot_arm_an_acknowledgement_with_a_reserved_deadline() {
    let (mut state, _) = inspected();
    let at = u64::MAX - SECONDARY_NS;
    let check = issue(&mut state, 2, at - 2, CHECK);
    let last = feed(
        &mut state,
        at,
        result(check, Reading::Facility(true), at - 1),
    );
    assert_eq!(last.reply.unwrap().result, Err(Failure::Failed));
    assert!(last.query.is_none() && !state.awaiting_acknowledgement());
    assert_eq!(state.deadline_ns(), None);
    assert_eq!(state.facility(), None);
}
