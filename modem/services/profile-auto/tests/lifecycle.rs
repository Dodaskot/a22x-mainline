mod common;
mod differential;
#[path = "differential/traces.rs"]
mod traces;
use a22x_profile_auto::*;
use common::*;

#[test]
fn live_registration_belongs_to_the_owner_and_both_domain_events() {
    let mut state = State::new(false);
    let first = ready();
    let key = first.current.key();
    let now = clock(START);
    let _ = state.track(CARD, now, first).unwrap();
    assert_eq!(
        state.registration_for(CARD, first),
        Some(Registration::Packet)
    );
    for owner in [
        Binding {
            slot: Slot::One,
            ..CARD
        },
        Binding {
            generation: 2,
            ..CARD
        },
    ] {
        assert_eq!(state.registration_for(owner, first), None);
    }
    for reported in [sample(2, 2, 3, 3, 6, 5), sample(2, 2, 3, 3, 4, 6)] {
        assert_eq!(state.registration_for(CARD, reported), None);
        assert_eq!(
            state.why(key, now, reported, false),
            Diagnosis::Reason(Gate::Open)
        );
        assert_eq!(
            state.registration_for(CARD, first),
            Some(Registration::Packet)
        );
    }
    let newer = sample(2, 2, 3, 3, 6, 7);
    let _ = state.track(CARD, clock(START + 1), newer).unwrap();
    assert_eq!(state.registration_for(CARD, first), None);
    assert_eq!(
        state.why(key, clock(START + 1), first, false),
        Diagnosis::Reason(Gate::Witness)
    );
    assert_eq!(
        state.why(key, now, newer, false),
        Diagnosis::Reason(Gate::Clock)
    );
    assert_eq!(
        state.registration_for(CARD, newer),
        Some(Registration::Packet)
    );
    state.interrupt_registration();
    assert_eq!(state.registration_for(CARD, newer), None);
}

#[test]
fn matching_generation_numbers_cannot_replace_the_live_line() {
    let mut state = State::new(false);
    let now = clock(START);
    let mut s = ready();
    s.evidence.quiet_since_monotonic_ns = None;
    let _ = state.track(CARD, now, s).unwrap();
    for generation in [Some(0), Some(1001), None] {
        let mut changed = s;
        changed.evidence.observed_generation = generation;
        changed.evidence.line_generation = generation;
        assert_eq!(state.registration_for(CARD, changed), None);
        let why = Diagnosis::Reason(Gate::Generation);
        assert_eq!(state.why(s.current.key(), now, changed, false), why);
        let out = state.track(CARD, now, changed).unwrap();
        assert!(out.ticket.is_none());
        assert_eq!(state.diagnosis(), Some(why));
        assert_eq!(state.registration_for(CARD, s), None);
        assert_eq!(state.line_generation(), Some(1000));
    }
    let mut unbound = State::new(false);
    let mut zero = ready();
    zero.evidence.observed_generation = Some(0);
    zero.evidence.line_generation = Some(0);
    assert!(unbound.track(CARD, now, zero).unwrap().ticket.is_none());
    assert_eq!(unbound.line_generation(), None);
    assert_eq!(unbound.gate(), Gate::Generation);
}

#[test]
fn earlier_busy_reason_does_not_conceal_an_interrupted_cs_interval() {
    let cs = sample(6, 1, 3, 3, 4, 5);
    let due = START + CS_GRACE_NS;
    for failure in 0..6 {
        let mut state = State::new(false);
        let _ = state.track(CARD, clock(START), cs).unwrap();
        let mut busy = cs;
        busy.evidence.idle = false;
        match failure {
            0 => busy.evidence.crosscheck = None,
            1 => busy.evidence.observed_generation = None,
            2 => busy.evidence.registration_count = Some(0),
            3 => busy.evidence.lost = Some(1),
            4 => busy.evidence.port_ready = false,
            _ => busy.evidence.wake_offset_ns = None,
        }
        let _ = state.track(CARD, clock(due - 1), busy).unwrap();
        assert_eq!(state.diagnosis(), Some(Diagnosis::Reason(Gate::Idle)));
        assert_eq!(state.registration_for(CARD, cs), None);
        for t in [due, due + CS_GRACE_NS - 1] {
            assert!(state.track(CARD, clock(t), cs).unwrap().ticket.is_none());
            assert_eq!(state.registration_for(CARD, cs), Some(Registration::Wait));
        }
        let out = state.track(CARD, clock(due + CS_GRACE_NS), cs).unwrap();
        assert!(out.ticket.is_some());
        assert_eq!(
            state.registration_for(CARD, cs),
            Some(Registration::Circuit)
        );
    }
}

#[test]
fn owner_diagnostics_can_observe_grace_without_starting_or_interrupting_it() {
    let mut state = State::new(true);
    let mut cs = sample(6, 1, 3, 3, 4, 5);
    cs.evidence.quiet_since_monotonic_ns = None;
    let key = cs.current.key();
    let due = START + CS_GRACE_NS;
    assert_eq!(
        state.why(key, clock(START), cs, false),
        Diagnosis::Reason(Gate::Card)
    );
    let _ = state.track(CARD, clock(START), cs).unwrap();
    let waiting = Diagnosis::Registration {
        packet: Some(1),
        circuit: Some(6),
    };
    assert_eq!(state.why(key, clock(due - 1), cs, false), waiting);
    assert_eq!(
        state.why(key, clock(due), cs, false),
        Diagnosis::Reason(Gate::Open)
    );
    assert_eq!(
        state.why(key, clock(due), cs, true),
        Diagnosis::Reason(Gate::Legacy)
    );
    // A diagnostic PS report from the future cannot consume the CS window.
    let ps = sample(6, 6, 3, 3, 6, 7);
    assert_eq!(
        state.why(key, clock(due + 1), ps, false),
        Diagnosis::Reason(Gate::Open)
    );
    assert_eq!(state.registration(), Registration::Wait);
    assert!(state.pending().is_none());
    let _ = state.track(CARD, clock(due), cs).unwrap();
    assert_eq!(state.registration(), Registration::Circuit);
    state.interrupt_registration();
    assert_eq!(state.why(key, clock(due), cs, false), waiting);
    assert_eq!(state.why(key, clock(due + CS_GRACE_NS), cs, false), waiting);
    let _ = state.track(CARD, clock(due + CS_GRACE_NS), cs).unwrap();
    assert_eq!(state.registration(), Registration::Wait);
}

#[test]
fn reset_retires_the_live_request_between_polls_and_preserves_its_barrier() {
    for polling in [false, true] {
        let mut state = State::new(true);
        let original = begin(&mut state);
        let active = if polling {
            let t = state
                .track(CARD, clock(START + FIRST_POLL_NS), ready())
                .unwrap()
                .ticket
                .unwrap();
            assert!(matches!(t.effect(), Effect::Poll));
            t
        } else {
            assert!(state.pending().is_none());
            original
        };
        let retired = state.interrupt(CARD).unwrap();
        assert!(retired.cancel == Some(active) && retired.close_reader);
        assert!(retired.ticket.is_none() && retired.profile_note().is_none());
        assert!(state.origin().is_none() && state.unresolved() == Some(original));
        assert!(state.card().is_none() && state.deadline_ns().is_none());
        let next = Binding {
            generation: CARD.generation + 1,
            ..CARD
        };
        let track = state.track(next, clock(START + SEC), ready()).unwrap();
        assert!(track.ticket.is_none() && track.cancel.is_none() && !track.close_reader);
        assert!(state.unresolved() == Some(original));
    }
}

#[test]
fn policy_deadline_remains_visible_during_inspection() {
    let mut state = State::new(true);
    let inspect = inspect(&mut state);
    for delta in [0, 1, SEC, 2 * SEC] {
        let now = START + delta;
        let out = state.policy_changed(clock(now)).unwrap();
        assert!(out.cancel.is_none() && out.ticket.is_none() && !out.close_reader);
        assert!(state.pending() == Some(inspect));
        assert_eq!(state.deadline_ns(), Some(now + 2 * SEC));
    }
}

#[test]
fn policy_burst_closes_only_one_waiter_and_moves_the_full_delay() {
    let mut state = State::new(true);
    let old = settings(&mut state);
    let t = START + SEC;
    let cancel = state.policy_changed(clock(t)).unwrap();
    assert!(cancel.cancel == Some(old));
    assert!(!cancel.close_reader && cancel.profile_note().is_none());
    let again = state.policy_changed(clock(t + SEC)).unwrap();
    assert!(again.cancel.is_none() && again.profile_note().is_none());
    let due = t + 3 * SEC;
    assert_eq!(state.deadline_ns(), Some(due));
    assert!(matches!(
        state.complete(old, clock(due - 1), ready(), Completion::Settings(true)),
        Err(Error::Stale)
    ));
    assert!(state
        .track(CARD, clock(due - 1), ready())
        .unwrap()
        .ticket
        .is_none());
    let next = state
        .track(CARD, clock(due), ready())
        .unwrap()
        .ticket
        .unwrap();
    assert!(next.serial() > old.serial());
    let clear = state.interrupt(CARD).unwrap();
    assert!(clear.cancel == Some(next));
    assert!(clear.home == HomeChange::Clear && clear.profile_note().is_none());
    assert!(state.card().is_none() && state.home().is_none() && state.deadline_ns().is_none());
    assert_eq!(state.registration(), Registration::Wait);
    assert!(matches!(state.interrupt(CARD), Err(Error::Stale)));
}

#[test]
fn policy_or_loss_cannot_replay_an_authorized_submission() {
    let mut state = State::new(true);
    let (ticket, fresh) = submit(&mut state);
    let t = START + SEC;
    let bytes = body();
    let check = Recheck::Submit {
        profile: Profile::new(1, &bytes).unwrap(),
        original: &bytes,
        rebuilt: &bytes,
        same_selection: true,
    };
    assert!(state.authorize(ticket, clock(t), fresh, check));
    let stop = state.policy_changed(clock(t)).unwrap();
    assert!(stop.cancel == Some(ticket));
    assert_eq!(stop.profile_note(), Some("profile-uncertain"));
    assert!(!state.authorize(ticket, clock(t), fresh, check));
    assert!(state.unresolved() == Some(ticket));
    let quiet = state.policy_changed(clock(t + SEC)).unwrap();
    assert!(quiet.cancel.is_none() && quiet.profile_note().is_none());
    assert!(state
        .track(CARD, clock(t + 4 * SEC), fresh)
        .unwrap()
        .ticket
        .is_none());
    let clear = state.interrupt(CARD).unwrap();
    assert!(clear.home == HomeChange::Clear && clear.cancel.is_none());
    assert!(state.unresolved() == Some(ticket));
    let settled = state.reconcile(ticket, Outcome::Confirmed).unwrap();
    assert!(settled.ticket.is_none() && settled.profile_note().is_none());
}

#[test]
fn secondary_only_and_exact_quiet_period() {
    let mut state = State::new(true);
    assert!(matches!(
        state.track(
            Binding {
                slot: Slot::One,
                generation: 1
            },
            clock(START),
            ready()
        ),
        Err(Error::Stale)
    ));
    assert!(state
        .track(
            CARD,
            clock(START - 2_000_000_000 + a22x_profile_auto::QUIET_NS - 1),
            ready()
        )
        .unwrap()
        .ticket
        .is_none());
    assert_eq!(state.gate(), Gate::Quiet);
    let t = inspect(&mut state);
    assert!(matches!(
        state.complete(t, clock(START), ready(), Completion::Settings(true)),
        Err(Error::Protocol)
    ));
    assert!(state.pending() == Some(t));
    assert!(state
        .track(CARD, clock(START), ready())
        .unwrap()
        .ticket
        .is_none());
}

#[test]
fn pending_observations_preserve_registration_loss_and_clock_guards() {
    let mut state = State::new(true);
    let cs = sample(2, 1, 3, 3, 4, 5);
    assert!(state
        .track(CARD, clock(START), cs)
        .unwrap()
        .ticket
        .is_none());
    assert_eq!(state.registration(), Registration::Wait);
    assert!(state
        .track(CARD, clock(START + CS_GRACE_NS - 1), cs)
        .unwrap()
        .ticket
        .is_none());
    let t = state
        .track(CARD, clock(START + CS_GRACE_NS), cs)
        .unwrap()
        .ticket
        .unwrap();
    assert_eq!(state.registration(), Registration::Circuit);
    let loss = sample(1, 1, 3, 3, 6, 7);
    let _ = state
        .track(CARD, clock(START + CS_GRACE_NS + 1), loss)
        .unwrap();
    let back = sample(2, 1, 3, 3, 8, 9);
    let _ = state
        .track(CARD, clock(START + CS_GRACE_NS + 2), back)
        .unwrap();
    assert_eq!(state.registration(), Registration::Wait);
    assert!(state.pending() == Some(t));
    assert!(matches!(
        state.track(CARD, clock(START), back),
        Err(Error::Stale)
    ));
    assert!(matches!(
        state.track(CARD, clock(START + CS_GRACE_NS + 3), cs),
        Err(Error::Stale)
    ));
}

#[test]
fn fresh_observation_before_begin_preserves_only_the_same_home_cut() {
    #[derive(Clone, Copy, Debug)]
    enum Case {
        Direct,
        Same,
        NewCircuit,
        NewPacket,
        NewHead,
        BusyAtClaim,
        PrimaryBusy,
        WakeChanged,
        Expired,
    }
    use Case::*;
    const OFFSET: u64 = 8 * SEC;
    let at = |elapsed| Clocks {
        monotonic_ns: START + elapsed,
        boottime_ns: START + OFFSET + elapsed,
    };
    let owner = Binding {
        generation: 17,
        ..CARD
    };
    let observation = |cs, ps| {
        let mut s = sample(6, 6, 3, 3, cs, ps);
        s.evidence.wake_offset_ns = Some(OFFSET as i64);
        s.evidence.registration_count = Some(6);
        s.evidence.legacy.flags = Some(33);
        s.evidence.legacy.allowed_modes = 0;
        s
    };
    let initial = observation(4, 5);
    let mut origin = cut();
    origin.cards[0] = Card {
        epoch: 2,
        boundary: 4,
        card_event: 7,
        card_ns: SEC + 1,
        status: 2,
    };
    origin.ps = 6;
    origin.source = SEC + OFFSET;

    for case in [
        Direct,
        Same,
        NewCircuit,
        NewPacket,
        NewHead,
        BusyAtClaim,
        PrimaryBusy,
        WakeChanged,
        Expired,
    ] {
        let mut state = State::new(false);
        let inspect = state.track(owner, at(0), initial).unwrap().ticket.unwrap();
        assert!(inspect.effect() == Effect::Inspect);
        let result = Completion::Inspected {
            cut: origin,
            lookup: Lookup::Absent,
        };
        let claim = state
            .complete(inspect, at(1), initial, result)
            .unwrap()
            .ticket
            .unwrap();
        assert!(claim.effect() == Effect::ClaimLookup);
        let update = state.track(owner, at(2), initial).unwrap();
        assert!(update.ticket.is_none() && state.pending() == Some(claim));
        let mut checked = initial;
        checked.evidence.primary_query_done = !matches!(case, BusyAtClaim);
        let claimed = Completion::Claimed(Outcome::Confirmed);
        let after = state.complete(claim, at(3), checked, claimed).unwrap();
        if matches!(case, BusyAtClaim) {
            // Only the local marker exists. The card waits for a new look.
            assert!(after.ticket.is_none() && after.close_reader);
            assert_eq!(state.work(), Work::Idle);
            let early = state.track(owner, at(4), initial).unwrap();
            assert!(early.ticket.is_none() && state.pending().is_none());
            let later = state.track(owner, at(2 * SEC), initial).unwrap();
            assert!(later.ticket.is_some_and(|t| t.effect() == Effect::Inspect));
            continue;
        }
        let begin = after.ticket.unwrap();
        assert!(begin.effect() == Effect::Begin);
        assert_eq!(begin.serial(), claim.serial() + 1);
        assert_eq!(begin.issued_ns(), at(3).boottime_ns);
        assert_eq!(
            state.deadline_ns(),
            Some(begin.issued_ns() + HOME_TIMEOUT_NS)
        );

        // The owner retains Begin while an intervening MM turn refreshes the line.
        let mut fresh = initial;
        let mut current = origin;
        let mut now = at(3 + 150_000_000);
        match case {
            Direct | Same => {}
            NewCircuit => fresh = observation(6, 5),
            NewPacket => {
                fresh = observation(4, 6);
                current.ps_event = 6;
            }
            NewHead => current.head += 1,
            BusyAtClaim => unreachable!(),
            PrimaryBusy => fresh.evidence.primary_query_done = false,
            WakeChanged => now.boottime_ns += MAX_CLOCK_DRIFT_NS,
            Expired => now = at(3 + HOME_TIMEOUT_NS),
        }
        assert_eq!(fresh.current.key(), initial.current.key());
        if !matches!(case, Direct) {
            let update = state.track(owner, now, fresh).unwrap();
            assert!(update.ticket.is_none());
            if matches!(case, Expired) {
                assert!(update.cancel == Some(begin) && update.close_reader);
                assert_eq!(state.work(), Work::Idle);
            } else {
                assert!(update.cancel.is_none() && !update.close_reader);
                assert!(state.pending() == Some(begin));
                assert!(state.origin() == Some(origin));
            }
        }
        let permitted = state.authorize(begin, now, fresh, Recheck::Begin(current));
        let expected = matches!(case, Direct | Same | NewCircuit);
        assert_eq!(permitted, expected, "{case:?}");
        assert!(!state.authorize(begin, now, initial, Recheck::Begin(origin)));
        assert!(state.home().is_none() && state.unresolved().is_none());
    }
}

#[test]
fn secondary_start_can_only_advance_a_complete_known_unsent_cut() {
    let a = cut();
    let b = Cut {
        head: a.head + 1,
        ..a
    };
    assert!(a.same_secondary_start(a));
    assert!(a.same_secondary_start(b));
    assert!(!b.same_secondary_start(a));
    assert!(!a.same_secondary_start(Cut {
        head: a.head + 9,
        ..a
    }));
    assert!(!Cut {
        head: u32::MAX - 2,
        ..a
    }
    .same_secondary_start(Cut {
        head: u32::MAX - 1,
        ..a
    }));
    assert!(!Cut {
        head: u32::MAX - 2,
        ..a
    }
    .same_secondary_start(Cut { head: 1, ..a }));

    for c in [
        Cut {
            run: b.run - 1,
            ..b
        },
        Cut {
            source: b.source + 1,
            ..b
        },
        Cut {
            control: b.control + 1,
            ..b
        },
        Cut { ps: 6, ..b },
        Cut {
            ps_event: b.ps_event + 1,
            ..b
        },
    ] {
        assert!(!a.same_secondary_start(c));
    }
    for i in [0, 1] {
        let mut c = b;
        c.cards[i].card_ns += 1;
        assert!(!a.same_secondary_start(c));
        let mut c = b;
        c.receipts[i] = Receipt {
            serial: 1,
            phase: 4,
            event: 0,
        };
        assert!(!a.same_secondary_start(c));
        for (phase, serial) in [(2, 1), (4, u64::MAX - 1), (4, u64::MAX), (0, 1)] {
            c.receipts[i] = Receipt {
                serial,
                phase,
                event: 0,
            };
            assert!(!c.same_secondary_start(Cut {
                head: c.head + 1,
                ..c
            }));
        }
    }
    let answered = reply();
    assert!(answered.same_secondary_start(answered));
    assert!(!answered.same_secondary_start(Cut {
        head: answered.head + 1,
        ..answered
    }));
}

#[test]
fn one_secondary_preflight_keeps_the_owner_gate_and_original_deadline() {
    #[derive(Debug, Clone, Copy)]
    enum Case {
        SameOwner,
        ForgedOrigin,
        PrimaryBusy,
        StaleRegistration,
        Drift,
        Expired,
    }
    use Case::*;
    for case in [
        SameOwner,
        ForgedOrigin,
        PrimaryBusy,
        StaleRegistration,
        Drift,
        Expired,
    ] {
        let mut s = State::new(true);
        let claim = lookup(&mut s);
        let t = s
            .complete(
                claim,
                clock(START),
                ready(),
                Completion::Claimed(Outcome::Confirmed),
            )
            .unwrap()
            .ticket
            .unwrap();
        let limit = s.deadline_ns();
        let mut now = clock(START + 1);
        let mut fresh = ready();
        let mut previous = cut();
        match case {
            SameOwner => (),
            ForgedOrigin => previous.head += 1,
            PrimaryBusy => fresh.evidence.primary_query_done = false,
            StaleRegistration => fresh = sample(2, 2, 3, 3, 4, 6),
            Drift => now.boottime_ns += MAX_CLOCK_DRIFT_NS,
            Expired => now = clock(START + HOME_TIMEOUT_NS),
        }
        let current = Cut {
            head: previous.head + 1,
            ..previous
        };
        let recheck = Recheck::FreshBegin { previous, current };
        let ok = matches!(case, SameOwner);
        assert_eq!(s.authorize(t, now, fresh, recheck), ok, "{case:?}");
        assert!(s.origin() == Some(if ok { current } else { cut() }));
        assert_eq!(s.deadline_ns(), limit);
        assert!(!s.authorize(t, now, fresh, recheck));
        assert!(!s.authorize(t, now, ready(), Recheck::Begin(cut())));
    }
}

#[test]
fn first_roaming_home_dispatch_keeps_the_ring_head_separate_from_both_domain_events() {
    // D18 AutomaticProfile.arm and HomeRead.begin. The cut carries the dual
    // card counters and HOME ring head, not the MM serial or the PS counter.
    let owner = Binding {
        generation: 2,
        ..CARD
    };
    let mut s = ready();
    s.current = Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=9 card_event=9 cs_event=15 ps_event=17 epoch=5 events=17 status=READY cs=6 ps=6 cs_act=3 ps_act=3\n").unwrap();
    s.evidence.crosscheck = Some(s.current);
    s.evidence.registration_count = Some(6);
    s.evidence.legacy.flags = Some(33);
    let mut first = cut();
    first.head = 2;
    first.cards[0].card_event = 5;
    first.cards[1] = Card {
        epoch: 5,
        boundary: 9,
        card_event: 9,
        ..first.cards[1]
    };
    first.ps = 6;
    first.ps_event = 17;
    assert!(s.current.roaming() && first.matches(s.current));
    assert!(first
        .receipts
        .iter()
        .all(|r| (r.serial, r.phase, r.event) == (0, 0, 0)));

    let turn = 150_000_000;
    let now = START + 20 * SEC;
    for enabled in [false, true] {
        for lookup in [Lookup::Absent, Lookup::Unpaired] {
            let mut state = State::new(enabled);
            let inspect = state.track(owner, clock(now), s).unwrap().ticket.unwrap();
            assert_eq!(state.registration(), Registration::Packet);
            assert!(inspect.effect() == Effect::Inspect);
            let seen = state
                .complete(
                    inspect,
                    clock(now + 1),
                    s,
                    Completion::Inspected { cut: first, lookup },
                )
                .unwrap();
            if matches!(lookup, Lookup::Unpaired) {
                // Closing the request node cancels an unclaimed request, and
                // the kernel numbers every accepted one. Serial zero proves
                // that the process which left this marker never sent any.
                assert!(seen.ticket.is_some_and(|t| t.effect() == Effect::Begin));
                continue;
            }
            let claim = seen.ticket.unwrap();
            assert!(claim.effect() == Effect::ClaimLookup);
            let pre = state.track(owner, clock(now + turn), s).unwrap();
            assert!(pre.ticket.is_none() && state.pending() == Some(claim));
            let claimed = state
                .complete(
                    claim,
                    clock(now + turn + 1),
                    s,
                    Completion::Claimed(Outcome::Confirmed),
                )
                .unwrap();
            let begin = claimed.ticket.unwrap();
            assert!(begin.effect() == Effect::Begin && begin.card() == s.current.key());
            assert!(state.origin() == Some(first));
            let dispatch = now + 2 * turn;
            let pre = state.track(owner, clock(dispatch), s).unwrap();
            assert!(pre.ticket.is_none() && state.pending() == Some(begin));
            assert!(state.authorize(begin, clock(dispatch + 1), s, Recheck::Begin(first)));
            assert!(!state.authorize(begin, clock(dispatch + 2), s, Recheck::Begin(first)));
            let written = dispatch + 3;
            let done = state
                .complete(
                    begin,
                    clock(written),
                    s,
                    Completion::Begun(Outcome::Confirmed),
                )
                .unwrap();
            assert!(done.ticket.is_none() && !done.close_reader);
            assert_eq!(state.work(), Work::Reading);
            assert!(state.home().is_none() && state.unresolved().is_none());
            let due = written + FIRST_POLL_NS;
            assert_eq!(state.deadline_ns(), Some(due));
            let poll = state.track(owner, clock(due), s).unwrap().ticket.unwrap();
            assert!(poll.effect() == Effect::Poll);
        }
    }
}

#[test]
fn cold_lookup_polls_once_per_ticket_before_publishing_the_pair() {
    let mut state = State::new(true);
    let _ = begin(&mut state);
    let first = START + FIRST_POLL_NS;
    assert_eq!(state.deadline_ns(), Some(first));
    assert!(state
        .track(CARD, clock(first - 1), ready())
        .unwrap()
        .ticket
        .is_none());
    let p = state
        .track(CARD, clock(first), ready())
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(p.effect(), Effect::Poll));
    assert!(state
        .track(CARD, clock(first), ready())
        .unwrap()
        .ticket
        .is_none());
    let _ = state
        .complete(p, clock(first), ready(), Completion::Waiting)
        .unwrap();
    assert_eq!(state.deadline_ns(), Some(first + POLL_NS));
    let now = clock(first + POLL_NS);
    let p2 = state.track(CARD, now, ready()).unwrap().ticket.unwrap();
    assert!(matches!(
        state.complete(p, now, ready(), Completion::Waiting),
        Err(Error::Stale)
    ));
    let claim = state
        .complete(
            p2,
            now,
            ready(),
            Completion::Resolved {
                home: home(),
                cut: reply(),
                allowed: true,
            },
        )
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(claim.effect(),Effect::ClaimPair(value) if value==pair()));
    assert!(state.home().is_none());
    let update = state
        .complete(claim, now, ready(), Completion::Claimed(Outcome::Confirmed))
        .unwrap();
    assert!(update.home == HomeChange::Publish(home()) && update.close_reader);
    assert!(state.home() == Some(home()));
    assert_eq!(state.deadline_ns(), Some(now.boottime_ns + SEC));
    assert_eq!(state.work(), Work::Resolved);
    assert!(state.work().resolved());
    let retired = state.interrupt(CARD).unwrap();
    assert!(retired.home == HomeChange::Clear && state.home().is_none());
    assert!(matches!(state.track(CARD, now, ready()), Err(Error::Stale)));
}

#[test]
fn busy_or_different_cut_defers_without_claiming() {
    for index in 0..3 {
        let mut state = State::new(true);
        let t = inspect(&mut state);
        let mut active = cut();
        if index == 2 {
            active.ps_event += 1;
        } else {
            active.receipts[index] = Receipt {
                serial: 7,
                phase: 2,
                event: 0,
            };
        }
        let update = state
            .complete(
                t,
                clock(START),
                ready(),
                Completion::Inspected {
                    cut: active,
                    lookup: Lookup::Absent,
                },
            )
            .unwrap();
        assert!(update.ticket.is_none() && update.close_reader);
        assert_eq!(state.deadline_ns(), Some(START + 2 * SEC));
        assert!(state
            .track(CARD, clock(START + 2 * SEC - 1), ready())
            .unwrap()
            .ticket
            .is_none());
        assert!(matches!(
            state
                .track(CARD, clock(START + 2 * SEC), ready())
                .unwrap()
                .ticket
                .unwrap()
                .effect(),
            Effect::Inspect
        ));
    }
}

#[test]
fn restore_requires_same_ring_receipt_and_a_fresh_equal_cut() {
    for test in 0..8 {
        let mut state = State::new(true);
        let t = inspect(&mut state);
        let mut stored = pair();
        let mut first = reply();
        match test {
            0 => stored.serial += 1,
            1 => stored.source += 1,
            2 => stored.control += 1,
            3 => first.head += 8,
            4 => stored.event = 0,
            5 => {
                first.receipts[1] = Receipt {
                    serial: 1,
                    phase: 4,
                    event: 0,
                }
            }
            _ => {}
        }
        let lookup = if test == 6 {
            Lookup::Unpaired
        } else {
            Lookup::Existing(stored)
        };
        let out = state
            .complete(
                t,
                clock(START),
                ready(),
                Completion::Inspected { cut: first, lookup },
            )
            .unwrap();
        if test == 5 || test == 7 {
            let t = out.ticket.unwrap();
            assert!(matches!(t.effect(), Effect::Restore(_)));
            let mut observed = first;
            if test == 7 {
                observed.head += 1;
            }
            let _ = state
                .complete(
                    t,
                    clock(START),
                    ready(),
                    Completion::Resolved {
                        cut: observed,
                        home: home(),
                        allowed: true,
                    },
                )
                .unwrap();
        } else {
            assert!(out.ticket.is_none());
        }
        assert_eq!(
            state.work(),
            if test == 5 {
                Work::Resolved
            } else {
                Work::Held
            }
        );
        assert_eq!(state.home().is_some(), test == 5);
    }
}

#[test]
fn mismatched_poll_receipts_never_claim_a_pair() {
    for bad in 0..10 {
        let mut state = State::new(true);
        let _ = begin(&mut state);
        let now = clock(START + FIRST_POLL_NS);
        let p = state.track(CARD, now, ready()).unwrap().ticket.unwrap();
        let mut result = reply();
        match bad {
            0 => result.run += 1,
            1 => result.source += 1,
            2 => result.control += 1,
            3 => result.receipts[1].serial += 1,
            4 => result.receipts[1].event -= 1,
            5 => result.head += 8,
            6 => result.ps_event += 1,
            7 => result.cards[1].card_ns += 1,
            8 => {
                result.receipts[1] = Receipt {
                    serial: 1,
                    phase: 4,
                    event: 0,
                }
            }
            _ => {}
        }
        let out = state
            .complete(
                p,
                now,
                ready(),
                Completion::Resolved {
                    cut: result,
                    home: home(),
                    allowed: bad != 9,
                },
            )
            .unwrap();
        assert!(out.ticket.is_none() && out.close_reader);
        assert_eq!(state.work(), Work::Held);
        assert!(state.home().is_none());
    }
}

/// SIM1 gets another card, or looks up its own network, while the answer of
/// SIM2 is on its way. That answer names only SIM2 and counts.
#[test]
fn nothing_of_the_other_slot_spoils_the_answer() {
    for case in 0..3 {
        let mut state = State::new(true);
        let _ = begin(&mut state);
        let now = clock(START + FIRST_POLL_NS);
        let p = state.track(CARD, now, ready()).unwrap().ticket.unwrap();
        let mut cut = reply();
        if case != 1 {
            let card = &mut cut.cards[0];
            card.card_event += 2;
            card.boundary = card.card_event;
            card.epoch += 1;
        }
        if case != 0 {
            cut.receipts[0] = Receipt {
                serial: 1,
                phase: 4,
                event: 0,
            };
        }
        let resolved = Completion::Resolved {
            cut,
            home: home(),
            allowed: true,
        };
        let out = state.complete(p, now, ready(), resolved).unwrap();
        assert!(matches!(out.ticket.unwrap().effect(), Effect::ClaimPair(_)));
    }
}

#[test]
fn settings_policy_and_profile_availability_use_different_deadlines() {
    for granted in [false, true] {
        let mut state = State::new(true);
        let t = settings(&mut state);
        let now = clock(START + SEC);
        let decision = state
            .complete(t, now, ready(), Completion::Settings(granted))
            .unwrap();
        let (work, seconds) = if granted {
            let _ = state
                .complete(
                    decision.ticket.unwrap(),
                    now,
                    ready(),
                    Completion::Built(None),
                )
                .unwrap();
            (Work::Unavailable, 120)
        } else {
            (Work::Policy, 30)
        };
        assert_eq!(state.work(), work);
        assert_eq!(state.deadline_ns(), Some(now.boottime_ns + seconds * SEC));
        assert!(!state.work().resolved());
        assert!(state.home().is_some());
    }
}

#[test]
fn settings_changed_and_timeout_cancel_the_original_operation() {
    for changed in [false, true] {
        let mut state = State::new(true);
        let t = settings(&mut state);
        let now = clock(START + SEC + SETTINGS_TIMEOUT_NS);
        let update = if changed {
            state.policy_changed(now)
        } else {
            state.track(CARD, now, ready())
        }
        .unwrap();
        assert!(update.cancel == Some(t));
        assert_eq!(
            state.deadline_ns(),
            Some(now.boottime_ns + if changed { 2 * SEC } else { 30 * SEC })
        );
        assert!(matches!(
            state.complete(t, now, ready(), Completion::Settings(true)),
            Err(Error::Stale)
        ));
        assert!(state.unresolved().is_none());
    }
}

#[test]
fn changed_registration_during_settings_has_no_build_permission() {
    let mut state = State::new(true);
    let t = settings(&mut state);
    let changed = sample(2, 2, 3, 3, 6, 7);
    let out = state
        .complete(t, clock(START + SEC), changed, Completion::Settings(true))
        .unwrap();
    assert!(out.ticket.is_none());
    assert_eq!(state.work(), Work::Policy);
}

#[test]
fn home_only_legacy_ineligible_and_claimed_attach_are_quiet() {
    for i in 0..6 {
        let mut state = State::new(i != 0);
        restore(&mut state);
        let mut s = ready();
        match i {
            1 => s.evidence.legacy.attach_exists = Some(true),
            2 => s.evidence.legacy.device_present = false,
            3 => s.evidence.legacy.flags = Some(2),
            4 => s.evidence.legacy.attach_exists = None,
            5 => s = sample(2, 2, 3, 33, 6, 7),
            _ => {}
        }
        let out = state.track(CARD, clock(START + SEC), s).unwrap();
        assert!(out.ticket.is_none());
        assert_eq!(
            state.work(),
            if matches!(i, 1 | 4) {
                Work::Held
            } else {
                Work::Resolved
            }
        );
    }
}

#[test]
fn submit_needs_one_fresh_equal_profile_and_matching_settings() {
    for case in 0..6 {
        let mut state = State::new(true);
        let (t, mut s) = submit(&mut state);
        let now = clock(START + SEC);
        let original = body();
        let mut rebuilt = original;
        if case == 1 {
            rebuilt[4] += 1;
        }
        if case == 2 {
            s.evidence.legacy.data_enabled = false;
        }
        if case == 3 {
            s.evidence.legacy.attach_exists = None;
        }
        let profile = Profile::new(if case == 4 { 2 } else { 1 }, &original).unwrap();
        let proof = Recheck::Submit {
            profile,
            original: &original,
            rebuilt: &rebuilt,
            same_selection: case != 5,
        };
        let granted = state.authorize(t, now, s, proof);
        assert_eq!(granted, case == 0);
        assert!(!state.authorize(t, now, s, proof));
        let outcome = if granted {
            Outcome::Confirmed
        } else {
            Outcome::Rejected
        };
        let done = state
            .complete(t, now, s, Completion::Submitted(outcome))
            .unwrap();
        assert!(done.ticket.is_none());
        assert_eq!(
            state.work(),
            if granted { Work::Submitted } else { Work::Held }
        );
        assert!(state
            .track(CARD, clock(START + 200 * SEC), ready())
            .unwrap()
            .ticket
            .is_none());
        assert!(matches!(
            state.complete(t, now, s, Completion::Submitted(outcome)),
            Err(Error::Stale)
        ));
    }
}

#[test]
fn unknown_submit_blocks_until_exact_reconciliation_without_replay() {
    for outcome in [Outcome::Confirmed, Outcome::Rejected] {
        let mut state = State::new(true);
        let (t, s) = submit(&mut state);
        let now = clock(START + SEC);
        let original = body();
        assert!(state.authorize(
            t,
            now,
            s,
            Recheck::Submit {
                profile: Profile::new(1, &original).unwrap(),
                original: &original,
                rebuilt: &original,
                same_selection: true
            }
        ));
        let _ = state
            .complete(t, now, s, Completion::Submitted(Outcome::Unknown))
            .unwrap();
        assert_eq!(state.work(), Work::Uncertain);
        assert!(state.unresolved() == Some(t));
        assert!(state
            .track(CARD, clock(START + 100 * SEC), ready())
            .unwrap()
            .ticket
            .is_none());
        assert!(matches!(
            state.reconcile(t, Outcome::Unknown),
            Err(Error::Stale)
        ));
        let settled = state.reconcile(t, outcome).unwrap();
        assert!(settled.ticket.is_none() && state.unresolved().is_none());
        assert_eq!(
            state.work(),
            if outcome == Outcome::Confirmed {
                Work::Submitted
            } else {
                Work::Held
            }
        );
        assert!(matches!(state.reconcile(t, outcome), Err(Error::Stale)));
        assert!(state
            .track(CARD, clock(START + 101 * SEC), ready())
            .unwrap()
            .ticket
            .is_none());
    }
}

#[test]
fn interrupted_writes_block_new_generations_and_stale_callbacks() {
    let mut state = State::new(true);
    let t = lookup(&mut state);
    let retired = state.interrupt(CARD).unwrap();
    assert!(retired.cancel == Some(t) && retired.close_reader);
    let newer = Binding {
        slot: Slot::Two,
        generation: 2,
    };
    assert!(state
        .track(newer, clock(START + 1), ready())
        .unwrap()
        .ticket
        .is_none());
    assert!(state.unresolved() == Some(t));
    assert!(matches!(
        state.complete(
            t,
            clock(START + 1),
            ready(),
            Completion::Claimed(Outcome::Confirmed)
        ),
        Err(Error::Stale)
    ));
    let _ = state.reconcile(t, Outcome::Rejected).unwrap();
    let next = state
        .track(newer, clock(START + 2), ready())
        .unwrap()
        .ticket
        .unwrap();
    assert!(next.serial() > t.serial());
    assert_eq!(next.binding(), newer);
    assert!(matches!(
        state.track(CARD, clock(START + 3), ready()),
        Err(Error::Stale)
    ));
}

#[test]
fn home_timeout_holds_original_begin_ticket() {
    let mut state = State::new(true);
    let first = begin(&mut state);
    let update = state
        .track(CARD, clock(START + HOME_TIMEOUT_NS), ready())
        .unwrap();
    assert!(update.close_reader && update.ticket.is_none());
    assert!(state.unresolved() == Some(first));
    assert_eq!(state.work(), Work::Uncertain);
    let _ = state.reconcile(first, Outcome::Confirmed).unwrap();
    assert_eq!(state.work(), Work::Held);
}

#[test]
fn marker_identity_and_little_endian_layout_are_checked() {
    let expected = pair();
    let bytes = expected.encode();
    assert_eq!(u64::from_le_bytes(bytes[8..16].try_into().unwrap()), 9);
    let meta = MarkerMetadata {
        uid: 0,
        regular: true,
        links: 1,
        mode: 0o600,
    };
    assert!(Pair::decode(&bytes, meta).unwrap() == expected);
    for invalid in [
        MarkerMetadata { uid: 1, ..meta },
        MarkerMetadata {
            regular: false,
            ..meta
        },
        MarkerMetadata { links: 2, ..meta },
        MarkerMetadata {
            mode: 0o644,
            ..meta
        },
    ] {
        assert!(Pair::decode(&bytes, invalid).is_err());
    }
    assert!(Pair::decode(&bytes[..31], meta).is_err());
    assert!(Pair::decode(&[0; 33], meta).is_err());
    let mut bad = bytes;
    bad[15] = 1;
    assert!(Pair::decode(&bad, meta).is_err());
}

#[test]
fn profile_and_home_shapes_are_bounded() {
    assert_eq!(home().as_str(), "00101");
    assert_eq!(Home::new("001001").unwrap().as_str(), "001001");
    for invalid in ["", "0010", "0010000", "0010A", "００１０１"] {
        assert!(Home::new(invalid).is_err());
    }
    assert!(Profile::new(0, &body()).is_err());
    assert!(Profile::new(1, &body()[..319]).is_err());
    for idx in [0, 1, 2, 3, 105, 106, 107, 108, 109, 110, 111, 319] {
        let mut invalid = body();
        invalid[idx] ^= 1;
        assert!(Profile::new(1, &invalid).is_err());
    }
}

#[test]
fn failed_poll_keeps_the_begin_barrier_and_never_issues_a_new_request() {
    let mut state = State::new(true);
    let begin = begin(&mut state);
    let now = clock(START + FIRST_POLL_NS);
    let poll = state.track(CARD, now, ready()).unwrap().ticket.unwrap();
    let failed = state
        .complete(poll, now, ready(), Completion::Failed)
        .unwrap();
    assert!(failed.close_reader && failed.ticket.is_none());
    assert!(state.unresolved() == Some(begin));
    assert!(matches!(
        state.reconcile(poll, Outcome::Confirmed),
        Err(Error::Stale)
    ));
    assert!(state
        .track(CARD, clock(START + 20 * SEC), ready())
        .unwrap()
        .ticket
        .is_none());
}

#[test]
fn stale_timestamp_cannot_remove_an_unknown_attempt() {
    let mut state = State::new(true);
    let t = lookup(&mut state);
    let update = state
        .complete(
            t,
            clock(START - 1),
            ready(),
            Completion::Claimed(Outcome::Unknown),
        )
        .unwrap();
    assert!(update.close_reader);
    assert_eq!(state.work(), Work::Uncertain);
    assert!(state.unresolved() == Some(t));
    assert!(state
        .track(CARD, clock(START + 1), ready())
        .unwrap()
        .ticket
        .is_none());
}

#[test]
fn begin_deadline_distinguishes_preflight_and_unknown_dispatch() {
    for granted in [false, true] {
        let mut state = State::new(true);
        let t = lookup(&mut state);
        let t = state
            .complete(
                t,
                clock(START),
                ready(),
                Completion::Claimed(Outcome::Confirmed),
            )
            .unwrap()
            .ticket
            .unwrap();
        assert_eq!(state.deadline_ns(), Some(START + HOME_TIMEOUT_NS));
        let mut observed = cut();
        if !granted {
            observed.source += 1;
        }
        assert_eq!(
            state.authorize(t, clock(START), ready(), Recheck::Begin(observed)),
            granted
        );
        assert!(!state.authorize(t, clock(START), ready(), Recheck::Begin(cut())));
        let finished = state
            .track(CARD, clock(START + HOME_TIMEOUT_NS), ready())
            .unwrap();
        assert!(finished.cancel == Some(t) && finished.close_reader);
        assert_eq!(state.unresolved().is_some(), granted);
        assert_eq!(
            state.work(),
            if granted { Work::Uncertain } else { Work::Idle }
        );
    }
}

#[test]
fn changed_card_observation_between_pair_and_publish_is_rejected() {
    let mut state = State::new(true);
    let _ = begin(&mut state);
    let now = clock(START + FIRST_POLL_NS);
    let poll = state.track(CARD, now, ready()).unwrap().ticket.unwrap();
    let claim = state
        .complete(
            poll,
            now,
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
    let changed = sample(2, 2, 3, 3, 6, 7);
    let done = state
        .complete(claim, now, changed, Completion::Claimed(Outcome::Confirmed))
        .unwrap();
    assert!(done.home == HomeChange::None && state.home().is_none());
    // Not published for the older observation, and looked at again.
    assert!(done.ticket.is_none() && done.close_reader);
    assert_eq!((state.gate(), state.work()), (Gate::Next, Work::Idle));
}

fn held() -> (State, Ticket) {
    let mut state = State::new(true);
    let t = inspect(&mut state);
    // The kernel already accepted one request of this run.
    let mut spent = cut();
    spent.receipts[1].serial = 1;
    spent.receipts[1].phase = 4;
    let _ = state
        .complete(
            t,
            clock(START),
            ready(),
            Completion::Inspected {
                cut: spent,
                lookup: Lookup::Unpaired,
            },
        )
        .unwrap();
    assert_eq!(state.work(), Work::Held);
    (state, t)
}

#[test]
fn fallback_publishes_only_from_the_original_held_lookup() {
    let (mut state, t) = held();
    let now = clock(START + SEC);
    let out = state.accept_fallback(t, now, ready(), home()).unwrap();
    assert!(matches!(out.home,HomeChange::Publish(x) if x==home()));
    assert_eq!(state.work(), Work::Resolved);
    assert_eq!(state.deadline_ns(), Some(START + 2 * SEC));
    assert!(out.ticket.is_none());
    assert!(state.accept_fallback(t, now, ready(), home()).is_err());
    let ask = state
        .track(CARD, clock(START + 2 * SEC), ready())
        .unwrap()
        .ticket
        .unwrap();
    assert!(matches!(ask.effect(), Effect::ReadSettings { .. }));
}

#[test]
fn fallback_rejects_stale_epoch_clock_owner_and_independent_witness() {
    let (mut state, old) = held();
    let now = clock(START + SEC);
    assert!(state
        .accept_fallback(old, clock(START - 1), ready(), home())
        .is_err());
    let mut changed = ready();
    changed.current=Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=6 card_event=6 cs_event=7 ps_event=8 epoch=2 events=8 status=READY cs=2 ps=2 cs_act=3 ps_act=3\n").unwrap();
    changed.evidence.crosscheck = Some(changed.current);
    assert!(state.accept_fallback(old, now, changed, home()).is_err());
    let mut lost = ready();
    lost.evidence.same_bus_owned = false;
    assert!(state.accept_fallback(old, now, lost, home()).is_err());
    lost = ready();
    lost.evidence.crosscheck = Some(changed.current);
    assert!(state.accept_fallback(old, now, lost, home()).is_err());
    let _ = state.interrupt(CARD).unwrap();
    let new_owner = Binding {
        generation: 2,
        ..CARD
    };
    let next = state
        .track(new_owner, now, ready())
        .unwrap()
        .ticket
        .unwrap();
    let mut spent = cut();
    spent.receipts[1].serial = 1;
    spent.receipts[1].phase = 4;
    let _ = state
        .complete(
            next,
            now,
            ready(),
            Completion::Inspected {
                cut: spent,
                lookup: Lookup::Unpaired,
            },
        )
        .unwrap();
    assert!(state.accept_fallback(old, now, ready(), home()).is_err());
    assert!(state.home().is_none());
    let _ = state.accept_fallback(next, now, ready(), home()).unwrap();
}

#[test]
fn fallback_cannot_cross_pending_or_uncertain_work() {
    let mut state = State::new(true);
    let t = lookup(&mut state);
    assert!(state
        .accept_fallback(t, clock(START), ready(), home())
        .is_err());
    assert!(state.pending() == Some(t));
    let _ = state
        .complete(
            t,
            clock(START),
            ready(),
            Completion::Claimed(Outcome::Unknown),
        )
        .unwrap();
    assert!(state
        .accept_fallback(t, clock(START), ready(), home())
        .is_err());
    assert!(state.unresolved() == Some(t) && state.home().is_none());
}

#[test]
fn unknown_wake_offset_denies_the_check_and_requires_a_new_cs_interval() {
    let mut state = State::new(true);
    let s = sample(6, 1, 3, 3, 4, 5);
    assert!(state.track(CARD, clock(START), s).unwrap().ticket.is_none());
    let due = START + CS_GRACE_NS;
    let mut unknown = s;
    unknown.evidence.wake_offset_ns = None;
    assert!(state
        .track(CARD, clock(due), unknown)
        .unwrap()
        .ticket
        .is_none());
    assert_eq!(state.gate(), Gate::Clock);
    assert_eq!(state.registration(), Registration::Wait);
    for now in [due + 1, due + CS_GRACE_NS] {
        assert!(state.track(CARD, clock(now), s).unwrap().ticket.is_none());
    }
    let out = state.track(CARD, clock(due + 1 + CS_GRACE_NS), s).unwrap();
    assert!(matches!(
        out.ticket.map(|t| t.effect()),
        Some(Effect::Inspect)
    ));
}

#[test]
fn an_unsent_home_request_is_repeated_a_bounded_number_of_times() {
    let mut state = State::new(true);
    let mut ticket = inspect(&mut state);
    let mut now = START;
    let mut lookup = Lookup::Absent;
    for attempt in 1..=10 {
        let mut next = state
            .complete(
                ticket,
                clock(now),
                ready(),
                Completion::Inspected { cut: cut(), lookup },
            )
            .unwrap()
            .ticket
            .unwrap();
        if attempt == 1 {
            assert!(next.effect() == Effect::ClaimLookup);
            next = state
                .complete(
                    next,
                    clock(now),
                    ready(),
                    Completion::Claimed(Outcome::Confirmed),
                )
                .unwrap()
                .ticket
                .unwrap();
        }
        assert!(next.effect() == Effect::Begin);
        let update = state
            .complete(
                next,
                clock(now),
                ready(),
                Completion::Begun(Outcome::Rejected),
            )
            .unwrap();
        assert!(update.ticket.is_none() && state.unresolved().is_none());
        if attempt == 10 {
            assert_eq!(state.work(), Work::Held);
            break;
        }
        assert_eq!(state.work(), Work::Idle);
        now += 3 * SEC;
        ticket = state
            .track(CARD, clock(now), ready())
            .unwrap()
            .ticket
            .unwrap();
        assert!(ticket.effect() == Effect::Inspect);
        lookup = Lookup::Unpaired;
    }
}

#[test]
fn legacy_wait_shows_each_blocker_without_an_attach_or_a_stale_card() {
    use LegacyBlock::*;
    let mut state = State::new(true);
    restore(&mut state);
    let mut edge = ready();
    edge.evidence.legacy.flags = Some(39);
    edge.evidence.legacy.ims_unregistered = false;
    let now = START + SEC;
    for (n, flags, clear, expected) in [
        (0, 39, false, vec![Flag1, Flag2, ImsNotClear]),
        (1, 39, false, vec![Flag1, Flag2, ImsNotClear]),
        (2, 39, true, vec![Flag1, Flag2]),
        (3, 33, false, vec![ImsNotClear]),
        (4, 33, false, vec![ImsNotClear]),
    ] {
        edge.evidence.legacy.flags = Some(flags);
        edge.evidence.legacy.ims_unregistered = clear;
        let update = state.track(CARD, clock(now + n), edge).unwrap();
        assert!(update.ticket.is_none() && state.pending().is_none());
        assert_eq!(state.work(), Work::Resolved);
        assert_eq!(state.gate(), Gate::Legacy);
        assert_eq!(state.diagnosis(), Some(Diagnosis::Reason(Gate::Legacy)));
        let wait = state.legacy_wait().unwrap();
        assert_eq!((wait.circuit, wait.packet), ("edge", "edge"));
        assert_eq!(wait.reasons().collect::<Vec<_>>(), expected);
        if n == 0 {
            assert_eq!(
                format!("{wait:?}"),
                "cs=edge ps=edge blocked=[Flag1, Flag2, ImsNotClear]"
            );
        }
    }

    let next = Binding {
        generation: CARD.generation + 1,
        ..CARD
    };
    let mut replacement = ready();
    let row = b"version=2 run_ns=1000000000 channel=195 boundary=7 card_event=9 cs_event=10 ps_event=11 epoch=2 events=11 status=READY cs=2 ps=2 cs_act=3 ps_act=3\n";
    replacement.current = Observation::parse(row).unwrap();
    replacement.evidence.crosscheck = Some(replacement.current);
    let update = state.track(next, clock(now + 5), replacement).unwrap();
    assert!(matches!(
        update.ticket.map(|t| t.effect()),
        Some(Effect::Inspect)
    ));
    assert!(state.legacy_wait().is_none() && state.home().is_none());
}

#[test]
fn legacy_diagnostics_do_not_move_any_flag_or_ims_boundary() {
    use LegacyBlock::*;
    for flags in 0u32..=255 {
        for clear in [false, true] {
            let mut state = State::new(true);
            restore(&mut state);
            let mut s = ready();
            s.evidence.legacy.flags = Some(flags);
            s.evidence.legacy.ims_unregistered = clear;
            let tick = state.track(CARD, clock(START + SEC), s).unwrap();
            let open = clear && flags & 30 == 0;
            assert_eq!(tick.ticket.is_some(), open);
            if let Some(ticket) = tick.ticket {
                assert!(matches!(ticket.effect(), Effect::ReadSettings { .. }));
                assert!(state.legacy_wait().is_none());
            } else {
                assert_eq!(state.gate(), Gate::Legacy);
                let mut causes: Vec<_> = [Flag1, Flag2, Flag3, Flag4]
                    .into_iter()
                    .enumerate()
                    .filter_map(|(bit, cause)| (flags & (2 << bit) != 0).then_some(cause))
                    .collect();
                if !clear {
                    causes.push(ImsNotClear);
                }
                assert_eq!(
                    state.legacy_wait().unwrap().reasons().collect::<Vec<_>>(),
                    causes
                );
            }
        }
    }
}

#[test]
fn legacy_policy_and_domain_denials_are_independent_and_rechecked() {
    use LegacyBlock::*;
    let mut state = State::new(true);
    restore(&mut state);
    let mut s = ready();
    let l = &mut s.evidence.legacy;
    l.flags = None;
    l.d_run = None;
    l.e_run = Some(2 * SEC);
    l.no_apn_override = false;
    l.data_enabled = false;
    l.ims_unregistered = false;
    l.no_initial_pending = false;
    l.allowed_modes = 6;
    let now = START + SEC;
    assert!(state.track(CARD, clock(now), s).unwrap().ticket.is_none());
    assert_eq!(
        state.legacy_wait().unwrap().reasons().collect::<Vec<_>>(),
        [
            FlagsMissing,
            DRun,
            ERun,
            Override,
            DataOff,
            ImsNotClear,
            InitialPending,
            LteNotAllowed
        ]
    );
    let changed = sample(2, 2, 3, 33, 6, 7);
    assert!(state
        .track(CARD, clock(now + 1), changed)
        .unwrap()
        .ticket
        .is_none());
    let wait = state.legacy_wait().unwrap();
    assert_eq!((wait.circuit, wait.packet), ("edge", "lte"));
    assert_eq!(wait.reasons().collect::<Vec<_>>(), [DomainMismatch]);
    let lte = sample(2, 2, 33, 33, 8, 9);
    assert!(state
        .track(CARD, clock(now + 2), lte)
        .unwrap()
        .ticket
        .is_none());
    assert_eq!(
        state.legacy_wait().unwrap().reasons().collect::<Vec<_>>(),
        [Not2g]
    );
    state.interrupt_registration();
    assert!(state.legacy_wait().is_none());
}

#[test]
fn a_new_ims_or_profile_block_during_settings_withdraws_the_request() {
    use LegacyBlock::*;
    for (flag, clear, expected) in [(2, true, Flag1), (0, false, ImsNotClear)] {
        let mut state = State::new(true);
        let pending = settings(&mut state);
        let mut s = ready();
        s.evidence.legacy.flags = Some(flag);
        s.evidence.legacy.ims_unregistered = clear;
        let tick = state.track(CARD, clock(START + SEC + 1), s).unwrap();
        assert!(tick.ticket.is_none() && tick.cancel == Some(pending));
        assert!(state.pending().is_none());
        assert_eq!(
            state.legacy_wait().unwrap().reasons().collect::<Vec<_>>(),
            [expected]
        );
    }
}
