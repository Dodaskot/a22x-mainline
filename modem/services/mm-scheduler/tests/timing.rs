use a22x_mm_scheduler::*;
use std::time::Duration;

const MS: u64 = 1_000_000;

fn at(ms: u64) -> Clock {
    Clock {
        boot_ns: ms * MS,
        monotonic_ns: ms * MS,
    }
}

fn watched() -> Scheduler {
    let mut scheduler = Scheduler::default();
    scheduler
        .start_owned(
            1,
            at(0),
            Config {
                radio_events: true,
                ..Config::default()
            },
        )
        .unwrap();
    scheduler.activity(at(0), Activity::default()).unwrap();
    scheduler
}

#[test]
fn no_work_until_ownership_and_no_reclaim_after_exit() {
    let mut scheduler = Scheduler::default();
    assert_eq!(scheduler.wait(at(1)), Ok(None));
    assert_eq!(
        scheduler.turn(at(1), Input::default()),
        Err(Error::WrongState)
    );
    assert_eq!(
        scheduler.start_owned(0, at(1), Config::default()),
        Err(Error::InvalidArgs)
    );
    let startup = scheduler
        .start_owned(65538, at(1), Config::default())
        .unwrap();
    assert_eq!(startup.legacy_seed(), 1 << 15);
    assert_eq!(
        scheduler.start_owned(65539, at(2), Config::default()),
        Err(Error::WrongState)
    );
    assert_eq!(
        scheduler.network(2, NetworkEvent::Wwan(Some(true))),
        Err(Error::Stale)
    );
    assert_eq!(
        scheduler
            .shutdown(Exit::NameLost { bus_open: true })
            .unwrap()
            .code,
        1
    );
    assert_eq!(scheduler.shutdown(Exit::Terminate), None);
    assert_eq!(scheduler.wait(at(2)), Ok(None));
    assert_eq!(
        scheduler.start_owned(65540, at(2), Config::default()),
        Err(Error::WrongState)
    );
    assert_eq!(
        scheduler.schedule(Scope::Shared, Engine::Source, 2, 10),
        Err(Error::WrongState)
    );
    assert_eq!(
        scheduler.activity(at(2), Activity::default()),
        Err(Error::WrongState)
    );
}

#[test]
fn idle_watch_only_wakes_for_required_timers() {
    let mut scheduler = watched();
    let mut cursor = at(0);
    let mut count = [0; 5];
    loop {
        let next = scheduler.deadline_ns(cursor).unwrap().unwrap();
        assert!(next > cursor.boot_ns);
        if next > 60_000 * MS {
            break;
        }
        cursor = at(next / MS);
        let plan = scheduler
            .turn(
                cursor,
                Input {
                    present: true,
                    ..Input::default()
                },
            )
            .unwrap();
        count[0] += 1;
        count[1] += usize::from(plan.initial);
        count[2] += usize::from(plan.general);
        count[3] += usize::from(plan.radio);
        count[4] += usize::from(plan.sms);
        assert!(plan.progress_before);
        assert_eq!(
            scheduler.turn(cursor, Input::default()).unwrap(),
            Plan::default()
        );
    }
    assert_eq!(count, [61, 1, 30, 0, 60]);
    assert_eq!(scheduler.wait(cursor), Ok(Some(Duration::from_secs(1))));
    println!("virtual 60s idle turns/initial/general/radio/sms {count:?}");
}

#[test]
fn fast_poll_uses_final_presence_and_general_cannot_restart_it() {
    let mut scheduler = watched();
    assert_eq!(scheduler.finish_initial(false), Err(Error::WrongState));
    let first = scheduler
        .turn(
            at(250),
            Input {
                present: true,
                ..Input::default()
            },
        )
        .unwrap();
    assert!(first.initial);
    scheduler.finish_initial(false).unwrap();
    assert_eq!(scheduler.deadline_ns(at(250)), Ok(Some(500 * MS)));
    let second = scheduler.turn(at(500), Input::default()).unwrap();
    assert!(second.initial);
    scheduler.finish_initial(true).unwrap();
    assert_eq!(scheduler.finish_initial(false), Err(Error::WrongState));
    assert_eq!(scheduler.deadline_ns(at(500)), Ok(Some(1000 * MS)));
    let general = scheduler.turn(at(2000), Input::default()).unwrap();
    assert!(general.general && !general.initial);
    assert_eq!(scheduler.finish_initial(false), Err(Error::WrongState));
    assert_eq!(scheduler.deadline_ns(at(2000)), Ok(Some(3000 * MS)));
}

#[test]
fn pending_and_writer_progress_have_independent_limits_during_discovery() {
    let mut scheduler = watched();
    let pending = Activity {
        pending: true,
        ..Activity::default()
    };
    let busy = Activity {
        pending: true,
        inbox_busy: true,
        ..Activity::default()
    };
    scheduler.activity(at(0), pending).unwrap();
    for tick in 1..12 {
        scheduler.activity(at(tick), pending).unwrap();
        assert_eq!(
            scheduler.turn(at(tick), Input::default()).unwrap(),
            Plan::default()
        );
        assert_eq!(scheduler.deadline_ns(at(tick)), Ok(Some(12 * MS)));
    }
    assert!(
        scheduler
            .turn(at(12), Input::default())
            .unwrap()
            .progress_before
    );
    scheduler.activity(at(13), busy).unwrap();
    assert_eq!(scheduler.deadline_ns(at(13)), Ok(Some(19 * MS)));
    for tick in 14..19 {
        scheduler.activity(at(tick), busy).unwrap();
    }
    assert!(
        scheduler
            .turn(at(19), Input::default())
            .unwrap()
            .progress_before
    );
    assert_eq!(scheduler.deadline_ns(at(19)), Ok(Some(25 * MS)));
    scheduler.activity(at(20), pending).unwrap();
    assert_eq!(scheduler.deadline_ns(at(20)), Ok(Some(25 * MS)));
    assert!(
        scheduler
            .turn(at(25), Input::default())
            .unwrap()
            .progress_before
    );
    assert_eq!(scheduler.deadline_ns(at(25)), Ok(Some(37 * MS)));
    scheduler.activity(at(26), Activity::default()).unwrap();
    assert_eq!(scheduler.deadline_ns(at(26)), Ok(Some(250 * MS)));
}

#[test]
fn existing_request_order_and_native_source_deadline() {
    let mut scheduler = Scheduler::default();
    scheduler
        .start_owned(
            1,
            at(0),
            Config {
                native_source: true,
                radio_events: true,
                ..Config::default()
            },
        )
        .unwrap();
    scheduler.activity(at(0), Activity::default()).unwrap();
    assert_eq!(scheduler.deadline_ns(at(0)), Ok(Some(150 * MS)));
    for tick in 1..100 {
        assert_eq!(
            scheduler.turn(at(tick), Input::default()).unwrap(),
            Plan::default()
        );
    }
    let request = scheduler
        .turn(
            at(100),
            Input {
                sensitive: true,
                mutating: true,
                ..Input::default()
            },
        )
        .unwrap();
    assert!(request.verify_before && request.refresh_before && !request.confirm_profile);
    assert!(request.progress_before && request.progress_after);
    assert_eq!(scheduler.deadline_ns(at(100)), Ok(Some(250 * MS)));
    let timer = scheduler
        .turn(
            at(250),
            Input {
                present: true,
                ..Input::default()
            },
        )
        .unwrap();
    assert!(!timer.verify_before && timer.confirm_profile && timer.refresh_before);
    assert!(timer.initial && timer.progress_before && !timer.progress_after && !timer.radio);
    assert_eq!(scheduler.deadline_ns(at(250)), Ok(Some(400 * MS)));
    let wake = scheduler.turn(at(400), Input::default()).unwrap();
    assert!(wake.refresh_before && wake.progress_before && !wake.poll);
}

#[test]
fn radio_watch_fallback_and_readiness_do_not_move_unrelated_deadlines() {
    let mut scheduler = watched();
    let ready = scheduler
        .turn(
            at(1),
            Input {
                radio_ready: true,
                ..Input::default()
            },
        )
        .unwrap();
    assert!(ready.radio && ready.progress_before && !ready.timed_radio);
    assert_eq!(scheduler.deadline_ns(at(1)), Ok(Some(250 * MS)));
    let fallback = Activity {
        radio_timer: true,
        ..Activity::default()
    };
    scheduler.activity(at(5), fallback).unwrap();
    scheduler.activity(at(90), fallback).unwrap();
    assert_eq!(scheduler.deadline_ns(at(90)), Ok(Some(155 * MS)));
    assert!(
        scheduler
            .turn(at(155), Input::default())
            .unwrap()
            .timed_radio
    );
    scheduler.activity(at(160), Activity::default()).unwrap();
    assert_eq!(scheduler.deadline_ns(at(160)), Ok(Some(250 * MS)));
    let mut legacy = Scheduler::default();
    legacy.start_owned(1, at(0), Config::default()).unwrap();
    legacy.activity(at(5), Activity::default()).unwrap();
    assert_eq!(legacy.deadline_ns(at(5)), Ok(Some(150 * MS)));
}

#[test]
fn resume_expires_boot_alarms_once_and_keeps_monotonic_timers() {
    let mut scheduler = watched();
    scheduler
        .schedule(Scope::Shared, Engine::Audio, 3, 200 * MS)
        .unwrap();
    let slept = Clock {
        boot_ns: 60_020 * MS,
        monotonic_ns: 20 * MS,
    };
    assert_eq!(scheduler.deadline_ns(slept), Ok(Some(slept.boot_ns)));
    let plan = scheduler.turn(slept, Input::default()).unwrap();
    assert!(plan.resumed && plan.refresh_before && plan.progress_before && plan.radio);
    assert!(!plan.poll && !plan.sms);
    assert_eq!(plan.due.len(), 1);
    assert_eq!(
        scheduler.turn(slept, Input::default()).unwrap(),
        Plan::default()
    );
    assert_eq!(scheduler.wait(slept), Ok(Some(Duration::from_millis(230))));
    let wake = scheduler
        .turn(
            slept,
            Input {
                resumed: true,
                ..Input::default()
            },
        )
        .unwrap();
    assert!(wake.resumed && wake.due.is_empty());
}

#[test]
fn elapsed_intervals_coalesce_and_wait_has_a_positive_floor() {
    let mut scheduler = Scheduler::default();
    scheduler.start_owned(1, at(0), Config::default()).unwrap();
    assert_eq!(
        scheduler.wait(at(70_000)),
        Ok(Some(Duration::from_millis(1)))
    );
    let late = scheduler.turn(at(70_000), Input::default()).unwrap();
    assert_eq!(
        late.timers().collect::<Vec<_>>(),
        [Timer::General, Timer::Initial, Timer::Radio, Timer::Sms]
    );
    assert_eq!(
        scheduler.turn(at(70_000), Input::default()).unwrap(),
        Plan::default()
    );
    assert_eq!(
        scheduler.wait(at(70_000)),
        Ok(Some(Duration::from_millis(150)))
    );
    scheduler
        .schedule(Scope::Shared, Engine::Inbox, 9, 70_000 * MS + 7)
        .unwrap();
    assert_eq!(
        scheduler.wait(at(70_000)),
        Ok(Some(Duration::from_millis(1)))
    );
}

#[test]
fn failed_clocks_do_not_consume_or_postpone_deadlines() {
    let mut scheduler = watched();
    scheduler
        .schedule(Scope::Shared, Engine::Source, 7, 30 * MS)
        .unwrap();
    assert_eq!(
        scheduler.turn(at(9), Input::default()).unwrap(),
        Plan::default()
    );
    assert_eq!(scheduler.turn(at(8), Input::default()), Err(Error::Stale));
    let bad = Clock {
        boot_ns: 40 * MS,
        monotonic_ns: 41 * MS,
    };
    assert_eq!(
        scheduler.turn(bad, Input::default()),
        Err(Error::InvalidArgs)
    );
    let end = Clock {
        boot_ns: u64::MAX,
        monotonic_ns: u64::MAX,
    };
    assert_eq!(scheduler.turn(end, Input::default()), Err(Error::TooMany));
    assert_eq!(
        scheduler.activity(end, Activity::default()),
        Err(Error::TooMany)
    );
    let still_due = scheduler.turn(at(30), Input::default()).unwrap();
    assert_eq!(still_due.due.len(), 1);
    assert!(still_due.confirm_profile && still_due.refresh_before && still_due.progress_before);
}
