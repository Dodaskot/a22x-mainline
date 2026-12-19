// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_sim_settings::*;
const OWNER: u32 = 8;
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 2,
};

fn sample(status: &str, epoch: u64, boundary: u64, card: u64, events: u64) -> Observation {
    Observation::parse(format!(
        "version=2 run_ns=9 channel=195 boundary={boundary} card_event={card} cs_event=0 ps_event=0 epoch={epoch} events={events} status={status} cs=-1 ps=-1 cs_act=-1 ps_act=-1\n"
    ).as_bytes()).unwrap()
}

fn secondary(observation: Observation, confirmed_transition: bool) -> Event {
    Event::Secondary {
        observation,
        confirmed_transition,
    }
}

fn feed(state: &mut State, now: u64, event: Event) -> Update {
    state.observe(TWO, OWNER, now, event).unwrap()
}

fn respond(state: &mut State, query: Query, now: u64, reading: Reading) -> Update {
    feed(
        state,
        now,
        Event::Result {
            query,
            observed_ns: now - 1,
            reading,
        },
    )
}

fn ready() -> State {
    let mut state = State::new(TWO, OWNER).unwrap();
    let observation = sample("READY", 1, 1, 1, 1);
    let initial = feed(&mut state, 1, secondary(observation, false));
    assert_eq!(initial.properties.unwrap().unlock_required, 1);
    assert_eq!(state.facility(), None);
    assert!(state.may_project_home(observation.key()));
    assert!(!state.may_project_home(CardKey {
        epoch: 3,
        ..observation.key()
    }));
    state
}

fn inspect(state: &mut State, enabled: bool) {
    let begin = state.prepare(TWO, OWNER, 1, 10, Request::Inspect).unwrap();
    assert!(matches!(begin.domain, Some(DomainEvent::Begin(_))));
    let packet = begin.query.unwrap();
    assert_eq!(packet.op(), Some(3));
    assert_eq!(packet.deadline_ns, 4_000_000_010);
    let answer = respond(state, packet, 12, Reading::Packet { reg: 2, act: 33 });
    assert!(matches!(
        answer.domain,
        Some(DomainEvent::Receive {
            op: 3,
            reg: 2,
            act: 33,
            issued: 10,
            observed: 11,
            ..
        })
    ));
    let circuit = answer.query.unwrap();
    assert_eq!(circuit.op(), Some(2));
    let answer = respond(state, circuit, 14, Reading::Circuit { reg: 2, act: 1 });
    assert!(matches!(
        answer.domain,
        Some(DomainEvent::Receive {
            op: 2,
            reg: 2,
            act: 1,
            issued: 12,
            observed: 13,
            ..
        })
    ));
    let facility = answer.query.unwrap();
    assert_eq!(facility.op(), Some(1));
    let answer = respond(state, facility, 16, Reading::Facility(enabled));
    assert!(matches!(answer.domain, Some(DomainEvent::Confirm(_))));
    assert!(answer.reply.is_none() && answer.query.is_none());
    assert_eq!(state.facility(), Some(enabled));
    assert_eq!(
        state.properties().enabled_facility_locks,
        u32::from(enabled)
    );
    assert_eq!(state.deadline_ns(), None);
}

fn waiting(prior: bool) -> State {
    let mut state = ready();
    inspect(&mut state, prior);
    let check = state
        .prepare(
            TWO,
            OWNER,
            2,
            20,
            Request::ConfirmFacility { expected: !prior },
        )
        .unwrap()
        .query
        .unwrap();
    assert_eq!(check.mode, Mode::Check);
    let checked = respond(&mut state, check, 22, Reading::Facility(prior));
    assert!(checked.reply.is_none() && checked.query.is_none());
    assert!(state.awaiting_acknowledgement());
    assert_eq!(state.facility(), Some(prior));
    state
}

fn acknowledgement(outcome: Outcome) -> Event {
    Event::Acknowledged {
        serial: 2,
        observed_ns: 23,
        outcome,
    }
}

#[test]
fn remembered_positive_requires_a_proven_single_epoch_and_verified_zero_wins() {
    let mut state = State::new(TWO, OWNER).unwrap();
    let _ = feed(
        &mut state,
        1,
        secondary(sample("PIN_REQUIRED", 1, 1, 1, 2), false),
    );
    assert_eq!(
        state.properties(),
        Properties {
            unlock_required: 2,
            enabled_facility_locks: 1
        }
    );
    assert_eq!(state.facility(), None);
    assert!(matches!(
        state.prepare(TWO, OWNER, 1, 1, Request::Inspect),
        Err(Error::WrongState)
    ));
    let ready = sample("READY", 2, 3, 3, 3);
    let edge = feed(&mut state, 2, secondary(ready, true));
    assert_eq!(
        edge.properties.unwrap(),
        Properties {
            unlock_required: 1,
            enabled_facility_locks: 1
        }
    );
    assert_eq!(state.facility(), None);
    inspect(&mut state, false);
    assert!(matches!(
        state.prepare(TWO, OWNER, 2, 17, Request::Inspect),
        Err(Error::WrongState)
    ));
    let loss = feed(&mut state, 18, Event::Unavailable);
    assert_eq!(loss.properties.unwrap(), Properties::default());
    assert_eq!(state.facility(), None);
    assert!(matches!(loss.domain, Some(DomainEvent::Clear)));
    assert!(matches!(
        state.observe(TWO, OWNER, 19, secondary(ready, true)),
        Err(Error::Stale)
    ));
}

#[test]
fn wrong_boundaries_stale_witness_and_missing_evidence_fail_closed() {
    for (next, continued) in [
        (sample("READY", 2, 3, 3, 3), false),
        (sample("READY", 2, 3, 4, 4), true),
        (sample("READY", 3, 4, 4, 4), true),
        (sample("READY", 2, 2, 2, 2), true),
        (sample("CARD_NOT_PRESENT", 2, 3, 3, 3), true),
    ] {
        let mut state = State::new(TWO, OWNER).unwrap();
        let _ = feed(
            &mut state,
            1,
            secondary(sample("PIN_REQUIRED", 1, 1, 1, 2), false),
        );
        let change = feed(&mut state, 2, secondary(next, continued));
        assert_eq!(change.properties.unwrap(), Properties::default());
        assert_eq!(state.facility(), None);
        assert!(matches!(
            state.prepare(TWO, OWNER, 1, 3, Request::Inspect),
            Err(Error::Stale)
        ));
    }
}

#[test]
fn only_an_independent_matching_readback_completes_the_request() {
    for prior in [false, true] {
        let mut state = waiting(prior);
        let receipt = feed(&mut state, 24, acknowledgement(Outcome::Confirmed));
        assert!(receipt.reply.is_none());
        let readback = receipt.query.unwrap();
        assert_eq!(readback.mode, Mode::Readback);
        assert_eq!(readback.op(), Some(1));
        assert_eq!(state.facility(), Some(prior));
        let done = respond(&mut state, readback, 26, Reading::Facility(!prior));
        assert_eq!(
            done.reply,
            Some(Reply {
                binding: TWO,
                owner_epoch: OWNER,
                serial: 2,
                result: Ok(())
            })
        );
        assert_eq!(
            done.properties.unwrap().enabled_facility_locks,
            u32::from(!prior)
        );
        assert_eq!(state.facility(), Some(!prior));
        assert_eq!(state.deadline_ns(), None);
        assert!(matches!(
            state.prepare(
                TWO,
                OWNER,
                3,
                28,
                Request::ConfirmFacility { expected: prior }
            ),
            Err(Error::WrongState)
        ));
        assert!(matches!(
            state.observe(TWO, OWNER, 30, acknowledgement(Outcome::Confirmed)),
            Err(Error::Stale)
        ));
    }
}

#[test]
fn stale_or_uncertain_acknowledgement_never_issues_readback() {
    for (outcome, observed_ns) in [
        (Outcome::Unknown, 23),
        (Outcome::Rejected, 23),
        (Outcome::Confirmed, 22),
        (Outcome::Confirmed, 25),
    ] {
        let mut state = waiting(false);
        let result = feed(
            &mut state,
            24,
            Event::Acknowledged {
                serial: 2,
                observed_ns,
                outcome,
            },
        );
        assert_eq!(result.reply.unwrap().result, Err(Failure::Failed));
        assert!(result.query.is_none());
        assert_eq!(state.facility(), None);
        assert!(matches!(
            state.prepare(
                TWO,
                OWNER,
                3,
                25,
                Request::ConfirmFacility { expected: true }
            ),
            Err(Error::WrongState)
        ));
    }
}

#[test]
fn confirmation_deadline_and_interruption_preserve_original_serial() {
    let mut state = waiting(true);
    let end = state.deadline_ns().unwrap();
    assert!(matches!(
        state.observe(
            TWO,
            OWNER,
            24,
            Event::Acknowledged {
                serial: 3,
                observed_ns: 23,
                outcome: Outcome::Confirmed
            }
        ),
        Err(Error::Stale)
    ));
    assert!(feed(&mut state, end - 1, Event::Tick).reply.is_none());
    let timeout = feed(&mut state, end, Event::Tick);
    assert_eq!(
        timeout.reply,
        Some(Reply {
            binding: TWO,
            owner_epoch: OWNER,
            serial: 2,
            result: Err(Failure::Failed)
        })
    );
    assert!(feed(&mut state, end + 1, Event::Tick).reply.is_none());
    let mut state = waiting(true);
    let loss = state.interrupt(TWO).unwrap();
    assert_eq!(
        loss.reply,
        Some(Reply {
            binding: TWO,
            owner_epoch: OWNER,
            serial: 2,
            result: Err(Failure::Aborted)
        })
    );
    assert!(matches!(loss.domain, Some(DomainEvent::Clear)));
}

#[test]
fn unchanged_precheck_and_fresh_matching_observation_are_both_required() {
    let mut state = ready();
    inspect(&mut state, false);
    assert!(matches!(
        state.prepare(
            TWO,
            OWNER,
            2,
            20,
            Request::ConfirmFacility { expected: false }
        ),
        Err(Error::WrongState)
    ));
    let check = state
        .prepare(
            TWO,
            OWNER,
            2,
            20,
            Request::ConfirmFacility { expected: true },
        )
        .unwrap()
        .query
        .unwrap();
    let refused = respond(&mut state, check, 22, Reading::Facility(true));
    assert_eq!(refused.reply.unwrap().result, Err(Failure::Failed));
    assert!(!state.awaiting_acknowledgement());
    for (reading, observed_ns) in [
        (Reading::Facility(true), 24),
        (Reading::Facility(false), 25),
        (Reading::Unknown, 25),
    ] {
        let mut state = waiting(false);
        let query = feed(&mut state, 24, acknowledgement(Outcome::Confirmed))
            .query
            .unwrap();
        let failed = feed(
            &mut state,
            26,
            Event::Result {
                query,
                observed_ns,
                reading,
            },
        );
        assert_eq!(failed.reply.unwrap().result, Err(Failure::Failed));
        assert_eq!(state.facility(), None);
        assert!(failed.query.is_none());
    }
}

#[test]
fn changing_observation_drops_domain_join_and_preserves_a_same_key_facility_result() {
    let mut state = ready();
    let packet = state
        .prepare(TWO, OWNER, 1, 10, Request::Inspect)
        .unwrap()
        .query
        .unwrap();
    let changed = feed(
        &mut state,
        11,
        secondary(sample("READY", 1, 1, 1, 2), false),
    );
    assert!(matches!(changed.domain, Some(DomainEvent::Clear)));
    let p = respond(&mut state, packet, 13, Reading::Packet { reg: 2, act: 33 });
    assert!(p.domain.is_none());
    let c = respond(
        &mut state,
        p.query.unwrap(),
        15,
        Reading::Circuit { reg: 2, act: 1 },
    );
    assert!(c.domain.is_none());
    let f = respond(&mut state, c.query.unwrap(), 17, Reading::Facility(true));
    assert!(f.domain.is_none());
    assert_eq!(state.facility(), Some(true));
}

#[test]
fn stale_domain_identity_cannot_advance_a_diagnostic_read() {
    let mut state = ready();
    let original = state
        .prepare(TWO, OWNER, 1, 10, Request::Inspect)
        .unwrap()
        .query
        .unwrap();
    for query in [
        Query {
            key: None,
            ..original
        },
        Query {
            serial: 4,
            ..original
        },
        Query {
            mode: Mode::Circuit,
            ..original
        },
    ] {
        assert!(matches!(
            state.observe(
                TWO,
                OWNER,
                12,
                Event::Result {
                    query,
                    observed_ns: 11,
                    reading: Reading::Packet { reg: 2, act: 33 }
                }
            ),
            Err(Error::Stale)
        ));
    }
    let failure = respond(&mut state, original, 12, Reading::Unknown);
    assert!(matches!(failure.domain, Some(DomainEvent::Clear)));
    assert!(failure.query.is_none() && failure.reply.is_none());
    assert_eq!(state.deadline_ns(), None);
    assert!(matches!(
        state.prepare(TWO, OWNER, 2, 13, Request::Inspect),
        Err(Error::WrongState)
    ));
}

#[test]
fn wrong_stream_at_deadline_cannot_swallow_the_original_reply() {
    let mut state = waiting(true);
    let deadline = state.deadline_ns().unwrap();
    let foreign = Event::Primary {
        lock: Lock::Ready,
        events: 2,
    };
    assert!(matches!(
        state.observe(TWO, OWNER, deadline, foreign),
        Err(Error::WrongState)
    ));
    let timeout = feed(&mut state, deadline, Event::Tick);
    assert_eq!(timeout.reply.unwrap().result, Err(Failure::Failed));
    assert!(feed(&mut state, deadline, Event::Tick).reply.is_none());
}

#[test]
fn overflow_and_wrong_response_kind_do_not_start_another_query() {
    let mut state = ready();
    assert!(matches!(
        state.prepare(TWO, OWNER, 1, u64::MAX, Request::Inspect),
        Err(Error::Protocol)
    ));
    assert_eq!(state.deadline_ns(), None);
    let query = state
        .prepare(TWO, OWNER, 2, 2, Request::Inspect)
        .unwrap()
        .query
        .unwrap();
    let result = respond(&mut state, query, 4, Reading::Facility(true));
    assert!(result.query.is_none() && result.reply.is_none());
    assert_eq!(state.facility(), None);
    assert!(matches!(result.domain, Some(DomainEvent::Clear)));
}
