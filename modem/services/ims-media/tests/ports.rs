#[allow(dead_code)]
#[path = "../../ims-dispatch/tests/support/mod.rs"]
mod harness;
mod support;

use a22x_ims_media::{
    cp::{self, Slot},
    dispatch::{self, adapters, client, Feedback, Input, Output, Transmission, VoiceReport},
    multi::{Delivery, Media},
    Action, Binding, Completion, Error, Group, Local, Port, Ports, Route, Ticket,
};
use client::{EventKind, Voice};
use std::collections::VecDeque;
use support::{config, plans, Effect, Inject, Synthetic};

const EPOCH: u64 = 3;
const DIALOG: u64 = 19;

fn owner() -> Binding {
    plans::owner(Slot::One)
}

#[test]
fn pending_handoff_binds_once_and_preserves_leg_ceiling() {
    for slot in [Slot::One, Slot::Two] {
        let binding = plans::owner(slot);
        let profile = plans::profile(slot, 7);
        let (mut owner, log) = Synthetic::new(binding, EPOCH, 0);
        let mut port = Local::new(binding, EPOCH, &mut owner).unwrap();
        let mut g = port.attach(config(), &profile).unwrap();
        assert!(g.group(binding, EPOCH, DIALOG).is_none());
        assert!(matches!(
            g.group_config(binding, EPOCH, DIALOG, 0),
            Err(Error::Stale)
        ));
        log.borrow_mut().scope.dialog = DIALOG;
        let old = Binding {
            generation: binding.generation + 1,
            ..binding
        };
        for (b, e, d) in [
            (old, EPOCH, DIALOG),
            (binding, EPOCH + 1, DIALOG),
            (binding, EPOCH, 0),
            (binding, EPOCH, DIALOG + 1),
        ] {
            assert!(matches!(g.group_config(b, e, d, 11), Err(Error::Stale)));
        }
        assert!(matches!(
            g.group_config(binding, EPOCH, DIALOG, u64::MAX),
            Err(Error::TooMany)
        ));
        let handoff = Ports::group_config(&mut g, binding, EPOCH, DIALOG, 11).unwrap();
        assert_eq!(handoff.last_serial, 11);
        assert_eq!(handoff.path.me, plans::LOCAL);
        assert_eq!(g.scope(), log.borrow().scope);
        assert!(matches!(
            g.group_config(binding, EPOCH, DIALOG, 12),
            Err(Error::InProgress)
        ));
        assert!(g.group(old, EPOCH, DIALOG).is_none());
        assert!(g.group(binding, EPOCH + 1, DIALOG).is_none());
        assert!(g.group(binding, EPOCH, DIALOG + 1).is_none());
        assert!(Ports::group(&mut g, binding, EPOCH, DIALOG).is_some());
        assert!(log.borrow().keys.is_empty());
    }
}

#[test]
fn invalid_owner_profile_or_path_never_reserves() {
    let b = owner();
    let (mut events, log) = Synthetic::new(b, EPOCH, DIALOG);
    assert!(matches!(Local::new(b, 0, &mut events), Err(Error::Stale)));
    assert!(matches!(
        Local::new(b, EPOCH + 1, &mut events),
        Err(Error::Stale)
    ));
    assert!(matches!(
        Local::new(plans::owner(Slot::Two), EPOCH, &mut events),
        Err(Error::Stale)
    ));
    let mut port = Local::new(b, EPOCH, &mut events).unwrap();
    let profile = plans::profile(b.slot, 3);
    let other = plans::profile(Slot::Two, 3);
    assert!(matches!(
        Group::new(b, EPOCH, 0, config(), &profile, &mut port),
        Err(Error::Stale)
    ));
    assert!(matches!(
        Group::new(b, EPOCH, DIALOG + 1, config(), &profile, &mut port),
        Err(Error::Stale)
    ));
    assert!(matches!(
        Group::new(b, EPOCH, DIALOG, config(), &other, &mut port),
        Err(Error::Stale)
    ));
    for index in 0..5 {
        let mut cfg = config();
        match index {
            0 => cfg.pc = 0,
            1 => cfg.contact.clear(),
            2 => cfg.server.push_str("\r\nUnexpected"),
            3 => cfg.me = "::1".parse().unwrap(),
            // IPv4 has its mapped form here, and the same limits.
            _ => cfg.me = "::ffff:127.0.0.1".parse().unwrap(),
        }
        assert!(matches!(
            Group::new(b, EPOCH, DIALOG, cfg, &profile, &mut port),
            Err(Error::InvalidArgs)
        ));
    }
    assert!(log.borrow().keys.is_empty());
}

#[test]
fn signal_unknown_is_sticky_but_independent_cleanup_runs() {
    for fault in [Inject::Stale, Inject::Unknown] {
        let b = owner();
        let (mut events, log) = Synthetic::new(b, EPOCH, DIALOG);
        let mut port = Local::new(b, EPOCH, &mut events).unwrap();
        let profile = plans::profile(b.slot, 3);
        let mut g = Group::new(b, EPOCH, DIALOG, config(), &profile, &mut port).unwrap();
        g.group_config(b, EPOCH, DIALOG, 0).unwrap();
        log.borrow_mut().fail = fault;
        let io = g.group(b, EPOCH, DIALOG).unwrap();
        assert_eq!(io.send("synthetic"), Delivery::Unknown);
        assert_eq!(io.answer("duplicate"), Delivery::Unknown);
        assert_eq!(io.replay("duplicate"), Delivery::Unknown);
        assert!(io.release());
        assert!(io.release());
        io.clear_call_list();
        io.clear_call_list();
        assert!(g.blocked());
        let t = log.borrow();
        assert_eq!(t.keys.len(), 3);
        assert_eq!(t.keys[0].action, Action::Packet(Route::Send));
        assert_eq!(t.keys[1].action, Action::Media);
        assert_eq!(t.keys[2].action, Action::Media);
    }
}

#[test]
fn changed_epoch_cannot_consume_the_next_owners_data() {
    let b = owner();
    let (mut events, log) = Synthetic::new(b, EPOCH, DIALOG);
    let mut port = Local::new(b, EPOCH, &mut events).unwrap();
    let profile = plans::profile(b.slot, 3);
    let mut g = Group::new(b, EPOCH, DIALOG, config(), &profile, &mut port).unwrap();
    g.group_config(b, EPOCH, DIALOG, 10).unwrap();
    let io = g.group(b, EPOCH, DIALOG).unwrap();
    log.borrow_mut().fail = Inject::Changed;
    assert_eq!(io.replay("synthetic"), Delivery::Unknown);
    log.borrow_mut().queued = Some((0, "synthetic".into()));
    assert!(io.binding_loss());
    assert!(io.queued_cancel("old").is_none());
    assert!(!io.release());
    assert!(g.blocked());
    assert_eq!(g.fault().unwrap().error, Error::Stale);
    assert!(log.borrow().queued.is_some());
    assert_eq!(log.borrow().effects.len(), 1);
}

#[test]
fn late_or_incomplete_media_result_cannot_restart_or_release_twice() {
    for fault in [
        Inject::Stale,
        Inject::Changed,
        Inject::Unknown,
        Inject::Pending,
        Inject::Timeout,
        Inject::Partial,
        Inject::Refuse,
    ] {
        let b = owner();
        let (mut events, log) = Synthetic::new(b, EPOCH, DIALOG);
        let mut port = Local::new(b, EPOCH, &mut events).unwrap();
        let profile = plans::profile(b.slot, 3);
        let mut g = Group::new(b, EPOCH, DIALOG, config(), &profile, &mut port).unwrap();
        g.group_config(b, EPOCH, DIALOG, 0).unwrap();
        log.borrow_mut().fail = fault;
        assert!(!g.group(b, EPOCH, DIALOG).unwrap().release());
        let io = g.group(b, EPOCH, DIALOG).unwrap();
        assert!(!io.release());
        assert!(!io.acquire(Media {
            number: "0000",
            incoming: false,
            remote: plans::PEER.0,
            port: plans::PEER.1,
            body: plans::NB
        }));
        io.clear_call_list();
        assert!(g.blocked());
        let failure = g.fault().unwrap();
        assert_eq!(failure.ticket.unwrap().serial, 1);
        assert_eq!(failure.uncertain, fault != Inject::Refuse);
        assert_eq!(log.borrow().effects.len(), 1);
    }
}

#[test]
fn final_clear_failure_remains_observable_without_duplicate_cleanup() {
    let b = owner();
    let (mut events, log) = Synthetic::new(b, EPOCH, DIALOG);
    let mut port = Local::new(b, EPOCH, &mut events).unwrap();
    let profile = plans::profile(b.slot, 3);
    let mut g = Group::new(b, EPOCH, DIALOG, config(), &profile, &mut port).unwrap();
    g.group_config(b, EPOCH, DIALOG, 1).unwrap();
    let io = g.group(b, EPOCH, DIALOG).unwrap();
    assert!(io.release());
    log.borrow_mut().fail = Inject::Pending;
    io.clear_call_list();
    io.clear_call_list();
    let failure = g.fault().unwrap();
    assert_eq!(failure.error, Error::InProgress);
    assert!(failure.uncertain && g.blocked());
    assert_eq!(failure.ticket.unwrap().serial, 2);
    assert_eq!(log.borrow().effects.len(), 2);
}

#[test]
fn only_reserved_media_ticket_can_be_submitted_once() {
    let b = owner();
    let (mut events, log) = Synthetic::new(b, EPOCH, DIALOG);
    let mut port = Local::new(b, EPOCH, &mut events).unwrap();
    log.borrow_mut().fail = Inject::Reserve;
    assert_eq!(port.reserve(), Err(Error::Rejected));
    log.borrow_mut().fail = Inject::None;
    assert_eq!(port.reserve(), Ok(1));
    assert_eq!(port.reserve(), Err(Error::InProgress));
    let ticket = Ticket {
        binding: b,
        dialog: DIALOG,
        serial: 1,
    };
    let plan = || cp::call_list("", None, false).unwrap();
    assert!(matches!(
        port.submit(ticket, plan()),
        Completion::Complete { .. }
    ));
    assert!(matches!(
        port.submit(ticket, plan()),
        Completion::Failed {
            error: Error::Stale,
            ..
        }
    ));
    log.borrow_mut().fail = Inject::Duplicate;
    assert_eq!(port.reserve(), Err(Error::Stale));
    log.borrow_mut().fail = Inject::None;
    assert_eq!(port.reserve(), Ok(2));
    assert!(matches!(
        port.submit(ticket, plan()),
        Completion::Failed {
            error: Error::Stale,
            ..
        }
    ));
    assert_eq!(port.reserve(), Err(Error::WrongState));
    assert_eq!(log.borrow().effects.len(), 1);
}

#[test]
fn sip_routes_have_independent_reserved_keys_and_no_implicit_retry() {
    let b = owner();
    let (mut events, log) = Synthetic::new(b, EPOCH, DIALOG);
    let mut port = Local::new(b, EPOCH, &mut events).unwrap();
    log.borrow_mut().fail = Inject::Reserve;
    assert_eq!(port.packet(Route::Send, "unused"), Delivery::Refused);
    assert!(log.borrow().effects.is_empty());
    log.borrow_mut().fail = Inject::Refuse;
    assert_eq!(port.packet(Route::Send, "request"), Delivery::Refused);
    assert_eq!(port.packet(Route::Answer, "answer"), Delivery::Sent);
    assert_eq!(port.packet(Route::Replay, "replay"), Delivery::Sent);
    log.borrow_mut().fail = Inject::Duplicate;
    assert_eq!(port.packet(Route::Send, "old serial"), Delivery::Unknown);
    assert_eq!(port.packet(Route::Send, "blocked"), Delivery::Unknown);
    let t = log.borrow();
    assert_eq!(t.effects.len(), 3);
    for (i, route) in [Route::Send, Route::Answer, Route::Replay]
        .into_iter()
        .enumerate()
    {
        assert_eq!(t.keys[i].action, Action::Packet(route));
        assert_eq!(t.keys[i].serial, i as u64 + 1);
    }
}

fn accepted(invite: &str) -> String {
    use adapters::sip::header;
    let offer = invite.split_once("\r\n\r\n").unwrap().1;
    let body = adapters::voice::answer_sdp(plans::PEER.0, 10, offer).unwrap();
    format!("SIP/2.0 200 OK\r\nVia: {}\r\nFrom: {}\r\nTo: {};tag=remote\r\nCall-ID: {}\r\nCSeq: 1 INVITE\r\nContact: <sip:remote@[2001:db8::2]:5081>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}",header(invite,"Via"),header(invite,"From"),header(invite,"To"),header(invite,"Call-ID"),body.len())
}

#[test]
fn dispatcher_transfers_primary_without_restarting_it_then_closes_once() {
    for slot in [Slot::One, Slot::Two] {
        let b = Binding {
            slot,
            generation: 7,
        };
        let mut t = harness::Test::new(b);
        t.online();
        let expected = 100 + u64::from(slot.number());
        t.port.version = expected;
        let mut version_seen = false;
        let mut work: VecDeque<_> = t
            .worker(EventKind::Voice {
                dialog: 1,
                action: Voice::Dial {
                    number: "+12025550123".into(),
                    multi: true,
                },
            })
            .into();
        let path = t.port.group_config(b, 1, 1, 0).unwrap().path;
        let profile = t
            .port
            .outgoing(b, 1, 1, "+12025550123", true)
            .unwrap()
            .profile;
        let (mut owner, log) = Synthetic::new(b, 1, 1);
        let mut local = Local::new(b, 1, &mut owner).unwrap();
        let mut g = local.attach(path, &profile).unwrap();
        let mut step = |t: &mut harness::Test, input: Input<'_>| {
            log.borrow_mut().now = t.now;
            t.d.step(b, t.now, 5000, input, &mut g).unwrap()
        };
        let mut active = false;
        let mut transferred = false;
        let mut sound = Vec::new();
        for _ in 0..96 {
            let Some(output) = work.pop_front() else {
                t.now = t.d.deadline_ns().unwrap();
                work.extend(step(&mut t, Input::Tick));
                continue;
            };
            match output {
                Output::ControlReceipt { report, .. } => assert!(report.all_ok()),
                Output::Cp(intent) => {
                    let token = intent.token;
                    let before_seq = t.seq;
                    work.extend(step(
                        &mut t,
                        Input::Cp(cp::Event::Sent { token, before_seq }),
                    ));
                    match intent.wait {
                        cp::Wait::Verdict { .. } => {
                            t.seq += 1;
                            let line = harness::record(&intent, t.seq, true);
                            work.extend(step(
                                &mut t,
                                Input::Cp(cp::Event::Record { token, line: &line }),
                            ));
                        }
                        cp::Wait::Delay => {
                            t.now += 50_000_000;
                            work.extend(step(&mut t, Input::Tick));
                        }
                        cp::Wait::Immediate => {}
                    }
                }
                Output::Observe {
                    value: Feedback::Inviting { dialog: 1 },
                    ..
                } => {
                    work.extend(step(
                        &mut t,
                        harness::event(b, EventKind::Permit { dialog: 1 }),
                    ));
                }
                Output::Send {
                    key,
                    transmission: Transmission::Packet { text, .. },
                    ..
                } => {
                    if text.starts_with("INVITE ") {
                        work.extend(step(
                            &mut t,
                            Input::Packet {
                                epoch: 1,
                                text: &accepted(&text),
                            },
                        ));
                    }
                    work.extend(step(
                        &mut t,
                        Input::Delivery {
                            key,
                            outcome: dispatch::Outcome::Confirmed,
                        },
                    ));
                }
                Output::Observe {
                    value:
                        Feedback::Voice {
                            dialog: 1,
                            report: VoiceReport::Active,
                        },
                    ..
                } => active = true,
                Output::SdpVersion {
                    binding,
                    dialog: 1,
                    version,
                } => {
                    assert!(active && !version_seen);
                    assert_eq!((binding, version), (b, expected));
                    version_seen = true;
                }
                Output::Observe {
                    value:
                        Feedback::Voice {
                            dialog: 1,
                            report:
                                VoiceReport::Leg {
                                    key,
                                    state: client::LegState::Active,
                                    ..
                                },
                        },
                    ..
                } => {
                    assert!(active && version_seen);
                    assert_eq!(key.serial, 1);
                    transferred = true;
                    break;
                }
                // The transfer to the group keeps the running channel.
                Output::Publish(client::Event {
                    kind: EventKind::Media(flow),
                    binding,
                    serial: None,
                }) => {
                    assert_eq!(binding, b);
                    sound.push(flow);
                }
                Output::Declined(failure) => panic!("handoff failed {failure:?}"),
                _ => panic!("unexpected handoff output"),
            }
        }
        assert!(transferred);
        assert!(matches!(
            sound[..],
            [
                client::MediaFlow::Changing,
                client::MediaFlow::Running(Some(8000 | 16000))
            ]
        ));
        // The triggering CP receipt follows the dialog events in this batch.
        assert_eq!(work.len(), 1);
        assert!(
            matches!(work.front(), Some(Output::ControlReceipt { key, report }) if key.binding == b && report.all_ok())
        );
        assert!(log.borrow().keys.is_empty());
        let final_batch = step(
            &mut t,
            harness::event(
                b,
                EventKind::Voice {
                    dialog: 1,
                    action: Voice::Multi("drop-all".into()),
                },
            ),
        );
        assert!(final_batch.iter().any(|o| matches!(
            o,
            Output::Observe {
                value: Feedback::Voice {
                    report: VoiceReport::MultiDone,
                    ..
                },
                ..
            }
        )));
        assert!(!final_batch
            .iter()
            .any(|o| matches!(o, Output::SdpVersion { .. })));
        assert!(g.fault().is_none());
        let t = log.borrow();
        assert_eq!(t.keys.len(), 3);
        assert!(matches!(&t.effects[0],Effect::Packet(Route::Send,p) if p.starts_with("BYE ")));
        assert!(
            matches!(&t.effects[1],Effect::Plan(p) if p.len()==3 && p[0].0==cp::Command::Media)
        );
        assert!(
            matches!(&t.effects[2],Effect::Plan(p) if p.len()==1 && p[0].0==cp::Command::CallList)
        );
    }
}
