//! In-memory decisions only. No descriptor, subscriber data or system clock.
#[allow(dead_code)]
mod common;

use a22x_profile_auto::*;
use common::*;

#[test]
fn pending_settings_cancel_before_another_callback_after_losing_selection() {
    let at = clock(START + SEC + 1);
    for case in 0..9 {
        let mut state = State::new(true);
        let t = settings(&mut state);
        let mut obs = ready();
        match case {
            0 => obs = sample(2, 2, 3, 3, 4, 6),
            1 => obs.evidence.crosscheck = None,
            2 => obs.evidence.legacy.device_present = false,
            3 => obs.evidence.legacy.attach_exists = Some(true),
            4 => obs.evidence.legacy.attach_exists = None,
            5 => obs.evidence.same_bus_owned = false,
            6 => obs.evidence.wake_offset_ns = Some(MAX_CLOCK_DRIFT_NS as i64),
            7 => obs.evidence.legacy.data_enabled = false,
            _ => obs.evidence.lost = Some(1),
        }
        let cancelled = state.track(CARD, at, obs).unwrap();
        assert!(cancelled.cancel == Some(t) && cancelled.ticket.is_none());
        assert!(state.pending().is_none() && state.unresolved().is_none());
        assert_eq!(state.work(), Work::Policy);
        // A moved registration alone is prepared again at once.
        let pause = if case == 0 { 1 } else { 30 };
        assert_eq!(state.deadline_ns(), Some(at.boottime_ns + pause * SEC));
        assert!(matches!(
            state.complete(t, at, ready(), Completion::Settings(true)),
            Err(Error::Stale)
        ));
        let again = state.track(CARD, at, obs).unwrap();
        assert!(again.cancel.is_none() && again.ticket.is_none());
    }
}

#[test]
fn current_settings_rechecks_preserve_the_original_deadline() {
    let mut state = State::new(true);
    let t = settings(&mut state);
    let deadline = t.issued_ns() + SETTINGS_TIMEOUT_NS;
    for ms in [0, 100, 800, 2000, 2999] {
        let now = clock(t.issued_ns() + ms * 1_000_000);
        let update = state.track(CARD, now, ready()).unwrap();
        assert!(update.cancel.is_none() && update.ticket.is_none());
        assert!(state.pending() == Some(t));
        assert_eq!(state.gate(), Gate::Waiting);
        assert_eq!(state.deadline_ns(), Some(deadline));
    }
    let timeout = state.track(CARD, clock(deadline), ready()).unwrap();
    assert!(timeout.cancel == Some(t) && timeout.ticket.is_none());
    assert_eq!(state.deadline_ns(), Some(deadline + 30 * SEC));
}

fn attach_claim(state: &mut State, settings: Ticket, s: Snapshot, now: Clocks) -> Ticket {
    let build = state
        .complete(settings, now, s, Completion::Settings(true))
        .unwrap()
        .ticket
        .unwrap();
    let token = Profile::new(1, &body()).unwrap();
    let claim = state
        .complete(build, now, s, Completion::Built(Some(token)))
        .unwrap()
        .ticket
        .unwrap();
    assert!(claim.effect() == Effect::ClaimAttach);
    claim
}

fn pair_claim(state: &mut State) -> Ticket {
    begin(state);
    let at = clock(START + FIRST_POLL_NS);
    let poll = state.track(CARD, at, ready()).unwrap().ticket.unwrap();
    let claim = state
        .complete(
            poll,
            at,
            ready(),
            Completion::Resolved {
                cut: reply(),
                home: home(),
                allowed: true,
            },
        )
        .unwrap()
        .ticket
        .unwrap();
    assert!(claim.effect() == Effect::ClaimPair(pair()));
    claim
}

#[test]
fn each_failed_claim_retires_its_reader_or_selection_and_notifies_once() {
    for kind in [
        Effect::ClaimLookup,
        Effect::ClaimPair(pair()),
        Effect::ClaimAttach,
    ] {
        for outcome in [Outcome::Rejected, Outcome::Unknown] {
            let mut state = State::new(true);
            let ticket = match kind {
                Effect::ClaimLookup => lookup(&mut state),
                Effect::ClaimPair(_) => pair_claim(&mut state),
                Effect::ClaimAttach => {
                    let settings = settings(&mut state);
                    attach_claim(&mut state, settings, ready(), clock(START + SEC))
                }
                _ => unreachable!(),
            };
            let now = clock(ticket.issued_ns());
            let update = state
                .complete(ticket, now, ready(), Completion::Claimed(outcome))
                .unwrap();
            let uncertain = outcome == Outcome::Unknown;
            // A refused lookup marker asked nothing from the modem.
            let repeats = kind == Effect::ClaimLookup && !uncertain;
            assert_eq!(
                update.profile_note(),
                match (uncertain, repeats) {
                    (true, _) => Some("profile-uncertain"),
                    (_, true) => None,
                    _ => Some("profile-held"),
                }
            );
            assert_eq!(update.close_reader, kind != Effect::ClaimAttach);
            assert!(
                update.ticket.is_none()
                    && update.cancel.is_none()
                    && update.home == HomeChange::None
            );
            assert!(state.unresolved() == uncertain.then_some(ticket));
            assert!(state.pending().is_none() && state.origin().is_none());
            assert!(!state.work().resolved());
            assert!(matches!(
                state.complete(
                    ticket,
                    now,
                    ready(),
                    Completion::Claimed(Outcome::Confirmed)
                ),
                Err(Error::Stale)
            ));
            let again = state
                .track(CARD, clock(START + 100 * SEC), ready())
                .unwrap();
            // A refused pair leaves a hold without a home network and with
            // nothing outstanding. It is looked at again, read-only first.
            let replans = matches!(kind, Effect::ClaimPair(_)) && !uncertain;
            assert!(
                again.profile_note().is_none()
                    && again.ticket.map(Ticket::effect)
                        == (repeats || replans).then_some(Effect::Inspect)
                    && !again.close_reader
            );
        }
    }
}

#[test]
fn owner_rejection_before_authorize_consumes_the_ticket_and_lost_registration() {
    for step in 0..3 {
        let mut state = State::new(true);
        let (ticket, mut s, rejection) = match step {
            0 => (
                lookup(&mut state),
                ready(),
                Completion::Claimed(Outcome::Rejected),
            ),
            1 => {
                let claim = lookup(&mut state);
                let begin = state
                    .complete(
                        claim,
                        clock(START),
                        ready(),
                        Completion::Claimed(Outcome::Confirmed),
                    )
                    .unwrap()
                    .ticket
                    .unwrap();
                (begin, ready(), Completion::Begun(Outcome::Rejected))
            }
            _ => {
                let (submit, fresh) = submit(&mut state);
                (submit, fresh, Completion::Submitted(Outcome::Rejected))
            }
        };
        assert_eq!(state.registration(), Registration::Packet);
        s.evidence.crosscheck = None;
        let now = clock(ticket.issued_ns());
        let retired = state.complete(ticket, now, s, rejection).unwrap();
        assert_eq!(state.registration(), Registration::Wait);
        // Whatever was not sent waits for a new sample. A profile holds.
        assert_eq!(
            retired.profile_note(),
            (step == 2).then_some("profile-held")
        );
        assert_eq!(retired.close_reader, step != 2);
        assert!(state.unresolved().is_none() && state.pending().is_none());
        assert!(matches!(
            state.complete(ticket, now, ready(), rejection),
            Err(Error::Stale)
        ));
    }
}

#[test]
fn a_policy_change_after_an_attach_claim_never_reopens_a_missing_marker() {
    let mut state = State::new(true);
    let (ticket, _) = submit(&mut state);
    let stop = state.policy_changed(clock(START + SEC)).unwrap();
    assert!(stop.cancel == Some(ticket) && !stop.close_reader);
    assert_eq!(stop.profile_note(), Some("profile-held"));
    assert_eq!(state.work(), Work::Held);
    assert!(state.unresolved().is_none());
    // Simulate disappearance of the on-disk marker before the next scan.
    let later = state.track(CARD, clock(START + 3 * SEC), ready()).unwrap();
    assert!(later.ticket.is_none() && later.profile_note().is_none());
    assert_eq!(state.gate(), Gate::Held);
    assert!(matches!(
        state.complete(
            ticket,
            clock(START + 3 * SEC),
            ready(),
            Completion::Submitted(Outcome::Confirmed)
        ),
        Err(Error::Stale)
    ));
}

#[test]
fn losing_a_witness_after_home_write_or_wait_keeps_the_begin_barrier() {
    for waiting in [false, true] {
        for changed_card in [false, true] {
            let mut state = State::new(true);
            let claim = lookup(&mut state);
            let sent = state
                .complete(
                    claim,
                    clock(START),
                    ready(),
                    Completion::Claimed(Outcome::Confirmed),
                )
                .unwrap()
                .ticket
                .unwrap();
            assert!(state.authorize(sent, clock(START), ready(), Recheck::Begin(cut())));
            let now = clock(START + FIRST_POLL_NS);
            let (active, answer) = if waiting {
                let read = state
                    .complete(
                        sent,
                        clock(START),
                        ready(),
                        Completion::Begun(Outcome::Confirmed),
                    )
                    .unwrap();
                assert_eq!(read.profile_note(), Some("profile-reading"));
                let poll = state.track(CARD, now, ready()).unwrap().ticket.unwrap();
                (poll, Completion::Waiting)
            } else {
                (sent, Completion::Begun(Outcome::Confirmed))
            };
            // Either change cards, or change the same immutable CS event.
            let mut stale = sample(6, 2, 3, 3, 4, 5);
            if changed_card {
                stale.current = Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=6 card_event=6 cs_event=7 ps_event=8 epoch=2 events=8 status=READY cs=2 ps=2 cs_act=3 ps_act=3\n").unwrap();
                stale.evidence.crosscheck = Some(stale.current);
            }
            let loss = state.complete(active, now, stale, answer).unwrap();
            assert!(loss.close_reader && loss.cancel == Some(sent) && loss.ticket.is_none());
            assert_eq!(loss.profile_note(), Some("profile-uncertain"));
            assert!(state.unresolved() == Some(sent));
            assert_eq!(state.registration(), Registration::Wait);
            assert!(matches!(
                state.complete(active, now, ready(), answer),
                Err(Error::Stale)
            ));
            let clear = state.interrupt(CARD).unwrap();
            assert!(!clear.close_reader && clear.cancel.is_none());
            let new = Binding {
                generation: 2,
                ..CARD
            };
            let after = state.track(new, clock(START + SEC), ready()).unwrap();
            assert!(after.ticket.is_none() && state.unresolved() == Some(sent));
        }
    }
}

#[test]
fn last_attach_check_breaks_cs_grace_only_for_registration_loss() {
    for case in 0..8 {
        let mut state = State::new(true);
        restore(&mut state);
        let mut s = sample(2, 1, 3, 3, 6, 7);
        let start = START + SEC;
        assert!(state.track(CARD, clock(start), s).unwrap().ticket.is_none());
        let now = clock(start + CS_GRACE_NS);
        let settings = state.track(CARD, now, s).unwrap().ticket.unwrap();
        let claim = attach_claim(&mut state, settings, s, now);
        s.evidence.legacy.attach_exists = Some(true);
        let submit = state
            .complete(claim, now, s, Completion::Claimed(Outcome::Confirmed))
            .unwrap()
            .ticket
            .unwrap();
        assert_eq!(state.registration(), Registration::Circuit);
        let mut changed = s;
        match case {
            0 => changed.evidence.port_ready = false,
            1 => changed.evidence.observed_generation = None,
            2 => changed.evidence.registration_count = Some(0),
            3 => changed.evidence.lost = Some(1),
            4 => changed.evidence.crosscheck = None,
            5 => changed.evidence.wake_offset_ns = None,
            6 => changed.evidence.mms_idle = false,
            _ => changed.evidence.idle = false,
        }
        let bytes = body();
        let proof = Recheck::Submit {
            profile: Profile::new(1, &bytes).unwrap(),
            original: &bytes,
            rebuilt: &bytes,
            same_selection: true,
        };
        assert!(!state.authorize(submit, now, changed, proof));
        assert_eq!(
            state.registration(),
            if case < 6 {
                Registration::Wait
            } else {
                Registration::Circuit
            }
        );
        assert!(!state.authorize(submit, now, s, proof));
        let retired = state.policy_changed(now).unwrap();
        assert_eq!(retired.profile_note(), Some("profile-held"));
        let _ = state.track(CARD, clock(now.boottime_ns + 1), s).unwrap();
        assert_eq!(
            state.registration(),
            if case < 6 {
                Registration::Wait
            } else {
                Registration::Circuit
            }
        );
    }
}

#[test]
fn grace_cannot_span_a_missing_independent_observation() {
    let cs = sample(6, 1, 3, 3, 4, 5);
    for gate in [
        Gate::Port,
        Gate::Generation,
        Gate::Reg1,
        Gate::Lost,
        Gate::Witness,
        Gate::Clock,
    ] {
        let mut state = State::new(true);
        assert!(state
            .track(CARD, clock(START), cs)
            .unwrap()
            .ticket
            .is_none());
        let mut gap = cs;
        match gate {
            Gate::Port => gap.evidence.port_ready = false,
            Gate::Generation => gap.evidence.observed_generation = None,
            Gate::Reg1 => gap.evidence.registration_count = Some(0),
            Gate::Lost => gap.evidence.lost = Some(1),
            Gate::Witness => gap.evidence.crosscheck = None,
            Gate::Clock => gap.evidence.wake_offset_ns = None,
            _ => unreachable!(),
        }
        let resume = START + CS_GRACE_NS;
        let lost = state.track(CARD, clock(resume - 1), gap).unwrap();
        assert!(lost.ticket.is_none() && lost.profile_note().is_none());
        assert_eq!(state.diagnosis(), Some(Diagnosis::Reason(gate)));
        let due = resume + CS_GRACE_NS;
        for t in [resume, due - 1] {
            assert!(state.track(CARD, clock(t), cs).unwrap().ticket.is_none());
            assert_eq!(state.registration(), Registration::Wait);
            assert_eq!(
                state.diagnosis(),
                Some(Diagnosis::Registration {
                    packet: Some(1),
                    circuit: Some(6),
                })
            );
        }
        let out = state.track(CARD, clock(due), cs).unwrap();
        assert!(matches!(
            out.ticket.map(Ticket::effect),
            Some(Effect::Inspect)
        ));
        assert_eq!(state.registration(), Registration::Circuit);
        assert_eq!(state.diagnosis(), None);
    }
}

#[test]
fn stale_completion_spends_the_exact_claim_without_granting_submit() {
    for outcome in [Outcome::Rejected, Outcome::Confirmed, Outcome::Unknown] {
        let mut state = State::new(true);
        let t = settings(&mut state);
        let now = t.issued_ns();
        let claim = attach_claim(&mut state, t, ready(), clock(now));
        let mut s = ready();
        s.evidence.legacy.attach_exists = Some(outcome == Outcome::Confirmed);
        let answer = Completion::Claimed(outcome);
        let out = state.complete(claim, clock(now - 1), s, answer).unwrap();
        assert!(out.ticket.is_none() && state.pending().is_none());
        assert!(state.unresolved() == (outcome == Outcome::Unknown).then_some(claim));
        assert_eq!(state.registration(), Registration::Wait);
        assert!(matches!(
            state.complete(claim, clock(now), s, answer),
            Err(Error::Stale)
        ));
        assert!(state
            .track(CARD, clock(now), ready())
            .unwrap()
            .ticket
            .is_none());
    }
}

#[test]
fn queued_attach_stages_do_not_inherit_a_restored_selection() {
    for phase in 0..4 {
        let mut state = State::new(true);
        let read = settings(&mut state);
        let now = clock(read.issued_ns());
        let mut s = ready();
        let active = if phase == 0 {
            state
                .complete(read, now, s, Completion::Settings(true))
                .unwrap()
                .ticket
                .unwrap()
        } else {
            let claim = attach_claim(&mut state, read, s, now);
            if phase == 1 {
                claim
            } else {
                s.evidence.legacy.attach_exists = Some(true);
                let send = state
                    .complete(claim, now, s, Completion::Claimed(Outcome::Confirmed))
                    .unwrap()
                    .ticket
                    .unwrap();
                if phase == 3 {
                    let bytes = body();
                    assert!(state.authorize(
                        send,
                        now,
                        s,
                        Recheck::Submit {
                            profile: Profile::new(1, &bytes).unwrap(),
                            original: &bytes,
                            rebuilt: &bytes,
                            same_selection: true,
                        }
                    ));
                }
                send
            }
        };
        let mut changed = s;
        changed.evidence.same_bus_owned = false;
        let out = state.track(CARD, now, changed).unwrap();
        assert!(out.cancel == Some(active) && out.ticket.is_none());
        assert_eq!(
            out.profile_note(),
            Some(match phase {
                0 => "profile-policy",
                2 => "profile-held",
                _ => "profile-uncertain",
            })
        );
        assert!(state.unresolved() == matches!(phase, 1 | 3).then_some(active));
        let again = state.track(CARD, now, s).unwrap();
        assert!(again.ticket.is_none() && again.profile_note().is_none());
        assert!(matches!(
            state.complete(active, now, s, Completion::Failed),
            Err(Error::Stale)
        ));
    }
}
