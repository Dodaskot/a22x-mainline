mod common;
use a22x_ims_control::{fallback::*, *};
use common::*;
use service::EventKind as Event;

#[test]
fn reserve_validate_and_issue_exactly_once_per_key() {
    let mut c = Control::new(ONE).unwrap();
    assert!(matches!(
        Control::new(Binding {
            generation: 0,
            ..ONE
        }),
        Err(Error::InvalidArgs)
    ));
    assert!(matches!(
        c.accept(0, plan(TWO, 1, cp::idle())),
        Err(Error::Stale)
    ));
    let mut malformed = plan(ONE, 1, cp::activity(true));
    malformed.operation = None;
    assert!(matches!(c.accept(0, malformed), Err(Error::Stale)));
    let step = reserve(&mut c, 5, plan(ONE, 1, cp::activity(true)));
    assert_eq!(c.deadline_ns(), Some(5_000_000_005));
    assert!(matches!(c.authorize(step, 4, 0, 0), Err(Error::Stale)));
    assert!(matches!(
        c.authorize(Step { step: 1, ..step }, 5, 0, 0),
        Err(Error::Stale)
    ));
    assert!(matches!(
        c.submitted(step, 5, Outcome::Confirmed),
        Err(Error::WrongState)
    ));
    let submit = c.authorize(step, 5, 0, 11).unwrap();
    assert_eq!(submit.intent.binding, ONE);
    assert!(matches!(
        c.authorize(step, 5, 0, 11),
        Err(Error::WrongState)
    ));
    assert!(matches!(
        c.submitted(step, 6, Outcome::Confirmed),
        Ok(Input::Cp(cp::Event::Sent { before_seq: 11, .. }))
    ));
    assert!(matches!(
        c.submitted(step, 7, Outcome::Confirmed),
        Err(Error::WrongState)
    ));
    assert!(matches!(
        c.accept(
            7,
            receipt(step, cp::Command::Activity, cp::Verdict::Accepted)
        ),
        Err(Error::Protocol)
    ));
    let line = ack(&submit.intent, 12, true);
    assert!(
        matches!(c.record(step,8,&line),Ok(Input::Cp(cp::Event::Record{token,..})) if token==step.token())
    );
    assert!(matches!(
        c.accept(8, receipt(step, cp::Command::Media, cp::Verdict::Accepted)),
        Err(Error::Protocol)
    ));
    assert!(matches!(
        c.accept(
            8,
            receipt(step, cp::Command::Activity, cp::Verdict::Accepted)
        ),
        Ok(Effect::Receipt(_))
    ));
    assert!(c.drained());
    assert!(matches!(
        c.accept(
            8,
            receipt(step, cp::Command::Activity, cp::Verdict::Accepted)
        ),
        Err(Error::Stale)
    ));
    assert!(matches!(
        c.accept(8, plan(ONE, 1, cp::activity(true))),
        Err(Error::Stale)
    ));
}

#[test]
fn rejected_reservation_requires_no_submission_and_cannot_turn_into_acceptance() {
    let mut c = Control::new(ONE).unwrap();
    let step = reserve(&mut c, 0, plan(ONE, 1, cp::activity(false)));
    assert!(matches!(
        c.submitted(step, 0, Outcome::Rejected),
        Ok(Input::Cp(cp::Event::SendFailed(_)))
    ));
    assert!(matches!(c.authorize(step, 0, 0, 0), Err(Error::WrongState)));
    assert!(matches!(
        c.accept(
            0,
            receipt(step, cp::Command::Activity, cp::Verdict::Accepted)
        ),
        Err(Error::Protocol)
    ));
    assert!(matches!(
        c.accept(
            0,
            receipt(step, cp::Command::Activity, cp::Verdict::SendFailed)
        ),
        Ok(Effect::Receipt(_))
    ));
    assert!(c.drained());
}

#[test]
fn unknown_dispatch_is_retired_and_never_automatically_restarted() {
    for mode in 0..3 {
        let mut c = Control::new(TWO).unwrap();
        let step = reserve(&mut c, 0, plan(TWO, 1, cp::activity(true)));
        let _issued = c.authorize(step, 0, 0, 9).unwrap();
        if mode == 0 {
            assert!(matches!(
                c.submitted(step, 7, Outcome::Unknown),
                Ok(Input::Cp(cp::Event::SendUnknown(_)))
            ));
            let declined = dispatch::Failure {
                key: step.key,
                source: dispatch::Source::Control,
                error: Error::Timeout,
                uncertain: true,
            };
            assert!(matches!(
                c.accept(8, action(TWO, Output::Declined(declined))),
                Ok(Effect::Forward(_))
            ));
        } else {
            if mode == 1 {
                let _ = c.submitted(step, 10, Outcome::Confirmed).unwrap();
                assert_eq!(c.timer(1_500_000_010), Ok(Some(Timer::Pump(TWO))));
            } else {
                assert_eq!(c.timer(5_000_000_000), Ok(Some(Timer::Pump(TWO))));
            }
            assert_eq!(c.deadline_ns(), None);
            c.interrupt(TWO).unwrap();
        }
        assert_eq!(c.uncertain(), Some(step));
        assert_eq!(
            c.reconcile(Step { step: 2, ..step }, Outcome::Rejected),
            Err(Error::Stale)
        );
        assert_eq!(c.reconcile(step, Outcome::Unknown), Err(Error::InvalidArgs));
        assert!(!c.drained());
        c.reconcile(step, Outcome::Confirmed).unwrap();
        assert!(c.drained());
        assert_eq!(c.reconcile(step, Outcome::Confirmed), Err(Error::Stale));
        assert!(matches!(
            c.accept(6_000_000_000, plan(TWO, 2, cp::idle())),
            Err(Error::WrongState)
        ));
    }
}

#[test]
fn status_and_quick_poll_timers_have_one_owner() {
    let mut c = Control::new(ONE).unwrap();
    let step = reserve(&mut c, 0, plan(ONE, 1, cp::idle()));
    let _issued = c.authorize(step, 0, 0, 0).unwrap();
    let _ = c.submitted(step, 1, Outcome::Confirmed).unwrap();
    assert_eq!(c.timer(50_000_000), Ok(None));
    assert!(matches!(
        c.accept(
            50_000_000,
            receipt(step, cp::Command::Status, cp::Verdict::Queued)
        ),
        Err(Error::Protocol)
    ));
    assert_eq!(c.timer(50_000_001), Ok(Some(Timer::Pump(ONE))));
    assert_eq!(c.timer(50_000_001), Ok(None));
    assert!(matches!(
        c.accept(
            50_000_001,
            receipt(step, cp::Command::Status, cp::Verdict::Queued)
        ),
        Ok(Effect::Receipt(_))
    ));
    let step = reserve(&mut c, 60_000_000, plan(ONE, 2, incoming(ONE)));
    let _issued = c.authorize(step, 60_000_000, 0, 123).unwrap();
    let _ = c.submitted(step, 60_000_000, Outcome::Confirmed).unwrap();
    for poll in 0..24 {
        let due = c.deadline_ns().unwrap();
        assert_eq!(
            c.timer(due),
            Ok(Some(Timer::Read {
                step,
                after_seq: 123
            }))
        );
        let delay = if poll < 16 {
            1_000_000
        } else if poll < 22 {
            4_000_000
        } else {
            20_000_000
        };
        assert_eq!(c.deadline_ns(), Some(due + delay));
        assert_eq!(c.timer(due), Ok(None));
    }
    assert!(matches!(
        c.record(step, 1_560_000_000, ""),
        Err(Error::Timeout)
    ));
    assert_eq!(c.timer(1_560_000_000), Ok(Some(Timer::Pump(ONE))));
}

#[test]
fn lease_release_and_normal_exit_allow_trailing_control() {
    let mut c = Control::new(TWO).unwrap();
    let lease = |kind| {
        action(
            TWO,
            Output::Lease {
                binding: TWO,
                lease: kind,
            },
        )
    };
    c.observe(&lease(client::Lease::Radio)).unwrap();
    assert_eq!(c.lease(), Some(client::Lease::Radio));
    c.observe(&lease(client::Lease::Exchange)).unwrap();
    c.observe(&lease(client::Lease::Release)).unwrap();
    assert_eq!(c.lease(), None);
    c.observe(&public(
        TWO,
        NoticeKind::Withdraw(Event::Exited {
            planned: true,
            code: Some(0),
            signal: None,
        }),
    ))
    .unwrap();
    let step = reserve(
        &mut c,
        0,
        plan(
            TWO,
            9,
            cp::ims_state(cp::Registration::ApplicationStop { stopped: false }, 0).unwrap(),
        ),
    );
    let issued = c.authorize(step, 0, 0, 0).unwrap();
    let _ = c.submitted(step, 0, Outcome::Confirmed).unwrap();
    let _ = c.record(step, 1, &ack(&issued.intent, 1, true)).unwrap();
    let Effect::Receipt(r) = c
        .accept(
            1,
            receipt(step, cp::Command::Registration, cp::Verdict::Accepted),
        )
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(
        r.registration,
        Some((Registration::Release, cp::Verdict::Accepted))
    );
    assert!(!c.registered());
    c.observe(&lease(client::Lease::Radio)).unwrap();
    c.interrupt(TWO).unwrap();
    assert_eq!(c.take_release(), Some(client::Lease::Release));
    assert_eq!(c.take_release(), None);
    assert!(c.drained());
}

#[test]
fn candidate_requires_a_real_offer_and_identical_owner_dial_and_object() {
    let mut c = Control::new(TWO).unwrap();
    let candidate = candidate(TWO, 31, client::Fallback::IncomingCollision);
    let offer = || voice(TWO, 31, client::CallEvent::Fallback(candidate.reason));
    let route = route(candidate);
    assert!(matches!(c.fallback(candidate, route), Err(Error::Stale)));
    let mut forged = offer();
    forged.serial = Some(32);
    assert_eq!(c.observe(&forged), Err(Error::Stale));
    c.observe(&offer()).unwrap();
    assert!(matches!(
        c.fallback(
            Candidate {
                binding: ONE,
                ..candidate
            },
            route
        ),
        Err(Error::Stale)
    ));
    assert!(matches!(
        c.fallback(
            Candidate {
                reason: client::Fallback::NotRegistered,
                ..candidate
            },
            route
        ),
        Err(Error::Stale)
    ));
    let Decision::Allow(permit) = c.fallback(candidate, route).unwrap() else {
        panic!()
    };
    assert_eq!(permit.into_candidate(), candidate);
    c.observe(&offer()).unwrap();
    assert!(matches!(c.fallback(candidate, route), Err(Error::Stale)));
    for changed in [
        Route {
            id: object(TWO, 9),
            ..route
        },
        Route {
            binding: ONE,
            ..route
        },
        Route {
            serial: 32,
            ..route
        },
        Route {
            authorized: false,
            ..route
        },
        Route {
            uncertain: true,
            ..route
        },
        Route {
            stopping: true,
            ..route
        },
        Route {
            before_invite: false,
            ..route
        },
    ] {
        let mut c = Control::new(TWO).unwrap();
        c.observe(&offer()).unwrap();
        assert!(matches!(
            c.fallback(candidate, changed),
            Ok(Decision::Deny(_))
        ));
        assert!(matches!(c.fallback(candidate, route), Err(Error::Stale)));
    }
}

#[test]
fn prior_progress_hangup_or_uncertain_cp_cannot_become_a_second_call() {
    for event in [
        client::CallEvent::Progress,
        client::CallEvent::Ringing,
        client::CallEvent::Active,
        client::CallEvent::Ended("local".into()),
    ] {
        let mut c = Control::new(ONE).unwrap();
        let candidate = candidate(ONE, 1, client::Fallback::NotRegistered);
        c.observe(&voice(ONE, 1, event)).unwrap();
        c.observe(&voice(
            ONE,
            1,
            client::CallEvent::Fallback(candidate.reason),
        ))
        .unwrap();
        assert!(matches!(
            c.fallback(candidate, route(candidate)),
            Err(Error::Stale)
        ));
    }
    let mut c = Control::new(ONE).unwrap();
    let candidate = candidate(ONE, 2, client::Fallback::NotRegistered);
    let step = reserve(&mut c, 0, plan(ONE, 1, cp::activity(false)));
    let _issued = c.authorize(step, 0, 0, 0).unwrap();
    let _ = c.submitted(step, 0, Outcome::Unknown).unwrap();
    c.observe(&voice(
        ONE,
        2,
        client::CallEvent::Fallback(candidate.reason),
    ))
    .unwrap();
    assert!(matches!(
        c.fallback(candidate, route(candidate)),
        Ok(Decision::Deny(Refusal::Uncertain))
    ));
}

#[test]
fn issue_refreshes_wall_time_after_the_preceding_ack() {
    let mut c = Control::new(ONE).unwrap();
    let mut state = cp::State::new(ONE);
    let request = cp::ims_state(cp::Registration::SetRegistered(false), 0).unwrap();
    let first = state.prepare(ONE, 9, 0, request).unwrap();
    let step = reserve(&mut c, 0, action(ONE, Output::Cp(first)));
    let issued = c.authorize(step, 1, 21, 0).unwrap();
    let Input::Cp(sent) = c.submitted(step, 2, Outcome::Confirmed).unwrap() else {
        panic!()
    };
    assert!(matches!(
        state.observe(ONE, 2, sent),
        Ok(cp::Update::Pending)
    ));
    let line = ack(&issued.intent, 1, true);
    let Input::Cp(record) = c.record(step, 3, &line).unwrap() else {
        panic!()
    };
    let cp::Update::Next(second) = state.observe(ONE, 3, record).unwrap() else {
        panic!()
    };
    let stamp = reserve(&mut c, 3, action(ONE, Output::Cp(second)));
    assert!(matches!(
        c.authorize(stamp, 4, 1 << 48, 1),
        Err(Error::InvalidArgs)
    ));
    let issued = c.authorize(stamp, 5, 0x060504030201, 1).unwrap();
    assert_eq!(issued.intent.command, cp::Command::Timestamp);
    assert_eq!(issued.intent.data, [2, 1, 2, 3, 4, 5, 6, 0, 0, 0]);
    assert!(matches!(
        c.authorize(stamp, 5, 0, 1),
        Err(Error::WrongState)
    ));
}

#[test]
fn reservation_interrupted_before_issue_still_matches_service_decline() {
    let mut c = Control::new(ONE).unwrap();
    let step = reserve(&mut c, 0, plan(ONE, 1, cp::activity(false)));
    c.interrupt(ONE).unwrap();
    assert_eq!(c.uncertain(), None);
    assert!(matches!(c.authorize(step, 1, 10, 0), Err(Error::Stale)));
    // Driver::Submit had already reached the service owner. The service
    // conservatively fences this key until it learns no write ever started.
    let declined = dispatch::Failure {
        key: step.key,
        source: dispatch::Source::Control,
        error: Error::Aborted,
        uncertain: true,
    };
    assert!(matches!(
        c.accept(1, action(ONE, Output::Declined(declined))),
        Ok(Effect::Forward(_))
    ));
    assert_eq!(c.uncertain(), Some(step));
    c.reconcile(step, Outcome::Rejected).unwrap();
    assert!(c.drained());
}

/// A channel which runs already is stopped first, in the same plan.
#[test]
fn every_step_of_a_restarted_channel_passes() {
    let mut c = Control::new(ONE).unwrap();
    let mut state = cp::State::new(ONE);
    let mut seq = 10;
    for (serial, count) in [(1, 7), (2, 12)] {
        let mut intent = state.prepare(ONE, serial, 0, started(ONE)).unwrap();
        let mut steps = 0;
        let report = loop {
            let step = reserve(&mut c, 0, action(ONE, Output::Cp(intent)));
            let issued = c.authorize(step, 0, 0, seq).unwrap().intent;
            let Ok(Input::Cp(sent)) = c.submitted(step, 0, Outcome::Confirmed) else {
                panic!()
            };
            assert!(matches!(
                state.observe(ONE, 0, sent),
                Ok(cp::Update::Pending)
            ));
            seq += 1;
            steps += 1;
            let line = ack(&issued, seq, true);
            let Ok(Input::Cp(answer)) = c.record(step, 0, &line) else {
                panic!()
            };
            match state.observe(ONE, 0, answer).unwrap() {
                cp::Update::Next(next) => intent = next,
                cp::Update::Complete(report) => break report,
                cp::Update::Pending => panic!(),
            }
        };
        assert!(report.all_ok());
        assert_eq!(steps, count);
        let key = Key {
            binding: ONE,
            serial,
        };
        let done = action(ONE, Output::ControlReceipt { key, report });
        assert!(matches!(c.accept(0, done), Ok(Effect::Receipt(_))));
        assert!(c.drained());
    }
}
