use a22x_mm_scheduler::{
    launch::{Completion, Launch, Options, Root, Secondary},
    *,
};

fn at(ms: u64) -> Clock {
    Clock {
        boot_ns: ms * 1_000_000,
        monotonic_ns: ms * 1_000_000,
    }
}

fn options() -> Options<'static> {
    Options {
        automatic: true,
        profile: true,
        per_sim: true,
        data: true,
        radio_events: true,
        ..Options::default()
    }
}

#[test]
fn explicit_source_precedes_local_and_automatic_fallback() {
    for (selected, expected) in [
        (Some("v1"), Secondary::V1),
        (Some("v2"), Secondary::V2),
        (Some("card"), Secondary::Card),
        (Some("unknown"), Secondary::Absent),
        (Some(""), Secondary::Absent),
        (None, Secondary::Settings),
    ] {
        let setup = Options {
            read_only: selected,
            local: true,
            local_selected: true,
            reads: Some("1"),
            ..options()
        }
        .resolve();
        assert_eq!(setup.secondary, expected);
        assert!(setup.ignored_data && setup.ignored_per_sim);
        assert!(!setup.config.secondary_profile && !setup.config.secondary_data && !setup.per_sim);
    }
    for (local, selected, reads, expected) in [
        (false, false, Some("0"), Secondary::Absent),
        (false, false, Some(""), Secondary::Automatic),
        (true, false, None, Secondary::Absent),
        (true, true, Some("0"), Secondary::Local),
        (true, true, Some("1"), Secondary::Settings),
        (false, false, None, Secondary::Automatic),
    ] {
        let setup = Options {
            local,
            local_selected: selected,
            reads,
            ..options()
        }
        .resolve();
        assert_eq!(setup.secondary, expected);
        let allowed = expected == Secondary::Automatic;
        assert_eq!(setup.config.secondary_data, allowed);
        assert_eq!(setup.config.secondary_profile, allowed);
        assert_eq!(setup.per_sim, allowed);
    }
    for cs_multi in [false, true] {
        for ims_multi in [false, true] {
            assert_eq!(
                Options {
                    cs_multi,
                    ims_multi,
                    ..options()
                }
                .resolve()
                .call_management(),
                cs_multi || ims_multi
            );
        }
    }
}

fn grant() -> Launch {
    let (mut owner, order) = Launch::begin(options());
    assert_eq!(order, CLAIM_ORDER);
    assert_eq!(owner.name_acquired(42), Err(Error::WrongState));
    assert!(matches!(owner.acquired(0), Err(Error::InvalidArgs)));
    assert_eq!(
        owner.acquired(42).unwrap().collect::<Vec<_>>(),
        [
            Root::ModemManager,
            Root::CallAudio,
            Root::Authority,
            Root::ObjectManager
        ]
    );
    assert!(matches!(owner.acquired(43), Err(Error::WrongState)));
    assert_eq!(owner.name_acquired(43), Err(Error::Stale));
    assert_eq!(owner.name_acquired(42), Ok(Start::SampleBlock));
    assert_eq!(owner.name_acquired(42), Err(Error::WrongState));
    owner
}

#[test]
fn grant_is_single_use_and_timers_start_only_after_the_read() {
    for wwan in [Some(false), Some(true), None] {
        let mut owner = grant();
        let startup = Startup {
            epoch: 42,
            config: options().resolve().config,
        };
        let mut steps = startup.order(wwan).peekable();
        let mut ms = 1;
        while let Some(action) = steps.next() {
            assert!(matches!(owner.running(42), Err(Error::WrongState)));
            let receipt = match action {
                Start::SampleBlock => Completion::Blocked(true),
                Start::ReadWwan => {
                    ms = 3_001;
                    Completion::Wwan(wwan)
                }
                Start::EventReader => Completion::Reader { timer_armed: false },
                _ => Completion::Done,
            };
            assert_eq!(
                owner.complete(43, action, receipt, at(ms)),
                Err(Error::Stale)
            );
            assert_eq!(
                owner.complete(42, action, receipt, at(ms)).unwrap(),
                steps.peek().copied()
            );
            assert_eq!(
                owner.complete(42, action, receipt, at(ms)),
                Err(Error::Stale)
            );
        }
        assert!(owner.blocked());
        assert_eq!(
            owner.paired_off_ns(),
            (wwan == Some(false)).then_some(at(3001).monotonic_ns)
        );
        assert!(matches!(owner.running(43), Err(Error::Stale)));
        let core = owner.running(42).unwrap();
        assert_eq!(core.deadline_ns(at(ms)).unwrap(), Some(at(3_251).boot_ns));
        assert_eq!(
            core.turn(at(3_200), Input::default()).unwrap(),
            Plan::default()
        );
        let next = core.turn(at(5_001), Input::default()).unwrap();
        assert_eq!(
            next.timers().collect::<Vec<_>>(),
            [Timer::General, Timer::Initial, Timer::Sms]
        );
        let stop = owner.finish(Exit::NameLost { bus_open: true }).unwrap();
        assert_eq!(stop.code, 1);
        assert_eq!(
            stop.order().collect::<Vec<_>>(),
            [
                Cleanup::CancelPrepare,
                Cleanup::StopRadioEvents,
                Cleanup::ShutdownIms,
                Cleanup::ReleaseName
            ]
        );
        assert!(owner.running(42).is_err());
        assert!(owner.finish(Exit::Terminate).is_none());
    }
}

#[test]
fn conflict_partial_start_and_reader_failure_do_not_restart() {
    for (open, code) in [(true, 73), (false, 1)] {
        let (mut owner, _) = Launch::begin(options());
        assert_eq!(owner.acquired(17).unwrap().count(), 4);
        let stop = owner.finish(Exit::NameLost { bus_open: open }).unwrap();
        assert_eq!(stop.code, code);
        assert_eq!(
            stop.order().collect::<Vec<_>>(),
            [
                Cleanup::CancelPrepare,
                Cleanup::ShutdownIms,
                Cleanup::ReleaseName
            ]
        );
        assert!(owner.name_acquired(17).is_err());
    }
    let startup = Startup {
        epoch: 42,
        config: options().resolve().config,
    };
    let order = startup.order(Some(false)).collect::<Vec<_>>();
    for (index, failed) in order.iter().enumerate() {
        let mut owner = grant();
        for action in &order[..index] {
            let receipt = match action {
                Start::SampleBlock => Completion::Blocked(true),
                Start::ReadWwan => Completion::Wwan(Some(false)),
                Start::EventReader => Completion::Reader { timer_armed: true },
                _ => Completion::Done,
            };
            owner.complete(42, *action, receipt, at(50)).unwrap();
        }
        let stop = owner.finish(Exit::StartupFailed).unwrap();
        assert_eq!(stop.code, 1);
        assert_eq!(
            stop.order().any(|e| e == Cleanup::StopRadioEvents),
            order[..index].contains(&Start::EventReader)
        );
        assert!(owner
            .complete(42, *failed, Completion::Done, at(100))
            .is_err());
        assert!(owner.finish(Exit::Terminate).is_none());
    }
    let mut owner = grant();
    assert_eq!(
        owner.complete(42, Start::SampleBlock, Completion::Done, at(0)),
        Err(Error::Protocol)
    );
    assert!(owner
        .complete(42, Start::SampleBlock, Completion::Blocked(true), at(0))
        .is_err());
    assert_eq!(owner.finish(Exit::Terminate).unwrap().code, 1);
    assert_eq!(
        grant()
            .finish(Exit::NameLost { bus_open: true })
            .unwrap()
            .code,
        1
    );
}

#[test]
fn rejected_local_selection_keeps_diagnostics_and_does_not_activate_automatic() {
    use launch::Init::*;
    let setup = Options {
        local: true,
        local_selected: false,
        cs_multi: true,
        ..options()
    }
    .resolve();
    assert_eq!(setup.secondary, Secondary::Absent);
    assert_eq!(
        setup.initialization().collect::<Vec<_>>(),
        [
            Select(Secondary::Local),
            IgnoreData,
            IgnorePerSim,
            OwnerLoop,
            CallManagement(true),
            ClearDialogs,
            Mms
        ]
    );
    let (mut owner, _) = Launch::begin(Options {
        local: true,
        ..options()
    });
    assert_eq!(
        owner.acquired(1).unwrap().collect::<Vec<_>>(),
        [Root::ModemManager, Root::CallAudio, Root::ObjectManager]
    );
    let end = owner.finish(Exit::NameLost { bus_open: true }).unwrap();
    assert!(end.request_quit);
    assert_eq!(
        end.order().collect::<Vec<_>>(),
        [Cleanup::ShutdownIms, Cleanup::ReleaseName]
    );
}
