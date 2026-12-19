use super::super::{Handoff, Wire};
use super::*;
use crate::engine::ims_signaling::{fixture_dispatch, fixture_line, Scope};
use crate::service::ims_live::{routes::Routes, Sample};
use rt::{service::dispatch::cp, Binding, Key, Slot};

fn setup(slot: Slot) -> (Routes, Scope, Process) {
    let owner = Binding {
        slot,
        generation: 3,
    };
    let scope = Scope {
        binding: owner,
        worker_epoch: 7,
        registration_epoch: 5,
    };
    let mut routes = Routes::default();
    routes
        .attach(fixture_line(owner), scope.worker_epoch)
        .unwrap();
    let process = Process {
        owner,
        worker: scope.worker_epoch,
        phase: rt::Phase::Running,
        ready: true,
        registered: true,
        registration: Some(scope.registration_epoch),
    };
    (routes, scope, process)
}

fn offer(scope: Scope, command: Command) -> Dispatch {
    let binding = scope.binding;
    let key = Key { binding, serial: 2 };
    let mut d = fixture_dispatch(scope, key.serial, 100);
    let operation = Some(Operation::Cp { key, step: 0 });
    d.action.deadline_ns = None;
    d.action.stamp.operation = operation;
    d.notice.operation = operation;
    d.notice.kind = NoticeKind::Action(Output::Cp(cp::Intent {
        binding,
        token: cp::Token {
            serial: key.serial,
            step: 0,
        },
        command,
        wait: cp::Wait::Verdict { quick: false },
        data: Vec::new(),
    }));
    d
}

fn publish(routes: &mut Routes, p: Process, at: u64) {
    routes
        .observe(
            Sample::fixture(p.owner, 2, 0),
            p.worker,
            "00101",
            at,
            |_| {
                Ok(Some(rt::Receipt {
                    key: Key {
                        binding: p.owner,
                        serial: 1,
                    },
                    serial: Some(p.worker + 1),
                    delivery: rt::Delivery::Written,
                }))
            },
        )
        .unwrap();
}

fn no_submit(_: u64, _: &mut cp::Intent) -> Result<(Delivery, u32)> {
    panic!("a withdrawn or used reservation cannot reach the executor")
}

#[test]
fn no_cp_operation_can_fall_through_to_sip_or_a_voice_command() {
    use Command::*;
    for slot in Slot::ALL {
        let (routes, s, p) = setup(slot);
        let lane = routes.lane.as_ref().unwrap();
        let wire = Wire::default();
        for command in [
            CallList,
            Channel,
            Codec,
            Media,
            Dtmf,
            Rtcp,
            CallInfo,
            Registration,
            Network,
            Timestamp,
            Status,
            Activity,
            Access,
        ] {
            assert!(matches!(
                signaling(offer(s, command), p, lane),
                Err(Error::Unsupported)
            ));
            assert_eq!(
                wire.handoff(offer(s, command), p, lane, 1),
                Handoff::Rejected
            );
            assert!(wire.idle());
            assert_eq!(wire.deadline(), None);
        }
        let mut start = offer(s, Registration);
        start.action.stamp.registration_epoch = None;
        let early = Process {
            registration: None,
            registered: false,
            ..p
        };
        assert!(matches!(
            signaling(start, early, lane),
            Err(Error::Unsupported)
        ));
    }
}

#[test]
fn cp_requires_current_worker_epoch_line_and_exact_step() {
    let (routes, s, p) = setup(Slot::Two);
    let lane = routes.lane.as_ref().unwrap();
    let job = || offer(s, Command::CallInfo);
    for changed in [
        Process {
            owner: Binding {
                slot: Slot::One,
                ..p.owner
            },
            ..p
        },
        Process {
            owner: Binding {
                generation: 4,
                ..p.owner
            },
            ..p
        },
        Process { worker: 8, ..p },
        Process { ready: false, ..p },
        Process {
            registration: Some(6),
            ..p
        },
        Process {
            registration: None,
            ..p
        },
    ] {
        assert!(matches!(signaling(job(), changed, lane), Err(Error::Stale)));
    }
    let reject = |d| assert!(matches!(signaling(d, p, lane), Err(Error::Stale)));
    let mut d = job();
    d.notice.serial = Some(8);
    reject(d);
    let mut d = job();
    d.action.deadline_ns = Some(10);
    reject(d);
    let mut d = job();
    d.action.mm_serial = p.worker;
    reject(d);
    let mut d = job();
    d.notice.binding.generation += 1;
    reject(d);
    for bad in 0..3 {
        let mut d = job();
        let NoticeKind::Action(Output::Cp(intent)) = &mut d.notice.kind else {
            unreachable!()
        };
        match bad {
            0 => intent.binding.generation += 1,
            1 => intent.token.serial += 1,
            _ => intent.token.step += 1,
        }
        reject(d);
    }
}

#[test]
fn a_mislabeled_control_reservation_cannot_open_a_signaling_session() {
    let (mut routes, s, mut p) = setup(Slot::One);
    p.registered = false;
    publish(&mut routes, p, 1);
    let lane = routes.lane.as_ref().unwrap();
    assert!(lane.network(1).is_some());
    let sip = || fixture_dispatch(s, 2, 100);
    let control = || offer(s, Command::Registration);
    // This Prepare has the right session, ticket, owner and live deadline.
    // Checking only the SIP payload would create Active before rejecting it.
    let mut begin = fixture_dispatch(s, 1, 100);
    begin.action.stamp.operation = control().action.stamp.operation;
    let wire = Wire::default();
    assert_eq!(wire.handoff(begin, p, lane, 1), Handoff::Rejected);
    assert!(wire.idle());
    let mut stamp_only = sip();
    stamp_only.action.stamp.operation = control().action.stamp.operation;
    let mut notice_only = sip();
    notice_only.notice.operation = control().notice.operation;
    let mut payload_only = sip();
    payload_only.notice.kind = control().notice.kind;
    for bad in [stamp_only, notice_only, payload_only] {
        assert!(matches!(signaling(bad, p, lane), Err(Error::Protocol)));
    }
    let original = sip();
    let action = original.action;
    let untouched = signaling(original, p, lane).unwrap();
    assert_eq!(untouched.action, action);
    assert_eq!(untouched.notice.operation, action.stamp.operation);
    assert!(matches!(
        untouched.notice.kind,
        NoticeKind::Action(Output::Send { .. })
    ));
}

#[test]
fn sent_precedes_the_first_bound_sec_record_and_never_grants_a_verdict() {
    for (slot, port) in [(Slot::One, "ipc0"), (Slot::Two, "ipc1")] {
        let (mut routes, s, mut p) = setup(slot);
        p.registered = false;
        p.registration = None;
        publish(&mut routes, p, 1);
        let lane = routes.lane.as_ref().unwrap();
        let mut state = cp::State::new(p.owner);
        let plan = cp::ims_state(cp::Registration::ApplicationStart, 0).unwrap();
        let intent = state.prepare(p.owner, 2, 1, plan).unwrap();
        let token = intent.token;
        let mut d = offer(s, Command::Registration);
        d.notice.kind = NoticeKind::Action(Output::Cp(intent));
        d.action.stamp.registration_epoch = None;
        let original = d.action;
        let mut pending = Pending::default();
        assert!(pending.handoff(d, p, lane).unwrap().is_none());
        assert!(!pending.idle());
        assert!(!pending.ready());
        let record = |seq: u32, code: &str| {
            let line = format!("{seq} 50 {port} 8001/2 {code}\n");
            ims_cp_receipt::fixture(p.owner, line.as_bytes()).unwrap()
        };
        let valid = record(123, "1608030080");
        pending.sec(Some(p), Some(lane), &valid);
        pending
            .take(Some(p), Some(lane), |serial, i| {
                assert_eq!(serial, original.mm_serial);
                assert_eq!(i.token, token);
                assert_eq!(i.command, Command::Registration);
                Ok((Delivery::Written, 122))
            })
            .unwrap();
        pending.take(Some(p), Some(lane), no_submit).unwrap();
        pending.sec(Some(p), Some(lane), &record(122, "1608030080"));
        pending.sec(Some(p), Some(lane), &record(123, "1606030080"));
        pending.sec(Some(Process { worker: 8, ..p }), Some(lane), &valid);
        pending.sec(Some(p), None, &valid);
        pending.suspend();
        routes.lane.as_mut().unwrap().sampled_ns = Some(2);
        let lane = routes.lane.as_ref().unwrap();
        pending.sec(Some(p), Some(lane), &valid);
        pending.sec(Some(p), Some(lane), &record(124, "1608030001"));
        let Some(Feed::Result {
            action,
            input: rt::Input::Cp(sent),
        }) = pending.input()
        else {
            panic!("expected a submission receipt first")
        };
        assert_eq!(action, original);
        assert!(matches!(sent,cp::Event::Sent{token:t,before_seq:122} if t==token));
        assert!(matches!(
            state.observe(p.owner, 2, sent),
            Ok(cp::Update::Pending)
        ));
        assert!(pending.ready());
        let Some(Feed::Result {
            action,
            input: rt::Input::Cp(response),
        }) = pending.input()
        else {
            panic!("expected one SEC record after Sent")
        };
        assert_eq!(action, original);
        assert!(matches!(response, cp::Event::Record{token:t, ..} if t==token));
        let cp::Update::Complete(report) = state.observe(p.owner, 3, response).unwrap() else {
            panic!("the bound response should have completed the plan")
        };
        assert_eq!(
            report.results().next().unwrap().verdict,
            cp::Verdict::Accepted
        );
        pending.sec(Some(p), Some(lane), &valid);
        assert!(pending.input().is_none());
        assert!(pending.idle());
    }
}

#[test]
fn invalidated_or_rejected_attempt_is_never_reissued() {
    for case in 0..5 {
        let (mut routes, s, p) = setup(Slot::One);
        let mut pending = Pending::default();
        let job = || offer(s, Command::Media);
        assert!(matches!(
            pending.handoff(job(), p, routes.lane.as_ref().unwrap()),
            Err(Error::Stale)
        ));
        publish(&mut routes, p, 1);
        let lane = routes.lane.as_mut().unwrap();
        let action = job().action;
        assert!(pending.handoff(job(), p, lane).unwrap().is_none());
        assert!(pending.handoff(job(), p, lane).is_err());
        match case {
            0 => pending.suspend(),
            1 => lane.sampled_ns = Some(2),
            2 => lane.sampled_ns = None,
            _ => (),
        }
        let now = if case == 3 {
            Process { worker: 8, ..p }
        } else {
            p
        };
        pending
            .take(Some(now), Some(lane), |_, _| {
                assert_eq!(case, 4);
                Err(Error::Unsupported)
            })
            .unwrap();
        pending.take(Some(p), Some(lane), no_submit).unwrap();
        assert!(matches!(
            pending.input(),
            Some(Feed::Result { action: a, input: rt::Input::Cp(cp::Event::SendFailed(cp::Token {serial:2,step:0})) }) if a==action
        ));
        assert!(pending.idle());
        assert!(pending.input().is_none());
        lane.sampled_ns = Some(1);
        assert!(matches!(pending.handoff(job(), p, lane), Err(Error::Stale)));
    }
}

#[test]
fn uncertain_write_and_mutated_identity_both_freeze_the_lane() {
    for mutate in [false, true] {
        let (mut routes, s, p) = setup(Slot::Two);
        publish(&mut routes, p, 1);
        let lane = routes.lane.as_ref().unwrap();
        let mut pending = Pending::default();
        let job = || offer(s, Command::Codec);
        let action = job().action;
        assert!(pending.handoff(job(), p, lane).unwrap().is_none());
        pending
            .take(Some(p), Some(lane), |_, i| {
                if mutate {
                    i.token.step += 1;
                    Ok((Delivery::Written, 11))
                } else {
                    Ok((Delivery::Unknown, 11))
                }
            })
            .unwrap();
        pending.suspend();
        pending.take(Some(p), Some(lane), no_submit).unwrap();
        assert!(matches!(pending.input(), Some(Feed::Unknown(a)) if a == action));
        assert!(pending.input().is_none());
        assert!(!pending.idle());
        assert_eq!(
            pending.observe(&Record::Unknown(action)),
            Err(Error::Aborted)
        );
        assert!(matches!(
            pending.handoff(job(), p, lane),
            Err(Error::Aborted)
        ));
    }
}

#[test]
fn next_step_uses_the_same_plan_before_any_control_report() {
    let (mut routes, s, p) = setup(Slot::One);
    publish(&mut routes, p, 1);
    let lane = routes.lane.as_ref().unwrap();
    let mut pending = Pending::default();
    let key = Key {
        binding: p.owner,
        serial: 2,
    };
    let next = |step, command, wait| {
        let mut d = offer(s, command);
        d.action.mm_serial += u64::from(step);
        let operation = Some(Operation::Cp { key, step });
        d.action.stamp.operation = operation;
        d.notice.operation = operation;
        let NoticeKind::Action(Output::Cp(i)) = &mut d.notice.kind else {
            unreachable!()
        };
        i.token.step = step;
        i.wait = wait;
        d
    };
    for (step, command, wait) in [
        (0, Command::CallList, cp::Wait::Immediate),
        (1, Command::Status, cp::Wait::Delay),
        (2, Command::Registration, cp::Wait::Verdict { quick: false }),
        (3, Command::Status, cp::Wait::Delay),
    ] {
        let d = next(step, command, wait);
        let original = d.action;
        assert!(pending.handoff(d, p, lane).unwrap().is_none());
        pending
            .take(Some(p), Some(lane), |_, _| Ok((Delivery::Written, 122)))
            .unwrap();
        let expected = cp::Token {
            serial: key.serial,
            step,
        };
        assert!(matches!(pending.input(),
            Some(Feed::Result {action,input: rt::Input::Cp(cp::Event::Sent{token,before_seq:122})})
            if action==original && token==expected));
        if matches!(wait, cp::Wait::Verdict { .. }) {
            assert!(!pending.idle());
            assert!(!pending.ready());
            assert!(pending.input().is_none());
            let receipt =
                ims_cp_receipt::fixture(p.owner, b"123 50 ipc0 8001/2 1608030080\n").unwrap();
            pending.sec(Some(p), Some(lane), &receipt);
            assert!(matches!(pending.input(),Some(Feed::Result {
                action, input: rt::Input::Cp(cp::Event::Record{token, ..})
            }) if action==original && token==expected));
        }
        assert!(pending.idle());
        let mut replay = next(step, command, wait);
        replay.action.mm_serial += 1;
        assert!(matches!(
            pending.handoff(replay, p, lane),
            Err(Error::Stale)
        ));
    }
    let skipped = next(5, Command::Status, cp::Wait::Delay);
    assert!(matches!(
        pending.handoff(skipped, p, lane),
        Err(Error::Stale)
    ));
    let sip = fixture_dispatch(s, 2, 100);
    let action = sip.action;
    assert_eq!(
        pending.handoff(sip, p, lane).unwrap().unwrap().action,
        action
    );
}
