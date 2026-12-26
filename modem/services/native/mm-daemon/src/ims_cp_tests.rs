use super::super::{Handoff, Wire};
use super::*;
use crate::engine::ims_signaling::{fixture_dispatch, fixture_line, Scope};
use crate::service::ims_live::routes::issue::{ends_sound, too_soon, voiceless};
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
        outgoing_start: None,
        closes: false,
        sound: None,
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
fn live_path_receives_first_rtp_from_the_bound_channel_after_an_unrelated_response() {
    for (slot, port, channel, other) in [(Slot::One, 0, 0, 8), (Slot::Two, 1, 8, 0)] {
        let (mut routes, scope, p) = setup(slot);
        publish(&mut routes, p, 1);
        routes.advance(2, Some(p)).unwrap();
        let mut d = offer(scope, Command::Media);
        let NoticeKind::Action(Output::Cp(intent)) = &mut d.notice.kind else {
            panic!()
        };
        intent.data = vec![1, channel, 3, 1];
        let lane = routes.lane.as_ref().unwrap();
        assert!(routes.control.handoff(d, p, lane).unwrap().is_none());
        assert!(routes.control.written_pickup().is_none());
        routes
            .control
            .take(Some(p), Some(lane), |_, _| Ok((Delivery::Written, 70)))
            .unwrap();
        assert!(routes.control.written_pickup() == Some(p));
        let other_port = 1 - port;
        let owners = Slot::ALL.map(|s| Some((Binding { slot: s, ..p.owner }, 70)));
        let sample=format!("71 51 ipc{other_port} 8001/2 1603030080\n72 52 ipc{port} 1605/3 06{other:02x}\n73 53 ipc{other_port} 1605/3 06{other:02x}\n74 54 ipc{port} 1605/3 06{channel:02x}\n");
        let events = ims_cp_receipt::passive_events(owners, 70, &sample);
        assert_eq!(events.len(), 4);
        for (index, event) in events.iter().enumerate() {
            let live = |s: Slot| owners[s as usize].map(|(b, _)| b);
            assert!(!ims_cp_receipt::for_live_ims(event, |_| None));
            assert!(!ims_cp_receipt::for_live_ims(event, |s| live(s).map(
                |mut b| {
                    b.generation += 1;
                    b
                }
            )));
            if ims_cp_receipt::for_live_ims(event, live) {
                routes.sec(event);
            }
            if index == 0 {
                assert!(matches!(
                    routes.control.input_for(Some(p), routes.lane.as_ref()),
                    Some(Feed::Result {
                        input: rt::Input::Cp(cp::Event::Sent { .. }),
                        ..
                    })
                ));
            }
            if index < 3 {
                assert!(routes
                    .control
                    .input_for(Some(p), routes.lane.as_ref())
                    .is_none());
            }
        }
        let Some(Feed::Result {
            input: rt::Input::Cp(cp::Event::Record { line, .. }),
            ..
        }) = routes.control.input_for(Some(p), routes.lane.as_ref())
        else {
            panic!("first RTP lost between passive scan and live worker")
        };
        assert_eq!(line, sample.lines().last().unwrap());
        assert!(routes
            .control
            .input_for(Some(p), routes.lane.as_ref())
            .is_none());
    }
}

fn outgoing_plan(owner: Binding) -> cp::Plan {
    let profile = cp::Profile::from_hex(
        owner,
        cp::Templates {
            call_info: "a1<local>33",
            codec: &format!("00{}", "cc".repeat(31)),
            codec_nb: &format!("00{}", "dd".repeat(31)),
            dtmf: "000102030405",
            rtcp: "000091050000db010000aa",
            rtcp_mt: "0033445566778899aabbff",
            media_reset: &format!("00{}<mno>", "11".repeat(44)),
            media_tail: "0a<mno>",
            media_end: &format!("00{}<mno>", "22".repeat(44)),
        },
        Some("home"),
        &[("home", 7)],
    )
    .unwrap();
    cp::media_start(
        &profile,
        "2001:db8::1".parse().unwrap(),
        ("2001:db8::2".parse().unwrap(), 4800),
        None,
        false,
        false,
    )
    .unwrap()
}

/// Live 24.12.2026: a new start 0.17 s behind the end of the same session was
/// the last thing the modem heard. Only a start waits, an end never does.
#[test]
fn a_new_start_leaves_half_a_second_to_the_end_before_it() {
    const MS: u64 = 1_000_000;
    let owner = setup(Slot::One).2.owner;
    let scope = Scope {
        binding: owner,
        worker_epoch: 7,
        registration_epoch: 5,
    };
    let media = |way: u8| {
        let NoticeKind::Action(Output::Cp(mut intent)) = offer(scope, Command::Media).notice.kind
        else {
            panic!()
        };
        intent.data = vec![way, 0, 3, 1];
        intent
    };
    assert!(ends_sound(&media(2)) && !ends_sound(&media(1)));
    for (after, waits) in [
        (0, true),
        (170, true),
        (499, true),
        (500, false),
        (9000, false),
    ] {
        let now = 1000 * MS + after * MS;
        assert_eq!(too_soon(&media(1), Some(1000 * MS), now), waits, "{after}");
        assert!(!too_soon(&media(2), Some(1000 * MS), now));
        assert!(!too_soon(&media(1), None, now));
    }
}

/// Also the start which is offered again: it is the first step of the rest of
/// its plan then, as the pickup of an incoming call is.
#[test]
fn only_the_start_of_an_outgoing_sound_waits_for_the_voice_helper() {
    use cp::{Event as E, Update};
    for slot in Slot::ALL {
        let owner = setup(slot).2.owner;
        for refused in [None, Some(Command::Dtmf)] {
            let mut state = cp::State::new(owner);
            let mut intent = state.prepare(owner, 2, 2, outgoing_plan(owner)).unwrap();
            let mut seq = 40;
            while intent.command != Command::Media {
                assert!(!voiceless(&intent, false));
                let token = intent.token;
                let sent = E::Sent {
                    token,
                    before_seq: seq,
                };
                assert!(matches!(
                    state.observe(owner, 3, sent).unwrap(),
                    Update::Pending
                ));
                seq += 1;
                let code = if refused == Some(intent.command) {
                    "81"
                } else {
                    "80"
                };
                let port = slot as u8;
                let line = format!(
                    "{seq} 1 ipc{port} 8001/2 {:04x}0300{code}\n",
                    intent.command as u16
                );
                match state
                    .observe(owner, 3, E::Record { token, line: &line })
                    .unwrap()
                {
                    Update::Next(next) => intent = next,
                    _ => panic!("{refused:?}"),
                }
            }
            for _ in 0..3 {
                assert!(voiceless(&intent, false) && !voiceless(&intent, true));
                let failed = E::SendFailed(intent.token);
                assert!(matches!(
                    state
                        .observe(owner, 4 + intent.token.serial, failed)
                        .unwrap(),
                    Update::Complete(_)
                ));
                let rest = state.take_unsent().unwrap();
                let serial = intent.token.serial + 1;
                intent = state.prepare(owner, serial, 4 + serial, rest).unwrap();
                assert_eq!((intent.command, intent.token.step), (Command::Media, 0));
            }
        }
    }
}

#[test]
fn outgoing_receives_on_its_own_channel_without_staging_a_second_voice_child() {
    for (slot, port, channel) in [(Slot::One, 0, 0), (Slot::Two, 1, 8)] {
        let (mut routes, scope, p) = setup(slot);
        publish(&mut routes, p, 1);
        routes.advance(2, Some(p)).unwrap();
        let mut state = cp::State::new(p.owner);
        // The second time the channel runs already: five steps end it first.
        for (serial, last) in [(2, 6), (3, 11)] {
            let key = Key {
                binding: p.owner,
                serial,
            };
            let mut intent = state
                .prepare(p.owner, key.serial, key.serial, outgoing_plan(p.owner))
                .unwrap();
            for step in 0..=last {
                let token = intent.token;
                let command = intent.command;
                assert_eq!(token.step, step);
                assert_eq!(intent.awaits_first_rtp(), step == last);
                assert!(!intent.is_pickup());
                let mut d = offer(scope, command);
                d.action.mm_serial += 10 * (serial - 2) + u64::from(step);
                let op = Some(Operation::Cp { key, step });
                d.action.stamp.operation = op;
                d.notice.operation = op;
                d.notice.kind = NoticeKind::Action(Output::Cp(intent));
                let lane = routes.lane.as_ref().unwrap();
                assert!(routes.control.handoff(d, p, lane).unwrap().is_none());
                let before = 30 + 10 * serial as u32 + u32::from(step);
                routes
                    .control
                    .take(Some(p), Some(lane), |_, _| Ok((Delivery::Written, before)))
                    .unwrap();
                assert!(routes.control.written_pickup().is_none());
                let Some(Feed::Result {
                    input: rt::Input::Cp(sent),
                    ..
                }) = routes.control.input_for(Some(p), Some(lane))
                else {
                    panic!()
                };
                assert!(matches!(
                    state.observe(p.owner, 3, sent).unwrap(),
                    cp::Update::Pending
                ));
                if step == last {
                    let owners = Slot::ALL.map(|s| Some((Binding { slot: s, ..p.owner }, before)));
                    let peer = 1 - port;
                    let sample = format!(
                    "{} 4 ipc{peer} 8001/2 1603030080\n{} 32 ipc{port} 1605/3 06{channel:02x}\n",
                    before + 1,
                    before + 2,
                );
                    let events = ims_cp_receipt::passive_events(owners, before, &sample);
                    assert_eq!(events.len(), 2);
                    routes.sec(&events[0]);
                    assert!(!routes.control.ready());
                    routes.sec(&events[1]);
                } else {
                    routes.sec(&row(p.owner, command, before + 1));
                }
                let Some(Feed::Result {
                    input: rt::Input::Cp(ack),
                    ..
                }) = routes.control.input_for(Some(p), routes.lane.as_ref())
                else {
                    panic!()
                };
                match state.observe(p.owner, 3, ack).unwrap() {
                    cp::Update::Next(next) => intent = next,
                    cp::Update::Complete(report) => {
                        assert_eq!(step, last);
                        assert!(report.all_ok());
                        assert_eq!(
                            report.results().next_back().unwrap().verdict,
                            cp::Verdict::FirstRtp
                        );
                        break;
                    }
                    cp::Update::Pending => panic!(),
                }
            }
            assert!(matches!(state.media(), cp::MediaState::Active(_)));
            assert!(routes.control.idle());
        }
    }
}

#[test]
fn first_rtp_needs_the_submitted_start_owner_channel_and_fresh_row() {
    for (slot, port, channel, other) in [(Slot::One, "ipc0", 0, 8), (Slot::Two, "ipc1", 8, 0)] {
        for (start, override_rejection) in [(true, false), (true, true), (false, false)] {
            let (mut routes, scope, p) = setup(slot);
            publish(&mut routes, p, 1);
            let lane = routes.lane.as_ref().unwrap();
            let mut d = offer(scope, Command::Media);
            let NoticeKind::Action(Output::Cp(intent)) = &mut d.notice.kind else {
                panic!()
            };
            intent.data = vec![if start { 1 } else { 2 }, channel, 3, 1];
            let mut pending = Pending::default();
            assert!(pending.handoff(d, p, lane).unwrap().is_none());
            let event = |seq: u32, code: &str| {
                let row = format!("{seq} 12 {port} {code}\n");
                ims_cp_receipt::fixture(p.owner, row.as_bytes()).unwrap()
            };
            let good = event(72, &format!("1605/3 06{channel:02x}"));
            pending.sec(Some(p), Some(lane), &good);
            pending
                .take(Some(p), Some(lane), |_, _| Ok((Delivery::Written, 70)))
                .unwrap();
            assert!(matches!(
                pending.input(),
                Some(Feed::Result {
                    input: rt::Input::Cp(cp::Event::Sent { .. }),
                    ..
                })
            ));
            assert!(pending.input().is_none());
            let mut stale = event(72, &format!("1605/3 06{channel:02x}"));
            stale.owner.generation += 1;
            pending.sec(Some(p), Some(lane), &stale);
            pending.sec(
                Some(p),
                Some(lane),
                &event(70, &format!("1605/3 06{channel:02x}")),
            );
            pending.sec(
                Some(p),
                Some(lane),
                &event(71, &format!("1605/3 06{other:02x}")),
            );
            pending.sec(
                Some(p),
                Some(lane),
                &event(71, &format!("1605/3 06{channel:02x}00")),
            );
            pending.sec(
                Some(p),
                Some(lane),
                &event(71, &format!("1605/3 05{channel:02x}")),
            );
            assert!(pending.input().is_none());
            pending.sec(Some(p), Some(lane), &good);
            if !start {
                assert!(pending.input().is_none());
                continue;
            }
            if override_rejection {
                pending.sec(Some(p), Some(lane), &event(73, "8001/2 1603030000"));
            }
            let Some(Feed::Result {
                input: rt::Input::Cp(cp::Event::Record { line, .. }),
                ..
            }) = pending.input()
            else {
                panic!()
            };
            if override_rejection {
                assert!(line.ends_with("8001/2 1603030000"));
            } else {
                assert!(line.ends_with(&format!("1605/3 06{channel:02x}")));
            }
            assert!(pending.input().is_none());
        }
    }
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

#[test]
fn shared_turn_routes_to_the_pending_owner_and_refuses_two_reservations() {
    use super::super::{Both, Transport};
    for slot in Slot::ALL {
        let peer = crate::service::ims_live::peer_slot(slot);
        let (mut current, local, p) = setup(slot);
        let (mut other, remote, q) = setup(peer);
        publish(&mut current, p, 1);
        publish(&mut other, q, 1);
        current.advance(2, Some(p)).unwrap();
        other.advance(2, Some(q)).unwrap();
        let mut routes = Both {
            here: &mut current,
            other: &mut other,
            slot,
        };
        assert_eq!(routes.control_owner().unwrap(), None);
        assert!(matches!(
            routes.handoff(offer(remote, Command::Network)),
            Handoff::Submitted
        ));
        assert_eq!(routes.control_owner().unwrap(), Some(peer));
        assert!(routes.here.control.idle());
        // The scheduler limits issuance to one. A broken caller that
        // handed off both must not reach either write callback.
        assert!(matches!(
            routes.handoff(offer(local, Command::Registration)),
            Handoff::Submitted
        ));
        assert!(matches!(routes.control_owner(), Err(Error::Protocol)));
        routes.other.suspend();
        assert_eq!(routes.control_owner().unwrap(), Some(slot));
        let peer_reply = routes.other.control.input();
        assert!(matches!(
            peer_reply,
            Some(Feed::Result {
                input: rt::Input::Cp(cp::Event::SendFailed(_)),
                ..
            })
        ));
        let mut calls = 0;
        routes
            .here
            .control
            .take(Some(p), routes.here.lane.as_ref(), |_, intent| {
                assert!(intent.binding == p.owner);
                calls += 1;
                Ok((Delivery::Written, 10))
            })
            .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(routes.control_owner().unwrap(), None);
    }
}

#[test]
fn receipt_preparation_cannot_outlive_a_valid_media_start() {
    for (slot, channel) in [(Slot::One, 0), (Slot::Two, 8)] {
        for case in 0..6 {
            let (mut routes, scope, p) = setup(slot);
            publish(&mut routes, p, 1);
            routes.advance(2, Some(p)).unwrap();
            let mut d = offer(scope, Command::Media);
            let NoticeKind::Action(Output::Cp(intent)) = &mut d.notice.kind else {
                panic!()
            };
            intent.data = vec![1, channel, 3, if case == 0 { 0 } else { 1 }];
            let lane = routes.lane.as_ref().unwrap();
            assert!(routes.control.handoff(d, p, lane).unwrap().is_none());
            routes
                .control
                .take(Some(p), Some(lane), |_, i| {
                    if case == 1 {
                        return Ok((Delivery::Unknown, 70));
                    }
                    if case == 2 {
                        i.token.step += 1;
                    }
                    if case == 3 {
                        return Err(Error::Timeout);
                    }
                    Ok((Delivery::Written, 70))
                })
                .unwrap();
            if case >= 4 {
                assert!(routes.control.written_pickup() == Some(p));
                if case == 4 {
                    routes.control.advanced(None);
                } else {
                    assert!(routes.control.input().is_some());
                }
            }
            assert!(routes.control.written_pickup().is_none());
        }
    }
}

fn written(slot: Slot, command: Command) -> (Routes, Scope, Process, Action) {
    let (mut routes, scope, process) = setup(slot);
    publish(&mut routes, process, 1);
    routes.advance(2, Some(process)).unwrap();
    let d = offer(scope, command);
    let action = d.action;
    let lane = routes.lane.as_ref().unwrap();
    assert!(routes.control.handoff(d, process, lane).unwrap().is_none());
    routes
        .control
        .take(Some(process), Some(lane), |_, _| {
            Ok((Delivery::Written, 122))
        })
        .unwrap();
    (routes, scope, process, action)
}

#[test]
fn process_change_labels_leave_the_full_verdict_fence_intact() {
    for slot in Slot::ALL {
        let (mut r, _, p, _) = written(slot, Command::Registration);
        let v = r.control.verdict.as_mut().unwrap();
        let next = Process {
            registration: Some(99),
            ..p
        };
        for (now, label) in [
            (None, "absent"),
            (Some(p), "same"),
            (
                Some(Process {
                    owner: Binding {
                        generation: p.owner.generation + 1,
                        ..p.owner
                    },
                    ..p
                }),
                "owner",
            ),
            (
                Some(Process {
                    worker: p.worker + 1,
                    ..p
                }),
                "worker",
            ),
            (
                Some(Process {
                    phase: rt::Phase::Starting,
                    ..p
                }),
                "phase",
            ),
            (Some(Process { ready: false, ..p }), "ready"),
            (
                Some(Process {
                    registered: false,
                    ..p
                }),
                "registered",
            ),
            (
                Some(Process {
                    registration: None,
                    ..p
                }),
                "epoch-end",
            ),
            (Some(next), "epoch-change"),
        ] {
            assert_eq!(v.changed(now), label);
        }
        v.process.registration = None;
        v.process.registered = false;
        let before = v.process;
        let opening = Process {
            registration: Some(99),
            ..before
        };
        assert_eq!(v.changed(Some(opening)), "epoch-open");
        r.control.advanced(Some(opening));
        r.control.advanced(Some(before));
        assert_eq!(
            r.control.verdict.as_ref().unwrap().invalid,
            Some(Seen::Process)
        );
    }
}

fn row(owner: Binding, command: Command, seq: u32) -> Event {
    let port = owner.slot.number() - 1;
    let code = command as u16;
    ims_cp_receipt::fixture(
        owner,
        format!("{seq} 50 ipc{port} 8001/2 {code:04x}030080\n").as_bytes(),
    )
    .unwrap()
}

#[test]
fn the_ordinary_sec_scan_distinguishes_reader_delay_from_an_unchanged_head() {
    use ims_cp_receipt::Scan;
    let (mut r, s, p, a) = written(Slot::One, Command::Registration);
    assert!(matches!(
        r.control.input(),
        Some(Feed::Result {
            input: rt::Input::Cp(cp::Event::Sent { .. }),
            ..
        })
    ));
    for scan in [Scan::Queued, Scan::Incomplete, Scan::Complete(122)] {
        r.sec_scan(scan);
    }
    let evidence = &r.control.evidence;
    assert_eq!(
        (evidence.complete, evidence.queued, evidence.incomplete),
        (1, 1, 1)
    );
    assert!(!evidence.advanced);
    assert!(evidence.last_scan_ms.is_some());
    assert_eq!(evidence.seen, Seen::None);
    let peer = Binding {
        slot: Slot::Two,
        ..p.owner
    };
    r.sec_scan(Scan::Complete(123));
    r.sec(&row(peer, Command::Registration, 123));
    assert!(r.control.evidence.peer && r.control.evidence.advanced);
    assert!(!r.control.ready());
    for ev in [
        row(p.owner, Command::Registration, 122),
        row(p.owner, Command::Media, 123),
        row(
            Binding {
                generation: p.owner.generation + 1,
                ..p.owner
            },
            Command::Registration,
            124,
        ),
    ] {
        r.sec(&ev);
    }
    assert_eq!(r.control.evidence.seen, Seen::None);
    assert!(!r.control.ready());
    assert_eq!(r.control.observe(&Record::Unknown(a)), Err(Error::Aborted));
    // A real, matching row arriving after unknown cannot rescue or reissue.
    r.sec(&row(p.owner, Command::Registration, 125));
    assert!(r.control.input().is_none() && !r.control.idle());
    assert!(matches!(
        r.control
            .handoff(offer(s, Command::Registration), p, r.lane.as_ref().unwrap()),
        Err(Error::Aborted)
    ));
}

#[test]
fn changed_network_while_publication_is_held_cannot_complete_a_control() {
    for slot in Slot::ALL {
        for command in [Command::Registration, Command::Media] {
            let (mut r, _, p, a) = written(slot, command);
            let mut deferred = false;
            r.observe(Sample::fixture(p.owner, 3, 0), p.worker, "00101", 3, |_| {
                deferred = true;
                Ok(None)
            })
            .unwrap();
            assert!(deferred);
            assert!(r.lane.as_ref().unwrap().sampled_ns.is_none());
            r.sec(&row(p.owner, command, 123));
            assert_eq!(r.control.evidence.seen, Seen::Sample);
            assert!(matches!(
                r.control.input(),
                Some(Feed::Result {
                    input: rt::Input::Cp(cp::Event::Sent { .. }),
                    ..
                })
            ));
            assert!(r.control.input().is_none() && !r.control.ready());
            assert_eq!(r.control.observe(&Record::Unknown(a)), Err(Error::Aborted));
        }
    }
}

#[test]
fn a_routine_refresh_keeps_the_same_first_receipt_and_sends_only_once() {
    for slot in Slot::ALL {
        let (mut r, _, p, action) = written(slot, Command::Registration);
        r.observe(Sample::fixture(p.owner, 2, 0), p.worker, "00101", 3, |_| {
            panic!("no second network publication")
        })
        .unwrap();
        let event = row(p.owner, Command::Registration, 123);
        r.sec(&event);
        assert_eq!(r.control.evidence.seen, Seen::Buffered);
        r.sec(&row(p.owner, Command::Registration, 124));
        assert!(matches!(
            r.control.input(),
            Some(Feed::Result {
                input: rt::Input::Cp(cp::Event::Sent { .. }),
                ..
            })
        ));
        assert!(
            matches!(r.control.input(),Some(Feed::Result {action:a,input:rt::Input::Cp(cp::Event::Record{line,..})}) if a == action && line.starts_with("123 "))
        );
        assert_eq!(r.control.evidence.seen, Seen::Presented);
        assert!(r.control.input().is_none());
        r.control.take(Some(p), r.lane.as_ref(), no_submit).unwrap();
    }
}

#[test]
fn sec_observation_uses_monotonic_wrap_while_elapsed_includes_sleep() {
    let ms = 1_000_000;
    let start = Clock {
        boot_ns: 100 * ms,
        monotonic_ns: 80 * ms,
        realtime_ns: 0,
    };
    let now = Clock {
        boot_ns: 1700 * ms,
        monotonic_ns: 90 * ms,
        realtime_ns: u64::MAX,
    };
    let e = Evidence {
        written: Some(start),
        ..Default::default()
    };
    assert_eq!(e.elapsed(Some(now)), Some(1600));
    assert_eq!(e.elapsed(None), None);
    assert_eq!(e.elapsed(Some(Clock { boot_ns: 1, ..now })), None);
    assert_eq!(Evidence::lag(now, 88), Some(2));
    assert_eq!(Evidence::lag(now, 91), None);
    assert_eq!(Evidence::lag(now, u32::MAX), None);
    let wrapped = Clock {
        monotonic_ns: (u64::from(u32::MAX) + 4) * ms,
        ..now
    };
    assert_eq!(Evidence::lag(wrapped, u32::MAX - 1), Some(5));
}

fn network_refresh(r: &mut Routes, p: Process, at: u64, change: u16, publish: bool) {
    r.observe(
        Sample::fixture(p.owner, change, 0),
        p.worker,
        "00101",
        at,
        |_| {
            Ok(publish.then_some(rt::Receipt {
                key: Key {
                    binding: p.owner,
                    serial: at,
                },
                serial: Some(p.worker + at),
                delivery: rt::Delivery::Written,
            }))
        },
    )
    .unwrap();
}

#[test]
fn buffered_receipt_cannot_cross_a_rebind_or_configuration_change() {
    use super::super::Transport;
    for slot in Slot::ALL {
        for command in [Command::Registration, Command::Media] {
            for change in 0..8 {
                let (mut r, s, p, a) = written(slot, command);
                let candidate = row(p.owner, command, 123);
                r.sec(&candidate);
                assert_eq!(r.control.evidence.seen, Seen::Buffered);
                assert!(matches!(
                    r.input().unwrap(),
                    Some(Feed::Result {
                        input: rt::Input::Cp(cp::Event::Sent { .. }),
                        ..
                    })
                ));
                let mut next = p;
                match change {
                    0 => next.owner.generation += 1,
                    1 => next.worker += 1,
                    2 => next.registration = Some(6),
                    3 => next.ready = false,
                    4 => r.suspend(),
                    5 => network_refresh(&mut r, p, 3, 3, false),
                    6 => network_refresh(&mut r, p, 3, 3, true),
                    _ => {
                        network_refresh(&mut r, p, 3, 3, true);
                        network_refresh(&mut r, p, 4, 2, true);
                    }
                }
                r.advance(5, Some(next)).unwrap();
                assert!(
                    r.input().unwrap().is_none(),
                    "change {change} consumed a stale receipt"
                );
                // Even if the old sample reappears, never substitute a
                // second row for the first candidate or issue a second SET.
                r.advance(6, Some(p)).unwrap();
                network_refresh(&mut r, p, 7, 2, true);
                r.sec(&row(p.owner, command, 124));
                assert!(!r.control.ready() && !r.control.idle());
                r.control.take(Some(p), r.lane.as_ref(), no_submit).unwrap();
                assert_eq!(r.control.observe(&Record::Unknown(a)), Err(Error::Aborted));
                assert!(matches!(
                    r.control
                        .handoff(offer(s, command), p, r.lane.as_ref().unwrap()),
                    Err(Error::Aborted)
                ));
            }
        }
    }
}

#[test]
fn a_current_context_delivers_only_the_first_row_even_if_sent_was_pending() {
    use super::super::Transport;
    for slot in Slot::ALL {
        let (mut r, _, p, a) = written(slot, Command::Registration);
        r.sec(&row(p.owner, Command::Registration, 123));
        network_refresh(&mut r, p, 3, 2, true);
        r.advance(4, Some(p)).unwrap();
        assert!(matches!(
            r.input().unwrap(),
            Some(Feed::Result {
                input: rt::Input::Cp(cp::Event::Sent { .. }),
                ..
            })
        ));
        r.sec(&row(p.owner, Command::Registration, 124));
        assert!(
            matches!(r.input().unwrap(),Some(Feed::Result {action,input:rt::Input::Cp(cp::Event::Record{line,..})}) if action==a && line.starts_with("123 "))
        );
        assert!(!r.control.ready());
    }
}

#[test]
fn split_initial_does_not_invalidate_the_issued_start() {
    use rt::client::{Action as Registration, Event, EventKind, Kind, Session, Ticket, SECOND};
    use rt::service::dispatch::Dispatcher;
    use rt::Input;

    for slot in Slot::ALL {
        for before_sent in [true, false] {
            for before_record in [true, false] {
                let (mut route, scope, mut process) = setup(slot);
                let owner = process.owner;
                let start = |kind| {
                    Input::Worker(Event {
                        binding: owner,
                        serial: None,
                        kind,
                    })
                };
                let mut dispatcher = Dispatcher::new(owner).unwrap();
                let step =
                    |d: &mut Dispatcher, input| d.step(owner, 0, 5000, input, &mut ()).unwrap();
                let _ = step(&mut dispatcher, start(EventKind::Ready));
                for action in [
                    Registration::ApplicationStart,
                    Registration::ClearRegistered,
                ] {
                    assert!(
                        step(&mut dispatcher, start(EventKind::Registration(action))).is_empty()
                    );
                }
                let mut issued = step(&mut dispatcher, Input::Tick);
                assert_eq!(issued.len(), 1);
                let Some(Output::Cp(intent)) = issued.pop() else {
                    panic!("expected opening command")
                };
                assert_eq!(intent.command, Command::Registration);
                assert_eq!(intent.token.step, 0);
                assert!(dispatcher.active() && !dispatcher.online());
                process.registered = dispatcher.online();
                process.registration = dispatcher.epoch();
                assert_eq!(process.registration, None);
                publish(&mut route, process, 1);
                route.advance(2, Some(process)).unwrap();
                let mut dispatch = offer(scope, intent.command);
                let operation = Some(Operation::Cp {
                    key: Key {
                        binding: owner,
                        serial: intent.token.serial,
                    },
                    step: intent.token.step,
                });
                dispatch.action.stamp.operation = operation;
                dispatch.action.stamp.registration_epoch = process.registration;
                dispatch.notice.operation = operation;
                dispatch.notice.kind = NoticeKind::Action(Output::Cp(intent));
                let lane = route.lane.as_ref().unwrap();
                assert!(route
                    .control
                    .handoff(dispatch, process, lane)
                    .unwrap()
                    .is_none());
                route
                    .control
                    .take(Some(process), Some(lane), |_, _| {
                        Ok((Delivery::Written, 122))
                    })
                    .unwrap();

                let sent = |r: &mut Routes, d: &mut Dispatcher| {
                    let Some(Feed::Result {
                        input: input @ Input::Cp(cp::Event::Sent { .. }),
                        ..
                    }) = r.control.input()
                    else {
                        panic!("exactly one Sent")
                    };
                    assert!(d.step(owner, 0, 5000, input, &mut ()).unwrap().is_empty());
                };
                if !before_sent {
                    sent(&mut route, &mut dispatcher);
                }
                if !before_record {
                    route.sec(&row(owner, Command::Registration, 123));
                    assert_eq!(route.control.evidence.seen, Seen::Buffered);
                }
                let initial = Registration::Exchange {
                    ticket: Ticket {
                        owner,
                        serial: 1,
                        kind: Kind::Initial,
                    },
                    session: Session::new(
                        "2001:db8::1".parse().unwrap(),
                        "2001:db8::2".parse().unwrap(),
                        None,
                    )
                    .unwrap(),
                    requested: 7200,
                    deadline_ns: 60 * SECOND,
                };
                assert!(step(&mut dispatcher, start(EventKind::Registration(initial))).is_empty());
                let fresh = Process {
                    ready: dispatcher.active(),
                    registered: dispatcher.online(),
                    registration: dispatcher.epoch(),
                    ..process
                };
                assert!(fresh.accepts(owner, process.worker) && !fresh.registered);
                route.advance(3, Some(fresh)).unwrap();
                if before_record {
                    route.sec(&row(owner, Command::Registration, 123));
                }
                if before_sent {
                    sent(&mut route, &mut dispatcher);
                }
                assert_eq!(
                    (fresh.registration, route.control.evidence.seen),
                    (process.registration, Seen::Buffered)
                );
                let Some(Feed::Result {
                    input: input @ Input::Cp(cp::Event::Record { .. }),
                    ..
                }) = route.control.input_for(Some(fresh), route.lane.as_ref())
                else {
                    panic!("the original registration response was lost")
                };
                let result = dispatcher.step(owner, 0, 5000, input, &mut ()).unwrap();
                assert!(
                    matches!(result.as_slice(), [Output::ControlReceipt { report, .. }] if report.all_ok())
                );
                assert!(route.control.input().is_none());
                assert_eq!(dispatcher.uncertain(), None);
            }
        }
    }
}

/// Over Wi-Fi the answer comes from this side. The registration may change
/// in the same turn, and whatever a modem reports is not about this step.
#[test]
fn a_step_which_was_carried_out_here_always_gets_its_own_answer() {
    for slot in Slot::ALL {
        for done in [true, false] {
            let (mut routes, scope, p) = setup(slot);
            routes.control.carried_out_here(true);
            publish(&mut routes, p, 1);
            routes.advance(2, Some(p)).unwrap();
            let d = offer(scope, Command::Registration);
            let lane = routes.lane.as_ref().unwrap();
            assert!(routes.control.handoff(d, p, lane).unwrap().is_none());
            let written = |_, _: &mut cp::Intent| Ok((Delivery::Written, 7));
            routes.control.take(Some(p), Some(lane), written).unwrap();
            let sent = routes.control.input_for(Some(p), Some(lane));
            assert!(sent.is_some() && routes.control.waits());
            for command in [Command::Registration, Command::Media] {
                routes.sec(&row(p.owner, command, 8));
            }
            assert!(!routes.control.ready() && routes.control.waits());
            let ended = Process {
                registered: false,
                registration: None,
                ..p
            };
            routes.control.settle(done);
            routes.control.settle(!done);
            routes.control.advanced(Some(ended));
            routes.control.reconfigured();
            let lane = routes.lane.as_ref();
            let Some(Feed::Result {
                input: rt::Input::Cp(cp::Event::Record { line, .. }),
                ..
            }) = routes.control.input_for(Some(ended), lane)
            else {
                panic!("no answer")
            };
            let (port, code) = (slot as u8, if done { "0080" } else { "0180" });
            assert_eq!(line, format!("8 0 ipc{port} 8001/2 160803{code}"));
            assert!(!routes.control.waits());
        }
    }
}
