// SPDX-License-Identifier: GPL-2.0-or-later
//! The real plan and controller with a synthetic modem and MM work queue.
use super::*;
use a22x_data_service::Operation;
use a22x_telephony::subscription::{Line, LineState, Selection};

fn claimed(modem: &mut Modem) -> (Controller, Backend, Operation) {
    let last = modem.capture(Policy::Apply);
    let scope = last.snapshot.scope;
    let mut core = Backend::new(std::num::NonZeroU32::MIN);
    for owner in scope.cards {
        core.update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
    }
    let mut controller = Controller::default();
    let (policy, deadline) = controller.candidate(&last.snapshot, modem.now).unwrap();
    assert!(policy == Policy::Apply);
    controller.applied = Some((scope.boot, scope.lane.switches));
    controller.inspect = Some(Inspect {
        plan: Plan::spawn(deadline).unwrap(),
        deadline,
        writes: 0,
        direct: false,
        last,
        policy,
        reading: None,
    });
    let op = Operation {
        binding: scope.cards[modem.target as usize],
        serial: 7,
    };
    (controller, core, op)
}

#[test]
fn a_changed_passive_view_can_only_suspend_the_final_nr_readback() {
    use a22x_data_files::Error;
    for selected in Slot::ALL {
        let (_, _, op) = claimed(&mut Modem::new(selected, [11, 11]));
        let gap = Schedule::Quiet.with_data(1, Some(Error::Changed), false);
        assert_eq!(gap, Schedule::SampleGap);
        for schedule in [
            Schedule::Quiet,
            Schedule::Busy,
            Schedule::Connect(op.binding),
        ] {
            assert_eq!(schedule.with_data(0, None, false), schedule);
            assert_eq!(schedule.with_data(1, None, false), Schedule::Busy);
            assert_eq!(
                schedule.with_data(2, Some(Error::Changed), false),
                Schedule::Busy
            );
            assert_eq!(
                schedule.with_data(1, Some(Error::Changed), true),
                Schedule::Busy
            );
            if schedule != Schedule::Quiet {
                assert_eq!(
                    schedule.with_data(1, Some(Error::Changed), false),
                    Schedule::Busy
                );
            }
            for why in [
                Error::OwnerLost,
                Error::Stale,
                Error::Uncertain,
                Error::Io,
                Error::Clock,
                Error::Node,
                Error::Root,
                Error::Protocol,
                Error::TooLarge,
                Error::InvalidIntent,
                Error::ReadOnly,
            ] {
                assert_eq!(schedule.with_data(1, Some(why), false), Schedule::Busy);
            }
        }
        let work = Work::new(None);
        for direct in [true, false] {
            for bad in 0..=4 {
                let mut initial = [11; 2];
                if !direct {
                    initial[1 - selected as usize] = 75;
                }
                let mut modem = Modem::new(selected, initial);
                let (mut owner, mut core, _) = claimed(&mut modem);
                let last = if direct { 3 } else { 6 };
                let deadline = owner.inspect.as_ref().unwrap().deadline;
                let mut suspended = false;
                loop {
                    let pending = owner.inspect.as_mut().unwrap();
                    if pending.writes == last && !suspended {
                        assert_eq!(modem.sent.last(), Some(&(selected, Action::AllowNr)));
                        match bad {
                            1 => modem.now = deadline,
                            2 => pending.reading = Some(Waiting::Sample(modem.now)),
                            3 => {
                                let mut line = core.line(selected);
                                line.owner.generation += 1;
                                core.update_line(line).unwrap();
                            }
                            4 => pending.policy = Policy::Settle,
                            _ => (),
                        }
                        assert!(owner.interrupted(gap, &work, &core, modem.now));
                        assert_eq!(modem.sent.len(), usize::from(last));
                        if bad != 0 {
                            assert!(owner.idle());
                            break;
                        }
                        let held = owner.inspect.as_ref().unwrap();
                        assert_eq!(held.deadline, deadline);
                        assert_eq!(held.writes, last);
                        modem.now += 20_000_000;
                        assert!(!owner.interrupted(Schedule::Quiet, &work, &core, modem.now));
                        suspended = true;
                        continue;
                    }
                    match pending.request() {
                        None => std::thread::yield_now(),
                        Some(Request::Read(until)) => {
                            let cut = modem.capture(Policy::Apply);
                            assert!(modem.now < until.min(deadline));
                            assert!(pending.last.same_owner(&cut));
                            assert!(pending.plan.sample(cut.snapshot.clone()));
                            pending.last = cut;
                        }
                        Some(Request::Send(intent, _)) => {
                            assert!(pending.last.accepts(
                                &intent,
                                pending.writes,
                                pending.policy,
                                pending.direct
                            ));
                            if suspended {
                                assert_eq!(intent.action, Action::Get);
                            }
                            pending.direct |=
                                pending.writes == 2 && intent.action == Action::AllowNr;
                            modem.command(&intent);
                            assert!(pending.plan.submitted());
                            pending.writes += 1;
                        }
                        Some(Request::End(report)) => {
                            assert!(suspended);
                            let cut = modem.capture(Policy::Apply);
                            let proof = owner
                                .inspect
                                .take()
                                .unwrap()
                                .finish(report.unwrap(), cut)
                                .unwrap();
                            assert_eq!(proof.values[selected as usize], (30, 0));
                            assert_eq!(modem.sent.len(), usize::from(last + 2));
                            break;
                        }
                    }
                }
            }
        }
        let (mut before, core, _) = claimed(&mut Modem::new(selected, [11, 11]));
        assert!(before.interrupted(gap, &work, &core, 2000));
        assert!(before.idle());
    }
}

#[test]
fn connect_before_first_get_keeps_the_same_claim_in_both_directions() {
    for slot in Slot::ALL {
        let i = slot as usize;
        let mut initial = [75; 2];
        initial[i] = 11;
        for reads in 0..=2 {
            let mut modem = Modem::new(slot, initial);
            modem.workers = [Some((3, 5)), Some((7, 9))];
            let (mut owner, core, op) = claimed(&mut modem);
            let work = Work::new(None);
            let busy = Schedule::observe(true, [op.serial].into_iter(), Some(op), &[], || Some(op));
            let original = owner.inspect.as_mut().unwrap();
            let deadline = original.deadline;
            // Interrupt before either initial observation or with the
            // first GET pending, always before any handoff.
            for _ in 0..reads {
                loop {
                    match original.request() {
                        None => std::thread::yield_now(),
                        Some(Request::Read(_)) => {
                            let next = modem.capture(Policy::Apply);
                            assert!(original.plan.sample(next.snapshot.clone()));
                            original.last = next;
                            break;
                        }
                        _ => panic!("unexpected handoff during the initial observations"),
                    }
                }
            }
            for _ in 0..12 {
                modem.now += 50_000_000;
                assert!(owner.interrupted(busy, &work, &core, modem.now));
                assert!(modem.sent.is_empty());
                if owner.idle() {
                    let later = modem.capture(Policy::Apply);
                    let (policy, _) = owner.candidate(&later.snapshot, modem.now).unwrap();
                    assert!(policy == Policy::Read);
                    assert_eq!(drive(&mut modem, policy).unwrap().1, 2);
                    assert_eq!(modem.modes, initial);
                    panic!(
                        "lost Apply before first GET; only two reads left the old pair unchanged"
                    );
                }
            }
            assert!(!owner.interrupted(Schedule::Quiet, &work, &core, modem.now));
            let mut pending = owner.inspect.take().unwrap();
            assert_eq!(pending.deadline, deadline);
            assert!(pending.policy == Policy::Apply && pending.writes == 0);
            loop {
                match pending.request() {
                    None => std::thread::yield_now(),
                    Some(Request::Read(until)) => {
                        let next = modem.capture(Policy::Apply);
                        assert!(pending.last.same_owner(&next) && modem.now < until.min(deadline));
                        assert!(pending.plan.sample(next.snapshot.clone()));
                        pending.last = next;
                    }
                    Some(Request::Send(intent, until)) => {
                        assert!(pending.last.accepts(
                            &intent,
                            pending.writes,
                            pending.policy,
                            false
                        ));
                        assert!(pending.last.exact(&modem.capture(Policy::Apply)));
                        assert!(modem.now < until.min(deadline));
                        modem.command(&intent);
                        assert!(pending.plan.submitted());
                        pending.writes += 1;
                    }
                    Some(Request::End(report)) => {
                        let cut = modem.capture(Policy::Apply);
                        assert!(pending.finish(report.unwrap(), cut).is_some());
                        break;
                    }
                }
            }
            assert_eq!(
                modem.sent,
                (1..=8).map(|n| step(slot, n).unwrap()).collect::<Vec<_>>()
            );
            assert_eq!((modem.modes[i], modem.modes[1 - i]), (75, 11));
            let later = modem.capture(Policy::Apply);
            assert!(owner.candidate(&later.snapshot, modem.now).unwrap().0 == Policy::Read);
        }
    }
}

// A profile observation can change between the plan's sample and
// the next turn. No mode command may be handed to the journal while
// an IMS receipt is still pending, even with no foreground MM request.
#[test]
fn ims_turn_before_each_handoff_leaves_the_original_plan_untouched() {
    use crate::{
        engine::{ims_journal::Journal, ims_owner::Queue},
        transport::Attempt,
    };

    for selected in Slot::ALL {
        let mut initial = [75; 2];
        initial[selected as usize] = 11;
        let mut modem = Modem::new(selected, initial);
        modem.workers = [Some((3, 5)), Some((7, 9))];
        let (mut owner, core, op) = claimed(&mut modem);
        let mut work = Work::new(None);
        let queue = Queue::default();
        let mut journal = Journal::default();
        let deadline = owner.inspect.as_ref().unwrap().deadline;
        loop {
            let pending = owner.inspect.as_mut().unwrap();
            match pending.request() {
                None => std::thread::yield_now(),
                Some(Request::Read(until)) => {
                    let cut = modem.capture(Policy::Apply);
                    assert!(pending.last.same_owner(&cut) && modem.now < until.min(deadline));
                    assert!(pending.plan.sample(cut.snapshot.clone()));
                    pending.last = cut;
                }
                Some(Request::Send(intent, until)) => {
                    let writes = pending.writes;
                    let serial = 100 + u64::from(writes);
                    let marker = Attempt::fixture(serial, op.binding, serial, 0);
                    journal.bind(serial, marker).unwrap();
                    work.profile_ims_owner(&queue, &journal);
                    assert!(!work.profile_resting(&core));
                    for _ in 0..2 {
                        modem.now += 20_000_000;
                        assert!(owner.interrupted(Schedule::Quiet, &work, &core, modem.now));
                        assert_eq!(owner.inspect.as_ref().unwrap().writes, writes);
                        assert_eq!(modem.sent.len(), usize::from(writes));
                    }
                    journal.cancel_unissued(serial, marker).unwrap();
                    work.profile_ims_owner(&queue, &journal);
                    assert!(!owner.interrupted(Schedule::Quiet, &work, &core, modem.now));
                    let pending = owner.inspect.as_mut().unwrap();
                    assert_eq!(pending.deadline, deadline);
                    assert!(pending.last.accepts(&intent, writes, pending.policy, false));
                    assert!(pending.last.exact(&modem.capture(Policy::Apply)));
                    assert!(modem.now < until.min(deadline));
                    modem.command(&intent);
                    assert!(pending.plan.submitted());
                    pending.writes += 1;
                }
                Some(Request::End(report)) => {
                    let cut = modem.capture(Policy::Apply);
                    assert!(owner
                        .inspect
                        .take()
                        .unwrap()
                        .finish(report.unwrap(), cut)
                        .is_some());
                    break;
                }
            }
        }
        assert_eq!(
            modem.sent,
            (1..=8)
                .map(|n| step(selected, n).unwrap())
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn ims_wait_can_neither_extend_a_deadline_nor_follow_a_replaced_line() {
    use crate::{
        engine::{ims_journal::Journal, ims_owner::Queue},
        transport::Attempt,
    };

    for selected in Slot::ALL {
        for case in 0..5 {
            let mut modem = Modem::new(selected, [11, 11]);
            let (mut owner, mut core, op) = claimed(&mut modem);
            let mut work = Work::new(None);
            let mut journal = Journal::default();
            let marker = Attempt::fixture(1, op.binding, 1, 0);
            journal.bind(1, marker).unwrap();
            work.profile_ims_owner(&Queue::default(), &journal);
            let pending = owner.inspect.as_mut().unwrap();
            match case {
                0 => modem.now = pending.deadline,
                1 => pending.reading = Some(Waiting::Sample(modem.now)),
                2 => pending.policy = Policy::Settle,
                _ => {
                    let mut line = core.line(Slot::ALL[case - 3]);
                    line.owner.generation += 1;
                    core.update_line(line).unwrap();
                }
            }
            assert!(owner.interrupted(Schedule::Quiet, &work, &core, modem.now));
            assert!(owner.idle());
            assert!(modem.sent.is_empty());
        }
    }
}

#[test]
fn passive_confirmation_allows_foreground_work_but_not_a_long_rest() {
    let mut modem = Modem::new(Slot::One, [11; 2]);
    modem.workers = REGISTERED;
    let mut owner = Controller::default();
    assert!(owner.idle() && owner.resting());
    assert!(owner
        .after_activation(modem.capture(Policy::Apply), true)
        .is_none());
    assert!(owner.idle());
    assert!(!owner.resting());
    // At the normal 150 ms pace the next sample is still fresh.
    let wait = owner.wait(Duration::from_secs(10));
    assert_eq!(wait, Duration::from_nanos(PROBE_INTERVAL));
    modem.now += PROBE_INTERVAL;
    assert!(owner
        .after_activation(modem.capture(Policy::Apply), true)
        .is_some());
    assert!(owner.resting());
    assert!(owner
        .after_activation(modem.capture(Policy::Apply), true)
        .is_none());
    owner.invalidate();
    assert!(owner.resting());
}

#[test]
fn background_sim_queries_yield_only_to_an_admitted_mode_plan() {
    for slot in Slot::ALL {
        let mut modem = Modem::new(slot, [11; 2]);
        let (mut owner, core, _) = claimed(&mut modem);
        assert!(owner.reading_or_changing());
        let no_call = Work::new(None);
        assert!(!owner.interrupted(Schedule::Quiet, &no_call, &core, modem.now));
        assert!(owner.reading_or_changing());
        // A genuine foreground conflict must still end the plan.
        assert!(owner.interrupted(Schedule::Busy, &no_call, &core, modem.now));
        assert!(!owner.reading_or_changing());
        assert!(owner
            .after_activation(modem.capture(Policy::Read), true)
            .is_none());
        assert!(!owner.resting() && !owner.reading_or_changing());
        assert!(modem.sent.is_empty());
    }
}

#[test]
fn cold_data_needs_a_quiet_window_before_the_first_automatic_claim() {
    for slot in Slot::ALL {
        let mut modem = Modem::new(slot, [11; 2]);
        let mut owner = Controller::default();
        let first = modem.capture(Policy::Apply);
        let start = first.snapshot.scope.now_ns;
        assert!(owner.after_activation(first, true).is_none());
        for elapsed in [PROBE_INTERVAL, 3 * PROBE_INTERVAL, FRESH_NS / 2 - 1] {
            modem.now = start + elapsed - 10;
            assert!(owner
                .after_activation(modem.capture(Policy::Apply), true)
                .is_none());
            assert!(owner.applied.is_none() && owner.spent.is_none() && owner.idle());
        }
        // IMS can be disabled or absent. Never require registration to
        // recover a line which actually needs a different radio mode.
        modem.now = start + FRESH_NS / 2 - 10;
        assert!(owner
            .after_activation(modem.capture(Policy::Apply), true)
            .is_some());
        assert!(modem.sent.is_empty());
    }
}

#[test]
fn early_ims_or_bearer_changes_cannot_inherit_the_first_cold_sample() {
    for slot in Slot::ALL {
        let mut modem = Modem::new(slot, [11; 2]);
        let mut owner = Controller::default();
        assert!(owner
            .after_activation(modem.capture(Policy::Apply), true)
            .is_none());
        modem.now += FRESH_NS / 2;
        let mut replaced = modem.capture(Policy::Apply);
        replaced.primary_event += 1;
        assert!(owner.after_activation(replaced, true).is_none());
        modem.workers[0] = REGISTERED[0];
        assert!(owner
            .after_activation(modem.capture(Policy::Apply), true)
            .is_none());
        assert!(owner
            .after_activation(modem.capture(Policy::Apply), true)
            .is_some());
        assert!(modem.sent.is_empty());
    }
}

#[test]
fn a_ready_pdn_before_connect_cannot_spend_an_automatic_mode_claim() {
    for slot in Slot::ALL {
        let mut modem = Modem::new(slot, [75, 11]);
        modem.workers = REGISTERED;
        let mut owner = Controller::default();
        let mut startup = modem.capture(Policy::Apply);
        startup.snapshot.scope.lane.switches = 0;
        assert!(owner.after_activation(startup, false).is_some());
        for connected in [false, false, true, false, true] {
            let cut = modem.capture(Policy::Apply);
            assert!(owner.after_activation(cut, connected).is_none());
            assert!(owner.applied.is_none() && owner.spent.is_none() && owner.idle());
        }
        let cut = modem.capture(Policy::Apply);
        assert!(owner.after_activation(cut, true).is_some());
        assert!(owner.activated.is_none());
        assert!(modem.sent.is_empty());
    }
}

#[test]
fn cold_initial_lane_can_start_without_connect_but_not_in_the_first_ims_gap() {
    let mut modem = Modem::new(Slot::One, [11; 2]);
    let mut owner = Controller::default();
    for ready in [false, true] {
        let mut cut = modem.capture(Policy::Apply);
        cut.snapshot.scope.lane.switches = 0;
        assert_eq!(owner.after_activation(cut, false).is_some(), ready);
        modem.now += FRESH_NS / 2;
    }
}

#[test]
fn activation_probes_are_bound_to_the_exact_session_and_workers() {
    for slot in Slot::ALL {
        for case in 0..10 {
            let mut modem = Modem::new(slot, [75, 11]);
            modem.workers = REGISTERED;
            let mut owner = Controller::default();
            let first = modem.capture(Policy::Apply);
            assert!(owner.after_activation(first, true).is_none());
            let mut next = modem.capture(Policy::Apply);
            match case {
                0 => next.workers[0] = None,
                1 => next.workers[1] = None,
                2 => next.primary_event += 1,
                3 => next.snapshot.scope.lane.switches += 1,
                4 => next.snapshot.scope.cards[slot as usize].generation += 1,
                5 => next.snapshot.scope.now_ns += FRESH_NS,
                6 => next.snapshot.scope.now_ns -= 10,
                7 => next.snapshot.raw[0].push(b' '),
                8 => next.snapshot.raw[1].push(b' '),
                _ => owner.invalidate(),
            }
            assert!(owner.after_activation(next, true).is_none(), "case {case}");
            assert!(owner.applied.is_none() && owner.spent.is_none());
        }
    }
}

#[test]
fn only_the_exact_pending_connect_may_delay_a_turn() {
    let (_, _, op) = claimed(&mut Modem::new(Slot::Two, [75, 11]));
    let sample = |clear, serials: &[u64], activation| {
        Schedule::observe(clear, serials.iter().copied(), activation, &[], || {
            activation
        })
    };
    assert_eq!(sample(true, &[], None), Schedule::Quiet);
    assert_eq!(sample(true, &[7], Some(op)), Schedule::Connect(op.binding));
    for state in [
        sample(false, &[], None),
        sample(false, &[7], Some(op)),
        sample(true, &[7, 8], Some(op)),
        sample(true, &[8], Some(op)),
        sample(true, &[7], None),
    ] {
        assert_eq!(state, Schedule::Busy);
    }
}

#[test]
fn connect_cannot_hide_calls_messages_owner_changes_or_used_plans() {
    for slot in Slot::ALL {
        for case in 0..12 {
            let mut modem = Modem::new(Slot::Two, [75, 11]);
            let (mut controller, mut core, op) = claimed(&mut modem);
            let mut schedule = Schedule::Connect(op.binding);
            let mut work = Work::new(None);
            let owner = core.line(slot).owner;
            let pending = controller.inspect.as_mut().unwrap();
            match case {
                0 => {
                    core.create_call(Selection::Explicit(slot), "00".into())
                        .unwrap();
                }
                1 => {
                    let id = core
                        .draft_sms(owner, "00".into(), "x".into(), Default::default())
                        .unwrap();
                    work.sms.prepare(&mut core, owner, 1, 1, id).unwrap();
                }
                2 => {
                    let mut line = core.line(slot);
                    line.owner.generation += 1;
                    core.update_line(line).unwrap();
                }
                3 => schedule = Schedule::Connect(core.line(Slot::One).owner),
                4 => schedule = Schedule::Busy,
                5 => pending.writes = 1,
                6 => pending.writes = 2,
                7 => pending.policy = Policy::Read,
                8 => pending.policy = Policy::Settle,
                9 => modem.now = pending.deadline,
                10 => pending.reading = Some(Waiting::Sample(modem.now)),
                _ => {
                    let mut replaced = op.binding;
                    replaced.generation += 1;
                    schedule = Schedule::Connect(replaced);
                }
            }
            assert!(controller.interrupted(schedule, &work, &core, modem.now));
            assert!(controller.idle(), "unexpectedly retained case {case}");
            assert!(modem.sent.is_empty());
        }
    }
}

#[test]
fn connect_reply_waiting_for_publish_keeps_only_the_matching_success() {
    use crate::api::{Completion, Response};
    let (mut owner, core, op) = claimed(&mut Modem::new(Slot::Two, [75, 11]));
    let work = Work::new(None);
    let sample = |before, completed: &[Completion], live| {
        Schedule::observe(true, [op.serial].into_iter(), before, completed, || live)
    };
    let mut reply = Completion {
        owner: op.binding,
        serial: op.serial,
        result: Ok(Response::Empty),
    };
    let done = std::slice::from_ref(&reply);
    let ready = sample(Some(op), done, None);
    assert_eq!(ready, Schedule::Connect(op.binding));
    assert!(owner.interrupted(ready, &work, &core, 2000));
    assert!(!owner.idle());
    assert_eq!(sample(None, done, None), Schedule::Busy);
    assert_eq!(sample(Some(op), &[], None), Schedule::Busy);
    assert_eq!(sample(Some(op), done, Some(op)), Schedule::Busy);
    reply.serial += 1;
    assert_eq!(
        sample(Some(op), std::slice::from_ref(&reply), None),
        Schedule::Busy
    );
    reply.serial = op.serial;
    reply.owner.generation += 1;
    assert_eq!(
        sample(Some(op), std::slice::from_ref(&reply), None),
        Schedule::Busy
    );
    reply.owner = op.binding;
    reply.result = Err(a22x_telephony::Error::Aborted);
    assert_eq!(sample(Some(op), &[reply], None), Schedule::Busy);
}

// No transport or bus. Drive the real plan to its next single-use request.
fn next_handoff(pending: &mut Inspect, modem: &mut Modem) -> Option<(Submit, u64)> {
    loop {
        match pending.request() {
            None => std::thread::yield_now(),
            Some(Request::Read(until)) => {
                let cut = modem.capture(pending.policy);
                assert!(pending.last.same_owner(&cut) && modem.now < until.min(pending.deadline));
                assert!(pending.plan.sample(cut.snapshot.clone()));
                pending.last = cut;
            }
            Some(Request::Send(intent, until)) => return Some((intent, until)),
            Some(Request::End(report)) => {
                assert!(report.unwrap().stop == Stop::Complete);
                return None;
            }
        }
    }
}

fn handoff(pending: &mut Inspect, modem: &mut Modem, intent: Submit) {
    pending.direct |= pending.writes == 2 && intent.action == Action::AllowNr;
    modem.command(&intent);
    assert!(pending.plan.submitted());
    pending.writes += 1;
}

fn through_raise(slot: Slot, direct: bool) -> (Inspect, Modem) {
    let mut initial = [11; 2];
    if !direct {
        initial[1 - slot as usize] = 75;
    }
    let mut modem = Modem::new(slot, initial);
    let mut pending = claimed(&mut modem).0.inspect.unwrap();
    for _ in 0..if direct { 3 } else { 6 } {
        let (intent, until) = next_handoff(&mut pending, &mut modem).unwrap();
        let intent = pending
            .before_reserve(modem.now, intent, until, |_| panic!("not a final GET"))
            .unwrap()
            .unwrap();
        handoff(&mut pending, &mut modem, intent);
    }
    assert!(pending.raised());
    (pending, modem)
}

#[test]
fn only_a_temporarily_unreadable_card_can_defer_an_unsent_get() {
    use crate::source::Fault;
    for hard in [Miss::Witness, Miss::CardChanged] {
        assert_eq!(Miss::card_read(Fault::Unsettled, hard), Miss::WitnessBusy);
        for fault in [
            Fault::Source,
            Fault::Epoch,
            Fault::Malformed,
            Fault::Incoherent,
            Fault::Renewed,
        ] {
            assert_eq!(Miss::card_read(fault, hard), hard);
            assert!(!Miss::card_read(fault, hard).gap());
        }
    }
}

#[test]
fn an_unissued_final_pair_can_wait_without_another_set_or_a_new_claim() {
    for slot in Slot::ALL {
        for direct in [false, true] {
            let (mut pending, mut modem) = through_raise(slot, direct);
            let limit = pending.deadline;
            for _ in 0..2 {
                let sent = modem.sent.len();
                let (mut intent, until) = next_handoff(&mut pending, &mut modem).unwrap();
                let ids = intent.previous_ids;
                let serial = intent.serial;
                for gap in [
                    Miss::Registration,
                    Miss::Steady,
                    Miss::WitnessBusy,
                    Miss::DualBusy,
                ] {
                    assert!(
                        pending
                            .before_reserve(modem.now, intent, until, |_| Err(gap))
                            .unwrap()
                            .is_none(),
                        "must not reserve across a missing readback sample"
                    );
                    assert_eq!(modem.sent.len(), sent);
                    assert_eq!(pending.deadline, limit);
                    modem.now += 30_000_000;
                    let (held, end) = next_handoff(&mut pending, &mut modem).unwrap();
                    assert_eq!((held.serial, held.previous_ids, end), (serial, ids, until));
                    assert_eq!(usize::from(held.ordinal), sent + 1);
                    assert_eq!(held.action, Action::Get);
                    intent = held;
                }
                let once = pending
                    .before_reserve(modem.now, intent, until, |_| {
                        Ok(modem.capture(Policy::Apply))
                    })
                    .unwrap()
                    .unwrap();
                assert!(pending.reading.is_none());
                handoff(&mut pending, &mut modem, once);
            }
            assert!(next_handoff(&mut pending, &mut modem).is_none());
            assert_eq!(modem.sent.len(), if direct { 5 } else { 8 });
            assert_eq!(
                modem.sent.iter().filter(|x| x.1 == Action::AllowNr).count(),
                1
            );
            assert_eq!(modem.modes[slot as usize], 75);
            assert_eq!(modem.modes[1 - slot as usize], 11);
        }
    }
}

#[test]
fn registration_can_only_pause_the_request_across_a_verified_pair() {
    let next = DUAL
        .replacen("cs_event=0", "cs_event=4", 1)
        .replacen("events=3", "events=4", 1)
        .replacen("cs=-1", "cs=2", 1)
        .replacen("cs_act=-1", "cs_act=3", 1)
        .replacen("cs_ns=0", "cs_ns=300", 1);
    let check =
        |s: &str, watch| moving_registration(DUAL.as_bytes(), s.as_bytes(), 100, 400, watch);
    assert_eq!(check(DUAL, true), Ok(false));
    assert_eq!(check(&next, true), Ok(true));
    assert_eq!(check(&next, false), Err(Miss::DualChanged));
    for bad in [
        next.replace("epoch=2", "epoch=3"),
        next.replace("gaps=0", "gaps=1"),
        next.replace("cs_ns=300", "cs_ns=401"),
        next.replace("cs_ns=300", "cs_ns=199"),
        next.replace("card_event=3", "card_event=4"),
    ] {
        assert_eq!(check(&bad, true), Err(Miss::DualChanged));
    }
}

#[test]
fn no_pause_under_another_owner_or_with_a_different_ack() {
    let (mut pending, mut modem) = through_raise(Slot::Two, false);
    let _intent = next_handoff(&mut pending, &mut modem).unwrap();
    let work = Work::new(None);
    let previous = &mut pending.last;
    let valid = modem.capture(Policy::Apply);
    assert_eq!(previous.pin_readback(&valid, &work), Ok(()));
    for case in 0..10 {
        let mut cut = modem.capture(Policy::Apply);
        match case {
            0 => cut.snapshot.scope.cards[1].generation += 1,
            1 => cut.snapshot.scope.lane.switches += 1,
            2 => cut.snapshot.witness[0].card_event += 1,
            3 => cut.primary_event += 1,
            4 => cut.snapshot.scope.selected = Some(Slot::One),
            5 => cut.session.ipv4 = Some(std::net::Ipv4Addr::LOCALHOST),
            6 => cut.snapshot.scope.authorization = Authorization::Inspect,
            7 => cut.snapshot.raw[0].clear(),
            8 => cut.snapshot.raw[1].clear(),
            _ => cut.snapshot.scope.now_ns = 0,
        }
        assert!(previous.pin_readback(&cut, &work).is_err());
    }
    previous.workers[1] = Some((1, 2));
    assert_eq!(previous.pin_readback(&valid, &work), Err(Miss::WorkerEpoch));
}

#[test]
fn a_deferred_dual_cut_after_reserving_a_get_keeps_its_one_handoff() {
    use std::cell::Cell;
    for slot in Slot::ALL {
        for direct in [false, true] {
            for gaps in 1..=4 {
                let (mut pending, mut m) = through_raise(slot, direct);
                for _ in 0..2 {
                    let (intent, until) = next_handoff(&mut pending, &mut m).unwrap();
                    let once = pending
                        .before_reserve(m.now, intent, until, |_| Ok(m.capture(Policy::Apply)))
                        .unwrap()
                        .unwrap();
                    assert_eq!(once.action, Action::Get);
                    let before = m.sent.len();
                    let now = Cell::new(m.now);
                    let mut attempts = 0;
                    let cut = reserved_sample(
                        once.action,
                        m.now,
                        until.min(pending.deadline),
                        |again| {
                            assert_eq!(again, attempts > 0);
                            attempts += 1;
                            if attempts <= gaps {
                                return Err(Miss::DualBusy);
                            }
                            m.now = now.get();
                            Ok(m.capture(Policy::Apply))
                        },
                        || Some(now.get()),
                        |d| now.set(now.get() + d.as_nanos() as u64),
                    )
                    .unwrap();
                    assert_eq!(attempts, gaps + 1);
                    assert!(pending.last.exact(&cut));
                    assert!(m.now < until.min(pending.deadline));
                    assert_eq!(m.sent.len(), before);
                    assert_eq!(once.ordinal as usize, before + 1);
                    handoff(&mut pending, &mut m, once);
                }
                assert!(next_handoff(&mut pending, &mut m).is_none());
                assert_eq!(m.sent.len(), if direct { 5 } else { 8 });
                assert_eq!(m.sent.iter().filter(|x| x.1 == Action::AllowNr).count(), 1);
            }
        }
    }
}

#[test]
fn a_reserved_sample_has_a_bounded_window_and_no_replay_on_other_faults() {
    use a22x_telephony::Error;
    use std::cell::Cell;
    assert_eq!(Miss::dual_read(Error::InProgress), Miss::DualBusy);
    for error in [
        Error::Stale,
        Error::Aborted,
        Error::Unsupported,
        Error::Protocol,
    ] {
        assert_eq!(Miss::dual_read(error), Miss::DualRead);
    }
    for action in [Action::Get, Action::AllowNr, Action::LowerToLte] {
        for miss in [
            Miss::DualBusy,
            Miss::DualRead,
            Miss::DualChanged,
            Miss::CardChanged,
            Miss::ModeOne,
            Miss::ModeTwo,
            Miss::WorkerEpoch,
            Miss::Registration,
            Miss::Steady,
            Miss::Receipt,
            Miss::WitnessBusy,
            Miss::Scope,
            Miss::Clock,
            Miss::Preference,
            Miss::Foreground,
        ] {
            let now = Cell::new(1u64);
            let mut attempts = 0;
            let cut: Result<(), Miss> = reserved_sample(
                action,
                1,
                200_000_000,
                |_| {
                    attempts += 1;
                    Err(miss)
                },
                || Some(now.get()),
                |d| now.set(now.get() + d.as_nanos() as u64),
            );
            let waiting = action == Action::Get && miss == Miss::DualBusy;
            assert_eq!(attempts, if waiting { 5 } else { 1 });
            assert_eq!(now.get(), if waiting { 16_000_001 } else { 1 });
            assert_eq!(cut, Err(miss));
        }
    }
    for (time, until, jump, fault) in [
        (None, 50_000_000, 0, Miss::Clock),
        (Some(12), 50_000_000, 0, Miss::Clock),
        (Some(100), 1_000_100, 0, Miss::DualBusy),
        (Some(100), 50_000_000, 20_000_100, Miss::DualBusy),
        (Some(100), 2_000_000, 2_000_000, Miss::DualBusy),
        (Some(100), 50_000_000, 1, Miss::Clock),
    ] {
        let now = Cell::new(time);
        let cut: Result<(), Miss> = reserved_sample(
            Action::Get,
            100,
            until,
            |again| {
                assert!(!again);
                Err(Miss::DualBusy)
            },
            || now.get(),
            |_| now.set(Some(jump)),
        );
        assert_eq!(cut, Err(fault));
    }
}

#[test]
fn a_held_get_expires_or_is_consumed_once_even_if_the_later_reservation_fails() {
    for case in 0..9 {
        let (mut pending, mut modem) = through_raise(Slot::One, true);
        let (intent, until) = next_handoff(&mut pending, &mut modem).unwrap();
        assert!(pending
            .before_reserve(modem.now, intent, until, |_| Err(Miss::Steady))
            .unwrap()
            .is_none());
        let (intent, end) = next_handoff(&mut pending, &mut modem).unwrap();
        assert_eq!(until, end);
        let mut cut = modem.capture(Policy::Apply);
        match case {
            0 => modem.now = until,
            1 => pending.deadline = modem.now,
            2 => cut.snapshot.scope.now_ns = until,
            3 => cut.workers[0] = Some((1, 2)),
            4 => cut.snapshot.scope.cards[0].generation += 1,
            5 => cut.snapshot.raw[1].clear(),
            6 => cut.primary_event += 1,
            7 => cut.snapshot.scope.now_ns = modem.now - 1,
            _ => (),
        }
        let result = pending.before_reserve(modem.now, intent, end, |_| Ok(cut));
        if case == 8 {
            // The one Submit has left the owner. A failed reservation,
            // resample, wire attempt or missing receipt cannot produce another.
            assert!(matches!(result, Ok(Some(_))));
        } else {
            assert!(result.is_err());
        }
        assert!(pending.reading.is_none());
        assert!(pending.request().is_none());
        assert_eq!(modem.sent.len(), 3);
    }
}

#[test]
fn an_unproved_raise_or_an_unrelated_missing_sample_cannot_wait() {
    for case in 0..12 {
        let (mut pending, mut modem) = through_raise(Slot::Two, false);
        let (mut intent, until) = next_handoff(&mut pending, &mut modem).unwrap();
        let rows = &mut pending.last.rows;
        match case {
            0 => rows[1].kind = Kind::Get,
            1 => rows[1].phase = Phase::Expired,
            2 => rows[1].requested = 11,
            3 => rows[1].value = Some(0),
            4 => rows[1].faults = 1,
            5 => rows[0].value = Some(75),
            6 => rows[1].sent_ns = rows[0].received_ns,
            7 => rows[1].active_ns = rows[1].received_ns,
            8 => intent.previous_ids[1] += 1,
            9 => intent.serial += 1,
            10 => intent.ordinal += 1,
            _ => modem.now = rows[1].sent_ns + FRESH_NS + 1,
        }
        assert!(pending
            .before_reserve(modem.now, intent, until, |_| panic!("invalid proof"))
            .is_err());
        assert!(pending.reading.is_none());
    }
    for miss in [
        Miss::Witness,
        Miss::Data(data::ModeGap::Busy),
        Miss::Data(data::ModeGap::Clock),
        Miss::Data(data::ModeGap::Files(a22x_data_files::Error::Changed)),
        Miss::Data(data::ModeGap::Files(a22x_data_files::Error::Io)),
        Miss::Data(data::ModeGap::Selection),
        Miss::Data(data::ModeGap::Session),
        Miss::Data(data::ModeGap::Owner),
        Miss::Data(data::ModeGap::Lane),
        Miss::Data(data::ModeGap::Peer),
        Miss::Data(data::ModeGap::Offline),
        Miss::Data(data::ModeGap::Registration),
        Miss::Data(data::ModeGap::Fault),
        Miss::Preference,
        Miss::Foreground,
        Miss::WorkerEpoch,
        Miss::DualRead,
        Miss::CardChanged,
        Miss::Receipt,
        Miss::Clock,
        Miss::Packet,
    ] {
        let (mut pending, mut modem) = through_raise(Slot::Two, false);
        let (intent, until) = next_handoff(&mut pending, &mut modem).unwrap();
        assert!(pending
            .before_reserve(modem.now, intent, until, |_| Err(miss))
            .is_err());
        assert!(pending.reading.is_none());
    }
}

#[test]
fn an_ims_gap_still_needs_both_running_epochs() {
    use crate::engine::ims_work::Process;
    use a22x_ims_runtime::Phase;

    let mut modem = Modem::new(Slot::Two, [75, 11]);
    modem.workers = REGISTERED;
    let sample = modem.capture(Policy::Apply);
    for slot in Slot::ALL {
        let i = slot as usize;
        let (worker, registration) = sample.workers[i].unwrap();
        let process = Process {
            owner: sample.snapshot.scope.cards[i],
            worker,
            phase: Phase::Running,
            ready: true,
            registered: true,
            registration: Some(registration),
        };
        assert!(sample.same_worker(slot, Some(process)));
        assert!(!sample.same_worker(slot, None));
        for change in 0..7 {
            let mut other = process;
            match change {
                0 => other.owner.generation += 1,
                1 => other.worker += 1,
                2 => other.registration = Some(registration + 1),
                3 => other.registration = None,
                4 => other.registered = false,
                5 => other.ready = false,
                _ => other.phase = Phase::Starting,
            }
            assert!(!sample.same_worker(slot, Some(other)));
        }
    }
}

#[test]
fn a_held_readback_does_not_cross_a_call_sms_or_new_connect() {
    for case in 0..4 {
        let (mut pending, mut modem) = through_raise(Slot::One, false);
        let (intent, until) = next_handoff(&mut pending, &mut modem).unwrap();
        assert!(pending
            .before_reserve(modem.now, intent, until, |_| Err(Miss::Registration))
            .unwrap()
            .is_none());
        let (mut controller, mut core, op) = claimed(&mut Modem::new(Slot::One, [11, 75]));
        controller.inspect = Some(pending);
        let mut work = Work::new(None);
        let owner = core.line(Slot::Two).owner;
        let mut schedule = Schedule::Quiet;
        match case {
            0 => {
                core.create_call(Selection::Explicit(Slot::Two), "00".into())
                    .unwrap();
            }
            1 => {
                let id = core
                    .draft_sms(owner, "00".into(), "x".into(), Default::default())
                    .unwrap();
                work.sms.prepare(&mut core, owner, 1, 1, id).unwrap();
            }
            2 => schedule = Schedule::Connect(op.binding),
            _ => schedule = Schedule::Busy,
        }
        assert!(controller.interrupted(schedule, &work, &core, modem.now));
        assert!(controller.idle());
        assert_eq!(modem.sent.len(), 6);
    }
}
