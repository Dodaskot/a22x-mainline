use super::*;
use a22x_ims_registration::{
    dispatch::adapters::worker::{
        lifecycle::{Fault, Notice, Observer},
        registration::Action,
        session::PacketLte,
    },
    on_lte, RegisterError, RegisterInput, RegisterProgress as Progress,
};

#[derive(Default)]
struct Log {
    seen: Vec<(Binding, Notice)>,
    fault: Option<Fault>,
}
impl Observer for Log {
    fn observe(&mut self, owner: Binding, notice: Notice) -> Result<(), Fault> {
        self.seen.push((owner, notice));
        self.fault.map_or(Ok(()), Err)
    }
}
fn lte(slot: Slot) -> PacketLte {
    PacketLte::observe(
        slot,
        Some(match slot {
            Slot::One => "registered=8 act=33\n",
            Slot::Two => "status=READY ps=6 ps_act=33\n",
        }),
    )
}
fn start(slot: Slot) -> RegisterInput<'static> {
    RegisterInput::Start {
        radio: lte(slot),
        session: Some(session()),
        policy: Some(sip::VoicePolicy::default()),
    }
}

fn receipt(
    lane: &mut Lane,
    event: &Output,
    log: &mut Log,
) -> (Result<Progress, RegisterError>, Vec<Intent>) {
    let Output::Observe { binding, value } = event else {
        panic!("missing feedback")
    };
    let mut out = vec![];
    let mut result = None;
    let clock = lane.clock();
    lane.serial += 1;
    let delivery = lane.client.observe(
        *binding,
        lane.serial,
        lane.now,
        value.as_observation(),
        |frame| {
            result = Some(lane.reg.register(
                &mut lane.service,
                clock,
                RegisterInput::Receipt(event),
                log,
                &mut out,
            ));
            Ok(frame.len())
        },
    );
    assert_eq!(delivery, Ok(Delivery::Written));
    (result.unwrap(), out)
}

fn initial(slot: Slot, log: &mut Log) -> (Lane, Output) {
    let mut lane = Lane::new(slot);
    let clock = lane.clock();
    let mut intents = vec![];
    let progress = lane
        .reg
        .register(&mut lane.service, clock, start(slot), log, &mut intents)
        .unwrap();
    assert_eq!(
        progress,
        Progress::Initial(Ticket {
            owner: lane.owner,
            kind: Kind::Initial,
            serial: 1
        })
    );
    assert!(matches!(
        intents.as_slice(),
        [
            Intent::Registration(Action::ApplicationStart),
            Intent::Registration(Action::ClearRegistered),
            Intent::Registration(Action::Exchange {
                requested: 7200,
                ..
            })
        ]
    ));
    assert_eq!(
        lane.service.registration().marker().current(),
        Bound::Unknown
    );
    assert_eq!(
        log.seen,
        [(
            lane.owner,
            Notice::VoicePolicy {
                from_profile: false
            }
        )]
    );
    assert!(lane.intents(intents).is_empty());
    let offer = lane.control();
    let send = lane.prepare(&offer, 1);
    let first = lane.submit(&send);
    let send = lane.replace(&first, 1, 7, 5061);
    let submitted = lane.submit(&send);
    let grant = lane.receive(&submitted, 200, 2, 60);
    (lane, grant)
}

#[test]
fn confirmation_publishes_the_original_lifetime_after_subscribe_then_ussi() {
    for slot in Slot::ALL {
        let mut log = Log::default();
        let (mut lane, grant) = initial(slot, &mut log);
        let (progress, intents) = receipt(&mut lane, &grant, &mut log);
        assert!(matches!(
            progress,
            Ok(Progress::Confirm(Ticket {
                kind: Kind::Confirm,
                ..
            }))
        ));
        assert!(matches!(
            intents.as_slice(),
            [
                Intent::Registration(Action::Subscribe { epoch: 1 }),
                Intent::Registration(Action::Confirm { .. })
            ]
        ));
        assert_eq!(
            lane.service.registration().marker().current(),
            Bound::Until(lane.now + 60 * SECOND)
        );
        assert!(matches!(
            one(lane.intents(intents)),
            Output::InlineReceipt {
                outcome: Outcome::Confirmed,
                ..
            }
        ));
        assert_eq!(lane.ports.subscriptions, 1);
        assert!(!lane.service.registration().online());
        let verdict = lane.control();
        let (progress, intents) = receipt(&mut lane, &verdict, &mut log);
        assert_eq!(progress, Ok(Progress::Registered { epoch: 1 }));
        assert!(matches!(intents.as_slice(),[
            Intent::Line(line),Intent::Registration(Action::Registered{epoch:1})
        ] if line=="registered"));
        assert_eq!(
            log.seen.last(),
            Some(&(lane.owner, Notice::Registered { lifetime_secs: 60 }))
        );
        assert!(matches!(one(lane.intents(intents)), Output::Publish(_)));
        assert!(
            lane.dispatcher.online()
                && lane.client.registered()
                && lane.service.registration().usable()
        );
        let mut extra = vec![];
        let clock = lane.clock();
        assert_eq!(
            lane.reg.register(
                &mut lane.service,
                clock,
                RegisterInput::Receipt(&verdict),
                &mut log,
                &mut extra
            ),
            Err(RegisterError::State(Error::Stale))
        );
        assert!(extra.is_empty());
        assert_eq!(log.seen.len(), 2);
    }
}
#[test]
fn missing_session_missing_lte_and_other_lane_do_not_start() {
    for slot in Slot::ALL {
        let mut lane = Lane::new(slot);
        let clock = lane.clock();
        let mut log = Log::default();
        let mut out = vec![];
        let missing = PacketLte::observe(slot, None);
        assert_eq!(on_lte(lane.owner, missing), Ok(false));
        assert_eq!(on_lte(lane.owner, lte(slot)), Ok(true));
        for (radio, sample, expected) in [
            (missing, Some(session()), Ok(Progress::Idle)),
            (lte(slot), None, Err(RegisterError::NoSession)),
            (
                lte(if slot == Slot::One {
                    Slot::Two
                } else {
                    Slot::One
                }),
                Some(session()),
                Err(RegisterError::State(Error::Stale)),
            ),
        ] {
            let input = RegisterInput::Start {
                radio,
                session: sample,
                policy: None,
            };
            assert_eq!(
                lane.reg
                    .register(&mut lane.service, clock, input, &mut log, &mut out),
                expected
            );
        }
        assert!(out.is_empty() && log.seen.is_empty());
        assert_eq!(lane.service.registration().marker().current(), Bound::Clear);
    }
}
#[test]
fn only_idle_diagnostics_tolerate_the_three_expected_writer_errors() {
    for fault in [
        Fault::Io,
        Fault::Invalid,
        Fault::Timeout,
        Fault::Runtime,
        Fault::SessionLost,
    ] {
        let mut log = Log {
            fault: Some(fault),
            ..Log::default()
        };
        let mut lane = Lane::new(Slot::Two);
        let mut out = vec![];
        let clock = lane.clock();
        let result = lane.reg.register(
            &mut lane.service,
            clock,
            start(Slot::Two),
            &mut log,
            &mut out,
        );
        if matches!(fault, Fault::Io | Fault::Invalid | Fault::Timeout) {
            assert!(matches!(result, Ok(Progress::Initial(_))));
        } else {
            assert_eq!(result, Err(RegisterError::Observation(fault)));
            assert!(!lane.service.registration().online());
            assert!(lane.reg.stopped());
            assert!(out.is_empty());
            assert!(!out.iter().any(|e| matches!(
                e,
                Intent::Registration(Action::Exchange {
                    requested: 7200,
                    ..
                })
            )));
        }
        assert_eq!(log.seen.len(), 1);
    }
}
#[test]
fn a_primary_observer_failure_must_not_release_a_registered_line() {
    for slot in Slot::ALL {
        let mut log = Log::default();
        let (mut lane, grant) = initial(slot, &mut log);
        let (_, events) = receipt(&mut lane, &grant, &mut log);
        let _ = lane.intents(events);
        let verdict = lane.control();
        log.fault = Some(Fault::Io);
        let (result, events) = receipt(&mut lane, &verdict, &mut log);
        assert_eq!(result, Err(RegisterError::Observation(Fault::Io)));
        assert!(!lane.service.registration().online());
        assert!(!events
            .iter()
            .any(|x| matches!(x,Intent::Line(v) if v=="registered")));
        assert!(events
            .iter()
            .any(|x| matches!(x, Intent::Registration(Action::Unregistered { .. }))));
    }
}
#[test]
fn pending_prior_is_reported_once_and_missing_policy_omits_idle_notice() {
    struct Pending;
    impl Store for Pending {
        fn load(&self, _: Slot, _: u64) -> io::Result<Bound> {
            Ok(Bound::Unknown)
        }
        fn write(&mut self, _: Slot, _: u64, _: Bound) -> io::Result<()> {
            Ok(())
        }
    }
    for slot in Slot::ALL {
        let owner = binding(slot);
        let mut reg = Registration::new(owner).unwrap();
        let mut worker = Service::new(owner, Clock::default(), Pending).unwrap();
        let mut out = vec![];
        let mut log = Log::default();
        let input = RegisterInput::Start {
            radio: lte(slot),
            session: Some(session()),
            policy: None,
        };
        reg.register(&mut worker, Clock::default(), input, &mut log, &mut out)
            .unwrap();
        assert_eq!(log.seen, [(owner, Notice::PriorPending)]);
        assert_eq!(
            reg.register(
                &mut worker,
                Clock::default(),
                start(slot),
                &mut log,
                &mut out
            ),
            Err(RegisterError::State(Error::InProgress))
        );
        assert_eq!(log.seen.len(), 1);
    }
}

#[test]
fn altered_subscription_or_identity_receipts_cannot_skip_subscription() {
    for slot in Slot::ALL {
        let mut log = Log::default();
        let (mut lane, grant) = initial(slot, &mut log);
        let Output::Observe {
            binding,
            value:
                Feedback::Complete {
                    ticket,
                    result: ResultOf::Granted(original),
                },
        } = grant
        else {
            panic!("missing grant");
        };
        let clock = lane.clock();
        for change in 0..3 {
            let mut changed = original;
            match change {
                0 => changed.sole_aor = !changed.sole_aor,
                1 => changed.subscribe = !changed.subscribe,
                _ => changed.lifetime += 1,
            }
            let event = Output::Observe {
                binding,
                value: Feedback::Complete {
                    ticket,
                    result: ResultOf::Granted(changed),
                },
            };
            let mut out = vec![];
            let result = lane.reg.register(
                &mut lane.service,
                clock,
                RegisterInput::Receipt(&event),
                &mut log,
                &mut out,
            );
            assert_eq!(result, Err(RegisterError::State(Error::Stale)));
            assert!(out.is_empty());
            assert_eq!(lane.service.registration().pending(), Some(ticket));
            assert_eq!(
                lane.service.registration().marker().current(),
                Bound::Unknown
            );
        }
        let (progress, intents) = receipt(&mut lane, &grant, &mut log);
        assert!(matches!(progress, Ok(Progress::Confirm(_))));
        assert!(matches!(
            intents.first(),
            Some(Intent::Registration(Action::Subscribe { .. }))
        ));
    }
}

#[test]
fn modem_refusal_reports_failure_without_a_registered_line_or_positive_log() {
    for slot in Slot::ALL {
        let mut log = Log::default();
        let (mut lane, grant) = initial(slot, &mut log);
        let (Ok(Progress::Confirm(ticket)), _) = receipt(&mut lane, &grant, &mut log) else {
            panic!("missing confirmation request")
        };
        let verdict = Output::Observe {
            binding: lane.owner,
            value: Feedback::Complete {
                ticket,
                result: ResultOf::Refused,
            },
        };
        let clock = lane.clock();
        let mut out = vec![];
        assert_eq!(
            lane.reg.register(
                &mut lane.service,
                clock,
                RegisterInput::Receipt(&verdict),
                &mut log,
                &mut out
            ),
            Ok(Progress::Failed)
        );
        assert!(!lane.service.registration().online());
        assert_eq!(log.seen.len(), 1);
        assert!(out.iter().any(|e| matches!(
            e,
            Intent::Registration(Action::Unregistered { epoch: 1, .. })
        )));
        assert!(!out
            .iter()
            .any(|e| matches!(e,Intent::Line(v) if v=="registered")));
    }
}
