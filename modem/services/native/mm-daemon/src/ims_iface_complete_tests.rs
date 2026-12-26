// Included by the tests of ims_interface.rs, whose stubs it uses.
const S: u64 = 1_000_000_000;

/// The same, and the modem has not reported the end of the silent session.
fn ended(code: i32) -> (State<JobStub, usize>, Launcher, Gate, u64) {
    let (mut owner, launch, gate, at) = silent(code);
    owner.close_sent();
    (owner, launch, gate, at)
}
/// The first helper of a lane has ended with this exit code at 12.1 s.
fn silent(code: i32) -> (State<JobStub, usize>, Launcher, Gate, u64) {
    let (mut owner, launch, mut gate) = setup(Some(code));
    start(&mut owner, &launch, &mut gate);
    let at = 12 * S + POLL_NS;
    let step = owner.turn(at, Some(observe(false)), &launch, &mut gate);
    assert!(matches!(step, Ok(Step::Finished(_))));
    (owner, launch, gate, at)
}
fn exits(launch: &mut Launcher, code: Option<i32>) {
    launch.results = VecDeque::from([Ok(Some(Exit::from_code(code)))]);
}
fn claims(gate: &Gate) -> usize {
    let log = gate.log.borrow();
    log.iter().filter(|e| matches!(e, Event::Claim(_))).count()
}

#[test]
fn an_address_after_the_helper_gave_up_still_brings_the_lane_up() {
    let (mut owner, mut launch, mut gate, at) = ended(74);
    // The claim is settled and nothing of the lane is occupied.
    assert!(owner.idle() && !owner.fault && gate.reserved.is_none());
    assert_eq!(owner.last_exit, Some(Exit::Unfinished));
    let missing = observe(false);
    assert_eq!(
        owner.turn(at + 1, Some(missing.clone()), &launch, &mut gate),
        Ok(Step::Blocked)
    );
    assert_eq!(owner.renew(at + 1, Some(&missing), &launch), Renew::Idle);
    // The kernel has the address now. No client before the routes are
    // proven, and no second claim.
    exits(&mut launch, Some(0));
    let seen = at + 2 * S;
    let ready = unrouted();
    assert_eq!(
        owner.turn(seen, Some(ready.clone()), &launch, &mut gate),
        Ok(Step::Blocked)
    );
    assert_eq!(owner.renew(seen, Some(&ready), &launch), Renew::Started);
    assert!(owner.idle());
    assert_eq!(
        owner.turn(seen + 1, Some(ready.clone()), &launch, &mut gate),
        Ok(Step::Blocked)
    );
    assert_eq!(
        owner.renew(seen + POLL_NS, Some(&observe(true)), &launch),
        Renew::Completed
    );
    assert_eq!(
        owner.turn(seen + POLL_NS, Some(observe(true)), &launch, &mut gate),
        Ok(Step::Ready)
    );
    assert_eq!((submits(&gate), claims(&gate)), (2, 1));
    // From here on it is an ordinary proven configuration.
    assert!(owner.completion.is_none());
    let renewal = owner.renewal.as_ref().unwrap();
    assert_eq!(renewal.due, seen + POLL_NS + RENEW_NS);
    assert_eq!(
        owner.renew(seen + S, Some(&observe(true)), &launch),
        Renew::Idle
    );
}

#[test]
fn runs_without_an_address_are_few_and_further_and_further_apart() {
    let (mut owner, launch, mut gate, end) = ended(74);
    let missing = observe(false);
    let mut started = Vec::new();
    for tick in 1..7200 {
        let at = end + tick * S;
        assert_eq!(
            owner.turn(at, Some(missing.clone()), &launch, &mut gate),
            Ok(Step::Blocked)
        );
        // Calls, data and the other line never wait for a run.
        assert!(owner.idle() && gate.reserved.is_none());
        if owner.renew(at, Some(&missing), &launch) == Renew::Started {
            started.push(tick);
            assert_eq!(
                owner.renew(at + POLL_NS, Some(&missing), &launch),
                Renew::Retry
            );
        }
    }
    assert_eq!(started, [20, 40, 80, 160, 320, 620]);
    assert_eq!(claims(&gate), 1);
    // An address after two hours is still taken.
    let at = end + 7200 * S;
    assert_eq!(owner.renew(at, Some(&unrouted()), &launch), Renew::Started);
}

#[test]
fn an_address_whose_routes_cannot_be_set_does_not_loop() {
    for code in [69, 73, 74] {
        let (mut owner, mut launch, gate, end) = ended(74);
        exits(&mut launch, Some(code));
        let ready = unrouted();
        let mut started = Vec::new();
        let mut closing = Vec::new();
        for tick in 2..7200 {
            let at = end + tick * S;
            match owner.renew(at, Some(&ready), &launch) {
                Renew::Started => {
                    started.push(tick);
                    let step = owner.renew(at + POLL_NS, Some(&ready), &launch);
                    assert_eq!(step, Renew::Retry);
                }
                // A new session is all that is left, and it is asked for
                // until the modem reports the end of this one.
                Renew::Dead => {
                    closing.push(tick);
                    owner.close_sent();
                }
                other => assert!(matches!(other, Renew::Idle | Renew::Retry), "{other:?}"),
            }
        }
        assert_eq!(started, [2, 22, 62, 142, 302, 602]);
        assert!(closing[0] > 602 && closing.windows(2).all(|w| w[1] - w[0] >= 20));
        assert_eq!(submits(&gate), 7);
    }
}

#[test]
fn an_uncertain_end_is_never_repeated_on_the_same_session() {
    // The first helper, without and with an address.
    for code in [75, 7] {
        for seen in [observe(false), unrouted()] {
            let (mut owner, launch, mut gate, end) = silent(code);
            assert!(!owner.fault && owner.idle() && gate.reserved.is_none());
            for tick in 1..1000 {
                let at = end + tick * S;
                let step = owner.renew(at, Some(&seen), &launch);
                assert_eq!(step, Renew::Dead);
                assert_eq!(
                    owner.turn(at, Some(seen.clone()), &launch, &mut gate),
                    Ok(Step::Blocked)
                );
            }
            assert_eq!((submits(&gate), claims(&gate)), (1, 1));
        }
    }
    // A later one.
    for code in [Some(75), Some(7), None] {
        let (mut owner, mut launch, mut gate, end) = ended(74);
        exits(&mut launch, code);
        let ready = unrouted();
        let at = end + 2 * S;
        assert_eq!(owner.renew(at, Some(&ready), &launch), Renew::Started);
        assert_eq!(
            owner.renew(at + POLL_NS, Some(&ready), &launch),
            Renew::Retry
        );
        for tick in 1..1000 {
            let at = at + tick * S;
            assert_eq!(owner.renew(at, Some(&ready), &launch), Renew::Dead);
            assert_eq!(
                owner.turn(at, Some(ready.clone()), &launch, &mut gate),
                Ok(Step::Blocked)
            );
        }
        assert_eq!((submits(&gate), claims(&gate)), (2, 1));
    }
}

/// r7.6, 23.12.: Configure at 24.607 s, the address after 0.1 s, the helper
/// ended with 75 in the same moment, and SIM2 had no IMS until a restart.
#[test]
fn a_helper_in_doubt_costs_one_session_and_not_the_line() {
    let (mut owner, mut launch, mut gate) = setup(Some(75));
    gate.pdn = true;
    gate.receipts = true;
    gate.verdict = Some(Outcome::Confirmed);
    let mut from = 20 * S;
    for n in 1..=3 {
        let missing = closed((n > 1).then(|| n - 1));
        for (tick, obs, step) in [
            (0, missing.clone(), Step::Submitted),
            (1, missing.clone(), Step::Finished(Outcome::Confirmed)),
            (2, missing, Step::Submitted),
            (3, observe(false), Step::Finished(Outcome::Confirmed)),
            (4, observe(false), Step::Submitted),
            (5, unrouted(), Step::Finished(Outcome::Rejected)),
            (6, unrouted(), Step::Blocked),
        ] {
            let at = from + tick * POLL_NS;
            let got = owner.turn(at, Some(obs), &launch, &mut gate);
            assert_eq!(got, Ok(step), "session {n} tick {tick}");
        }
        assert!(!owner.fault);
        let end = from + 7 * POLL_NS;
        assert_eq!(owner.renew(end, Some(&unrouted()), &launch), Renew::Dead);
        owner.close_sent();
        // The first time the next session follows at once, then it waits.
        let next = end + S;
        if n > 1 {
            let lost = Some(closed(Some(n)));
            for at in [next, from + 119 * S] {
                assert_eq!(
                    owner.turn(at, lost.clone(), &launch, &mut gate),
                    Ok(Step::Blocked)
                );
            }
        }
        from = if n > 1 { from + 241 * S } else { next };
    }
    exits(&mut launch, Some(0));
    configure_cycle(&mut owner, &launch, &mut gate, from, Some(3));
    assert!(!owner.doubted && owner.completion.is_none());
}

#[test]
fn only_the_same_link_of_the_same_card_is_completed() {
    for change in 0..8 {
        let (mut owner, mut launch, gate, end) = ended(74);
        exits(&mut launch, Some(0));
        let mut next = unrouted();
        match change {
            0 => next.generation.epoch += 1,
            1 => next.generation.card_event += 1,
            2 => next.link.as_mut().unwrap().index += 1,
            3 => next.link.as_mut().unwrap().dir.1 += 1,
            4 => next.link.as_mut().unwrap().alias.as_mut().unwrap().bytes[0] ^= 1,
            5 => {
                next.link = None;
                next.closed = Some(1);
            }
            // A move of the radio only waits.
            6 => next.ps = 0,
            _ => next.sim_ready = false,
        }
        let at = end + 2 * S;
        let step = owner.renew(at, Some(&next), &launch);
        assert_eq!(submits(&gate), 1);
        if change < 6 {
            assert_eq!(step, Renew::Ended);
            assert!(owner.completion.is_none());
        } else {
            assert_eq!(step, Renew::Waiting);
            let step = owner.renew(at + RECHECK_NS, Some(&unrouted()), &launch);
            assert_eq!(step, Renew::Started);
        }
    }
}

#[test]
fn a_success_without_its_session_or_card_proves_nothing() {
    for change in 0..4 {
        let (mut owner, mut launch, mut gate, end) = ended(74);
        exits(&mut launch, Some(0));
        let at = end + 2 * S;
        assert_eq!(owner.renew(at, Some(&unrouted()), &launch), Renew::Started);
        let mut next = Some(unrouted());
        match change {
            0 => next = None,
            1 => next = Some(observe(false)),
            2 => next.as_mut().unwrap().generation.epoch += 1,
            _ => next.as_mut().unwrap().link.as_mut().unwrap().index += 1,
        }
        let step = owner.renew(at + POLL_NS, next.as_ref(), &launch);
        assert!(owner.renewal.is_none());
        let cancels = gate.log.borrow().contains(&Event::Cancel);
        assert_eq!(cancels, change > 1);
        if change < 2 {
            assert_eq!(step, Renew::Retry);
            assert_eq!(
                owner.turn(at + S, Some(unrouted()), &launch, &mut gate),
                Ok(Step::Blocked)
            );
        } else {
            assert_eq!(step, Renew::Waiting);
        }
    }
}

#[test]
fn a_run_past_its_deadline_is_reaped_before_the_next_one() {
    let (mut owner, mut launch, gate, end) = ended(74);
    launch.results = VecDeque::from([Ok(None), Ok(None), Ok(Some(Exit::Unexpected))]);
    let ready = unrouted();
    let at = end + 2 * S;
    assert_eq!(owner.renew(at, Some(&ready), &launch), Renew::Started);
    // The phone slept meanwhile: its clock has gone on, the helper has not.
    let late = at + LIMIT_NS;
    for tick in 0..3 {
        let step = owner.renew(late + tick * POLL_NS, Some(&ready), &launch);
        assert_eq!(step, Renew::Waiting);
        assert_eq!(submits(&gate), 2);
    }
    assert_eq!(
        owner.renew(late + 3 * POLL_NS, Some(&ready), &launch),
        Renew::Idle
    );
    exits(&mut launch, Some(0));
    let next = late + 4 * POLL_NS;
    assert_eq!(owner.renew(next, Some(&ready), &launch), Renew::Started);
    assert_eq!(
        owner.renew(next + POLL_NS, Some(&ready), &launch),
        Renew::Completed
    );
}

#[test]
fn a_withdrawn_line_gives_the_work_back_and_a_shutdown_ends_it() {
    let (mut owner, launch, mut gate, end) = ended(74);
    // The public owner of the same card is made anew.
    owner.end_renewal();
    assert!(owner.completion.is_none());
    let mut next = observe(false);
    next.binding.generation += 1;
    assert_eq!(
        owner.turn(end + S, Some(next), &launch, &mut gate),
        Ok(Step::Submitted)
    );
    assert_eq!(claims(&gate), 2);
    // Shutdown while the first helper runs: collected, nothing follows.
    let (mut owner, launch, mut gate) = setup(Some(74));
    start(&mut owner, &launch, &mut gate);
    assert_eq!(
        owner.drain_configure(12 * S, Some(&observe(false)), &mut gate),
        Ok(true)
    );
    assert!(owner.completion.is_none() && gate.reserved.is_none());
    assert_eq!(submits(&gate), 1);
}

/// 23.12., the start at 11:4x: activated at 25.6 s, configured from 36.7 s,
/// no packet at all, the helper gave up at 48.7 s. Three more runs followed
/// on the same session, the modem closed it at 194.5 s, and nothing after it.
#[test]
fn a_session_without_any_packet_is_closed_and_opened_again() {
    for by_modem in [false, true] {
        let (mut owner, mut launch, mut gate) = setup(Some(74));
        gate.pdn = true;
        gate.receipts = true;
        gate.verdict = Some(Outcome::Confirmed);
        let missing = closed(None);
        for (tick, obs, step) in [
            (0, missing.clone(), Step::Submitted),
            (1, missing.clone(), Step::Finished(Outcome::Confirmed)),
            (2, missing, Step::Submitted),
            (3, observe(false), Step::Finished(Outcome::Confirmed)),
            (4, observe(false), Step::Submitted),
            (5, observe(false), Step::Finished(Outcome::Rejected)),
        ] {
            let at = 25 * S + tick * POLL_NS;
            assert_eq!(owner.turn(at, Some(obs), &launch, &mut gate), Ok(step));
        }
        let end = 49 * S;
        assert_eq!(owner.renew(end, Some(&observe(false)), &launch), Renew::Dead);
        // The modem is busy: asked again. A card out of reach is left alone.
        let mut away = observe(false);
        away.ps = 1;
        assert_eq!(owner.renew(end + 1, Some(&away), &launch), Renew::Waiting);
        assert_eq!(
            owner.renew(end + S, Some(&observe(false)), &launch),
            Renew::Dead
        );
        if !by_modem {
            owner.close_sent();
        }
        let lost = closed(Some(1));
        let again = end + 2 * S;
        exits(&mut launch, Some(0));
        // At once, although the first command is less than 60 s ago.
        for (tick, obs, step) in [
            (0, lost.clone(), Step::Submitted),
            (1, lost.clone(), Step::Finished(Outcome::Confirmed)),
            (2, lost, Step::Submitted),
            (3, observe(false), Step::Finished(Outcome::Confirmed)),
            (4, observe(false), Step::Submitted),
            (5, observe(true), Step::Finished(Outcome::Confirmed)),
            (6, observe(true), Step::Ready),
        ] {
            let at = again + tick * POLL_NS;
            assert_eq!(
                owner.turn(at, Some(obs), &launch, &mut gate),
                Ok(step),
                "{tick}"
            );
        }
        assert!(owner.completion.is_none());
    }
}

#[test]
fn a_second_silent_session_waits_before_the_next_one() {
    let (mut owner, launch, mut gate) = setup(Some(74));
    gate.pdn = true;
    gate.receipts = true;
    gate.verdict = Some(Outcome::Confirmed);
    let mut opened = Vec::new();
    let mut losses = 0;
    let mut state = 0;
    for tick in 1..4000 {
        let at = tick * S;
        // 0 nothing or closed, 1 active without an address.
        let obs = match (state, losses) {
            (0, 0) => closed(None),
            (0, n) => closed(Some(n)),
            _ => observe(false),
        };
        match owner.turn(at, Some(obs.clone()), &launch, &mut gate) {
            Ok(Step::Submitted) if owner.last_action == Some(Action::Define) => opened.push(tick),
            Ok(Step::Submitted) if owner.last_action == Some(Action::Activate) => state = 1,
            _ => (),
        }
        if owner.renew(at, Some(&obs), &launch) == Renew::Dead {
            owner.close_sent();
            losses += 1;
            state = 0;
        }
    }
    let gaps: Vec<_> = opened.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(gaps[0] < 15, "{gaps:?}");
    assert!(gaps[1] >= 120 && gaps.windows(2).all(|w| w[1] >= w[0]), "{gaps:?}");
    assert!(opened.len() <= 7, "{opened:?}");
}
