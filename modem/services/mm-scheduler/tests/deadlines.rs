use a22x_mm_scheduler::*;

const A: Binding = Binding {
    slot: Slot::One,
    generation: 4,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 5,
};
const NEXT: Binding = Binding {
    slot: Slot::One,
    generation: 5,
};

fn now(ns: u64) -> Clock {
    Clock {
        boot_ns: ns,
        monotonic_ns: ns,
    }
}

fn running() -> Scheduler {
    let mut scheduler = Scheduler::default();
    scheduler
        .start_owned(
            12,
            now(0),
            Config {
                secondary: true,
                ..Config::default()
            },
        )
        .unwrap();
    scheduler.bind(A).unwrap();
    scheduler.bind(B).unwrap();
    scheduler
}

#[test]
fn due_by_deadline_then_arm_order_across_both_slots() {
    let mut scheduler = running();
    scheduler.schedule(B, Engine::Sms, 1, 200).unwrap();
    scheduler.schedule(A, Engine::Sms, 1, 100).unwrap();
    scheduler.schedule(B, Engine::Voice, 1, 100).unwrap();
    scheduler
        .schedule(Scope::Shared, Engine::Mms, 1, 100)
        .unwrap();
    assert_eq!(scheduler.deadline_ns(now(0)), Ok(Some(100)));
    assert!(scheduler
        .turn(now(99), Input::default())
        .unwrap()
        .due
        .is_empty());
    let plan = scheduler.turn(now(100), Input::default()).unwrap();
    assert!(plan.progress_before);
    assert_eq!(
        plan.due
            .iter()
            .map(|a| (a.scope, a.engine))
            .collect::<Vec<_>>(),
        [
            (A.into(), Engine::Sms),
            (B.into(), Engine::Voice),
            (Scope::Shared, Engine::Mms)
        ]
    );
    assert_eq!(scheduler.deadline_ns(now(100)), Ok(Some(200)));
    let second = scheduler.turn(now(200), Input::default()).unwrap();
    assert_eq!(second.due.len(), 1);
    assert_eq!(second.due[0].scope, Scope::Line(B));
    assert_eq!(second.due[0].engine, Engine::Sms);
    assert_eq!(scheduler.deadline_ns(now(200)), Ok(Some(RADIO_NS)));
}

#[test]
fn stale_alarm_cannot_cross_hotplug_or_name_loss() {
    let mut scheduler = running();
    scheduler.schedule(A, Engine::Voice, 17, 1).unwrap();
    scheduler.schedule(A, Engine::Inbox, 23, 2).unwrap();
    scheduler.schedule(B, Engine::Voice, 17, 1).unwrap();
    scheduler.schedule(B, Engine::Inbox, 23, 2).unwrap();
    let plan = scheduler.turn(now(1), Input::default()).unwrap();
    assert!(plan.due.iter().all(|alarm| scheduler.current(alarm)));
    scheduler.bind(NEXT).unwrap();
    assert!(!scheduler.current(&plan.due[0]));
    assert!(scheduler.current(&plan.due[1]));
    assert_eq!(scheduler.binding(Slot::One), Some(NEXT));
    assert_eq!(scheduler.bind(A), Err(Error::Stale));
    assert_eq!(scheduler.interrupt(A), Err(Error::Stale));
    assert_eq!(
        scheduler.schedule(A, Engine::Voice, 19, 2),
        Err(Error::Stale)
    );
    scheduler.schedule(NEXT, Engine::Voice, 1, 2).unwrap();
    let next = scheduler.turn(now(2), Input::default()).unwrap();
    assert_eq!(
        next.due.iter().map(|a| a.scope).collect::<Vec<_>>(),
        [B.into(), NEXT.into()]
    );
    scheduler.interrupt(NEXT).unwrap();
    assert_eq!(scheduler.binding(Slot::One), None);
    assert_eq!(scheduler.bind(NEXT), Err(Error::Stale));
    assert!(scheduler.current(&next.due[0]));
    assert!(!scheduler.current(&next.due[1]));
    scheduler
        .shutdown(Exit::NameLost { bus_open: true })
        .unwrap();
    assert!(!scheduler.current(&next.due[0]));
    assert_eq!(scheduler.binding(Slot::Two), None);
}

#[test]
fn replacement_is_explicit_and_never_arms_a_consumed_token_again() {
    let mut scheduler = running();
    assert_eq!(scheduler.schedule(A, Engine::Ussd, 0, 0), Err(Error::Stale));
    scheduler.schedule(A, Engine::Ussd, 3, 300).unwrap();
    scheduler.schedule(B, Engine::Ussd, 3, 300).unwrap();
    scheduler.schedule(A, Engine::Ussd, 3, 300).unwrap();
    assert_eq!(
        scheduler.schedule(A, Engine::Ussd, 3, 301),
        Err(Error::Stale)
    );
    assert_eq!(scheduler.schedule(A, Engine::Ussd, 2, 1), Err(Error::Stale));
    let due = scheduler.turn(now(300), Input::default()).unwrap().due;
    assert_eq!(due.len(), 2);
    assert_eq!(due[0].scope, Scope::Line(A));
    assert_eq!(
        scheduler.schedule(A, Engine::Ussd, 3, 300),
        Err(Error::Stale)
    );
    assert_eq!(scheduler.cancel(A, Engine::Ussd, 3), Err(Error::Stale));
    for _ in 0..100 {
        assert_eq!(
            scheduler.turn(now(300), Input::default()).unwrap(),
            Plan::default()
        );
    }
    scheduler.schedule(A, Engine::Ussd, 4, 1010).unwrap();
    assert!(!scheduler.current(&due[0]));
    scheduler.schedule(A, Engine::Ussd, 5, 800).unwrap();
    assert_eq!(scheduler.cancel(A, Engine::Ussd, 4), Err(Error::Stale));
    scheduler.cancel(A, Engine::Ussd, 5).unwrap();
    assert_eq!(
        scheduler.schedule(A, Engine::Ussd, 5, 800),
        Err(Error::Stale)
    );
    assert!(scheduler
        .turn(now(1020), Input::default())
        .unwrap()
        .due
        .is_empty());
}

#[test]
fn fixed_scope_capacity_replaces_only_the_same_engine() {
    let mut scheduler = running();
    let engines = [
        Engine::Source,
        Engine::Radio,
        Engine::Voice,
        Engine::Ussd,
        Engine::Sms,
        Engine::Inbox,
        Engine::Audio,
        Engine::Ims,
        Engine::CellBroadcast,
        Engine::Mms,
        Engine::Bearer,
        Engine::Network,
        Engine::Profile,
    ];
    let scopes = [Scope::Shared, A.into(), B.into()];
    for token in 1..=64 {
        for engine in engines {
            for scope in scopes {
                scheduler
                    .schedule(scope, engine, token, 1000 + token)
                    .unwrap();
            }
        }
    }
    assert_eq!(scheduler.deadline_ns(now(1)), Ok(Some(1064)));
    let plan = scheduler.turn(now(1064), Input::default()).unwrap();
    assert!(plan.refresh_before && plan.progress_before);
    assert_eq!(plan.due.len(), 39);
    for (i, alarm) in plan.due.iter().enumerate() {
        assert_eq!(alarm.scope, scopes[i % 3]);
        assert_eq!(alarm.engine, engines[i / 3]);
        assert_eq!(alarm.token, 64);
    }
    assert_eq!(
        scheduler.turn(now(1064), Input::default()).unwrap(),
        Plan::default()
    );
}

#[test]
fn binding_is_idempotent_but_interruption_is_terminal_for_its_generation() {
    let mut scheduler = running();
    scheduler.schedule(A, Engine::Audio, u64::MAX, 1).unwrap();
    scheduler.schedule(B, Engine::Audio, u64::MAX, 1).unwrap();
    scheduler.bind(B).unwrap();
    scheduler.interrupt(A).unwrap();
    assert_eq!(scheduler.interrupt(A), Err(Error::Stale));
    assert_eq!(scheduler.bind(A), Err(Error::Stale));
    assert_eq!(
        scheduler.bind(Binding {
            slot: Slot::One,
            generation: 0
        }),
        Err(Error::Stale)
    );
    assert_eq!(
        scheduler.schedule(B, Engine::Audio, 1, 1),
        Err(Error::Stale)
    );
    let plan = scheduler.turn(now(3), Input::default()).unwrap();
    assert_eq!(plan.due.len(), 1);
    assert_eq!(plan.due[0].scope, Scope::Line(B));
    assert_eq!(plan.due[0].token, u64::MAX);
}
