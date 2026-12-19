//! Public notices only. No process, clock, device, grant or pipe write.
use super::*;

const WORKER: u64 = 5;
const PUBLIC: u64 = 7;

fn notice(binding: Binding, kind: NoticeKind) -> Notice {
    Notice {
        binding,
        serial: None,
        operation: None,
        kind,
    }
}

fn route(c: &mut Controller, binding: Binding, kind: NoticeKind) -> Event {
    let mut batch = c.route(vec![notice(binding, kind)]);
    assert!(batch.completed.is_empty() && batch.uncertain.is_empty());
    assert_eq!(batch.events.len(), 1);
    batch.events.pop().unwrap()
}

fn bound(owner: Binding) -> (Controller, client::State) {
    let mut state = client::State::new(owner, 0).unwrap();
    let ready = format!("{} {} ready 1", owner.slot.number(), owner.generation);
    let event = state.action(owner, 0, &ready).unwrap().unwrap();
    let mut c = Controller::new(0);
    c.workers[owner.slot as usize] = Some(Worker::new(owner, WORKER));
    let start = route(&mut c, event.binding, NoticeKind::Publish(event.kind));
    assert_eq!(start.route, Route::Voice);
    // Seed only the last publicly observed epoch. The empty runtime still
    // has no provider, registration or authority to make a call.
    c.workers[owner.slot as usize].as_mut().unwrap().published = Some(PUBLIC);
    assert_eq!(c.readiness(owner), Readiness::default());
    (c, state)
}

#[test]
fn filtered_mt_has_no_mm_target_but_its_worker_loss_is_still_delivered_once() {
    // D18 ims_event returns when volte_path is absent. Lane::filter_revoked
    // can retain the final line from a call whose Incoming was never routed.
    for slot in Slot::ALL {
        let b = Binding {
            slot,
            generation: 3,
        };
        for announced in [false, true] {
            let (mut c, mut client) = bound(b);
            let mt = client.legacy(b, 1, "incoming").unwrap().unwrap();
            if announced {
                let _ = route(&mut c, b, NoticeKind::Voice(mt.kind));
            }
            let end = client.legacy(b, 2, "ended busy").unwrap().unwrap();
            let offline = EventKind::Unregistered(client::Reason::Stopped);
            let fault = EventKind::Fault(client::Fault::ChannelClosed);
            let batch = c.route(vec![
                notice(b, NoticeKind::Withdraw(offline)),
                notice(b, NoticeKind::Voice(end.kind)),
                notice(b, NoticeKind::Withdraw(fault)),
                notice(
                    b,
                    NoticeKind::Withdraw(EventKind::Exited {
                        code: Some(0),
                        signal: None,
                        planned: true,
                    }),
                ),
            ]);
            assert!(batch.completed.is_empty() && batch.uncertain.is_empty());
            assert_eq!(batch.events.len(), 3 + usize::from(announced));
            assert_eq!(batch.events[0].route, Route::Withdraw);
            if announced {
                let last = &batch.events[1];
                assert_eq!(
                    (last.route, last.registration_epoch),
                    (Route::Voice, Some(PUBLIC))
                );
                assert!(matches!(
                    &last.notice.kind,
                    NoticeKind::Voice(EventKind::Ended(cause)) if cause == "busy"
                ));
            }
            let [loss, wait] = &batch.events[1 + usize::from(announced)..] else {
                panic!("unexpected status without an MM object");
            };
            assert_eq!(c.claim_loss(loss), Ok(true));
            assert_eq!(c.claim_loss(wait), Ok(false));
            assert_eq!(c.wait_status(b, WORKER), Some((0, true)));
            assert!(!c.voice_busy());
        }
    }
}

#[test]
fn only_bound_legs_end_and_no_bare_status_can_reopen_a_completed_group() {
    // D18 multi_observe ignores an unknown closing leg. After multi_finish,
    // the same worker may offer another call, but an orphan status has no path.
    for slot in Slot::ALL {
        let b = Binding {
            slot,
            generation: 3,
        };
        let (mut c, _) = bound(b);
        let voice = |event| notice(b, NoticeKind::Voice(event));
        let leg = |state| {
            voice(EventKind::Leg {
                key: client::LegKey {
                    position: 1,
                    serial: 11,
                },
                state,
                detail: None,
            })
        };
        let batch = c.route(vec![
            voice(EventKind::Incoming(None)),
            voice(EventKind::Active),
            leg(client::LegState::Ended),
        ]);
        assert_eq!(batch.events.len(), 2);
        assert!(c.voice_busy());
        let batch = c.route(vec![
            leg(client::LegState::Active),
            leg(client::LegState::Ended),
            voice(EventKind::MultiDone),
            voice(EventKind::Active),
            voice(EventKind::Ended("busy".into())),
            voice(EventKind::Incoming(None)),
        ]);
        let [first, end, done, next] = batch.events.as_slice() else {
            panic!("orphan status escaped or a valid status was dropped");
        };
        assert!(matches!(
            first.notice.kind,
            NoticeKind::Voice(EventKind::Leg {
                state: client::LegState::Active,
                ..
            })
        ));
        assert!(matches!(
            end.notice.kind,
            NoticeKind::Voice(EventKind::Leg {
                state: client::LegState::Ended,
                ..
            })
        ));
        assert!(matches!(
            done.notice.kind,
            NoticeKind::Voice(EventKind::MultiDone)
        ));
        assert!(matches!(
            next.notice.kind,
            NoticeKind::Voice(EventKind::Incoming(None))
        ));
        assert!(batch.events.iter().all(|e| e.route == Route::Voice
            && e.notice.binding == b
            && e.registration_epoch == Some(PUBLIC)));
        assert!(batch.completed.is_empty() && batch.uncertain.is_empty());
        assert!(c.voice_busy());
    }
}

#[test]
fn loss_between_two_calls_seals_only_the_original_worker_before_delivery() {
    for (slot, other) in [(Slot::One, Slot::Two), (Slot::Two, Slot::One)] {
        let b = Binding {
            slot,
            generation: 3,
        };
        let peer = Binding { slot: other, ..b };
        for wait_first in [false, true] {
            let (mut c, mut state) = bound(b);
            let (mut sibling, _) = bound(peer);
            c.workers[other as usize] = sibling.workers[other as usize].take();
            let mt = state.legacy(b, 1, "incoming").unwrap().unwrap();
            let _ = route(&mut c, b, NoticeKind::Voice(mt.kind));
            let end = state.legacy(b, 2, "ended busy").unwrap().unwrap();
            let late = state.legacy(b, 3, "incoming").unwrap().unwrap();
            let fault = EventKind::Fault(client::Fault::ChannelClosed);
            let wait = EventKind::Exited {
                code: Some(0),
                signal: None,
                planned: true,
            };
            let (first, last) = if wait_first {
                (wait, fault)
            } else {
                (fault, wait)
            };
            let batch = c.route(vec![
                notice(b, NoticeKind::Voice(end.kind)),
                notice(b, NoticeKind::Withdraw(first)),
                notice(b, NoticeKind::Publish(EventKind::Ready)),
                notice(b, NoticeKind::Publish(EventKind::Registered)),
                notice(b, NoticeKind::Voice(late.kind)),
                notice(b, NoticeKind::Voice(EventKind::MultiDone)),
                notice(
                    b,
                    NoticeKind::Ussi(UssiEvent::Error {
                        token: 1,
                        reason: ussd::Reason::Lost,
                    }),
                ),
                notice(peer, NoticeKind::Voice(EventKind::Incoming(None))),
                notice(
                    b,
                    NoticeKind::Withdraw(EventKind::Unregistered(client::Reason::Stopped)),
                ),
            ]);
            let [terminal, loss, incoming, stale] = batch.events.as_slice() else {
                panic!("unexpected number of public notices");
            };
            assert!(
                matches!(&terminal.notice.kind, NoticeKind::Voice(EventKind::Ended(s)) if s == "busy")
            );
            assert_eq!(terminal.registration_epoch, Some(PUBLIC));
            assert_eq!((loss.notice.binding, loss.route), (b, Route::Withdraw));
            assert_eq!(
                (incoming.notice.binding, incoming.route),
                (peer, Route::Voice)
            );
            assert_eq!(stale.route, Route::Owner);
            assert_eq!(c.wait_status(b, WORKER), wait_first.then_some((0, true)));
            // A second drain may run before either consumer claims the loss.
            let next = c.route(vec![
                notice(b, NoticeKind::Voice(EventKind::Incoming(None))),
                notice(b, NoticeKind::Withdraw(last)),
            ]);
            assert_eq!(next.events.len(), 1);
            assert_eq!(c.wait_status(b, WORKER), Some((0, true)));
            assert_eq!(c.claim_loss(loss), Ok(true));
            assert_eq!(c.claim_loss(&next.events[0]), Ok(false));
            assert_eq!(c.worker(b).unwrap().dialog_epoch, None);
            assert_eq!(c.worker(peer).unwrap().dialog_epoch, Some(PUBLIC));
        }
    }
}

#[test]
fn late_ready_cannot_give_a_startup_loss_a_consumer() {
    for slot in Slot::ALL {
        let b = Binding {
            slot,
            generation: 3,
        };
        let mut c = Controller::new(0);
        c.workers[slot as usize] = Some(Worker::new(b, WORKER));
        let batch = c.route(vec![
            notice(
                b,
                NoticeKind::Withdraw(EventKind::Fault(client::Fault::StartupTimeout)),
            ),
            notice(b, NoticeKind::Publish(EventKind::Ready)),
            notice(b, NoticeKind::Voice(EventKind::Incoming(None))),
        ]);
        assert_eq!(batch.events.len(), 1);
        assert_eq!(c.claim_loss(&batch.events[0]), Ok(false));
        assert_eq!(c.wait_status(b, WORKER), None);
    }
}

#[test]
fn a_fault_with_a_command_serial_cannot_revoke_an_existing_call() {
    for slot in Slot::ALL {
        let b = Binding {
            slot,
            generation: 3,
        };
        let (mut c, _) = bound(b);
        let _ = route(&mut c, b, NoticeKind::Voice(EventKind::Incoming(None)));
        let serial = WORKER + 1;
        c.workers[slot as usize].as_mut().unwrap().last_mm = serial;
        let mut fault = notice(
            b,
            NoticeKind::Withdraw(EventKind::Fault(client::Fault::ChannelClosed)),
        );
        fault.serial = Some(serial);
        let batch = c.route(vec![fault, notice(b, NoticeKind::Voice(EventKind::Active))]);
        let [bad, active] = batch.events.as_slice() else {
            panic!("valid subsequent status lost");
        };
        assert!(matches!(
            bad.notice.kind,
            NoticeKind::Failed {
                error: Error::Stale,
                ..
            }
        ));
        assert_eq!(active.route, Route::Voice);
        assert_eq!(active.registration_epoch, Some(PUBLIC));
        assert!(c.voice_busy());
    }
}

#[test]
fn loss_after_unregister_keeps_the_anonymous_dialog_epoch_until_retirement() {
    for slot in Slot::ALL {
        let b = Binding {
            slot,
            generation: 3,
        };
        for next in [None, Some(11)] {
            for crash in [true, false] {
                let (mut c, mut state) = bound(b);
                let mt = state.legacy(b, 1, "incoming").unwrap().unwrap();
                assert!(matches!(mt.kind, EventKind::Incoming(None)));
                let mt = route(&mut c, mt.binding, NoticeKind::Voice(mt.kind));
                assert_eq!(
                    (mt.route, mt.registration_epoch),
                    (Route::Voice, Some(PUBLIC))
                );
                let gone = state.legacy(b, 2, "unregistered stopped").unwrap().unwrap();
                let gone = route(&mut c, gone.binding, NoticeKind::Withdraw(gone.kind));
                assert_eq!(gone.registration_epoch, Some(PUBLIC));
                assert!(c.voice_busy());
                c.workers[slot as usize].as_mut().unwrap().registration = next;
                let loss = if crash {
                    state
                        .legacy(b, 3, "unregistered crashed")
                        .unwrap()
                        .unwrap()
                        .kind
                } else {
                    EventKind::Exited {
                        code: None,
                        signal: Some(15),
                        planned: false,
                    }
                };
                let event = route(&mut c, b, NoticeKind::Withdraw(loss));
                assert_eq!(event.registration_epoch, Some(PUBLIC));
                assert_eq!(event.route, Route::Withdraw);
                assert_eq!(c.claim_loss(&event), Ok(true));
                assert_eq!(c.claim_loss(&event), Ok(false));
                assert_eq!(c.wait_status(b, WORKER), (!crash).then_some((-15, false)));
                assert!(!c.voice_busy());
                assert_eq!(c.readiness(b), Readiness::default());
            }
        }
    }
}

#[test]
fn late_status_from_replaced_owner_cannot_retire_a_new_anonymous_call() {
    for slot in Slot::ALL {
        let old = Binding {
            slot,
            generation: 3,
        };
        let next = Binding {
            generation: 4,
            ..old
        };
        let (_, mut previous) = bound(old);
        let (mut c, mut live) = bound(next);
        let old_mt = previous.legacy(old, 1, "incoming").unwrap().unwrap();
        let old_end = previous.legacy(old, 2, "ended remote").unwrap().unwrap();
        let mt = live.legacy(next, 1, "incoming anonymous").unwrap().unwrap();
        assert!(matches!(mt.kind, EventKind::Incoming(None)));
        let mt = route(&mut c, mt.binding, NoticeKind::Voice(mt.kind));
        assert_eq!(mt.registration_epoch, Some(PUBLIC));
        // A public line by itself grants no arrival on an empty runtime.
        assert_eq!(
            mt.check_arrival(false, Some(PUBLIC), c.readiness(next)),
            Err(Error::Stale)
        );
        assert_eq!(live.legacy(old, 2, "ended busy").err(), Some(Error::Stale));
        for event in [old_mt, old_end] {
            let batch = c.route(vec![Notice {
                binding: event.binding,
                serial: event.serial,
                operation: None,
                kind: NoticeKind::Voice(event.kind),
            }]);
            assert!(batch.events.is_empty() && batch.completed.is_empty());
        }
        assert!(live.legacy(next, 2, "incoming").unwrap().is_none());
        assert!(live.legacy(next, 3, "out 11 active").unwrap().is_none());
        assert!(live.legacy(next, 4, "out 11 ended busy").unwrap().is_none());
        assert!(live.owns_voice() && c.voice_busy());
        let end = live.legacy(next, 5, "ended other").unwrap().unwrap();
        let end = route(&mut c, next, NoticeKind::Voice(end.kind));
        assert_eq!(end.registration_epoch, Some(PUBLIC));
        assert!(!live.owns_voice() && !c.voice_busy());
    }
}

#[test]
fn invalid_status_is_not_a_wait_and_an_actual_exit_cannot_repeat_the_loss() {
    for slot in Slot::ALL {
        let b = Binding {
            slot,
            generation: 3,
        };
        let (mut c, mut state) = bound(b);
        let mt = state.legacy(b, 1, "incoming").unwrap().unwrap();
        let _ = route(&mut c, b, NoticeKind::Voice(mt.kind));
        assert_eq!(state.legacy(b, 2, "unknown").err(), Some(Error::Protocol));
        let exit = |code| {
            NoticeKind::Withdraw(EventKind::Exited {
                code,
                signal: None,
                planned: false,
            })
        };
        let unknown = route(&mut c, b, exit(None));
        assert_eq!(unknown.route, Route::Owner);
        assert!(matches!(
            unknown.notice.kind,
            NoticeKind::Failed {
                stage: a22x_ims_runtime::Stage::Worker,
                error: Error::Stale
            }
        ));
        assert_eq!(c.claim_loss(&unknown), Err(Error::Protocol));
        assert!(c.voice_busy() && !c.reaped());
        assert_eq!(c.wait_status(b, WORKER), None);
        let fault = NoticeKind::Withdraw(EventKind::Fault(client::Fault::InvalidMessage));
        let lost = route(&mut c, b, fault);
        assert_eq!(c.claim_loss(&lost), Ok(true));
        assert_eq!(c.wait_status(b, WORKER), None);
        let waited = route(&mut c, b, exit(Some(23)));
        assert_eq!(waited.route, Route::Owner);
        assert_eq!(c.wait_status(b, WORKER), Some((23, false)));
        assert_eq!(c.claim_loss(&lost), Ok(false));
        assert!(!c.voice_busy());
    }
}

// The pipe key and the MM serial are deliberately different. Exercise the
// same receipt bookkeeping as submit without opening a command pipe.
fn receipt(
    c: &mut Controller,
    binding: Binding,
    serial: u64,
    write: VoiceWrite,
    delivery: Delivery,
) {
    let value = Receipt {
        key: Key {
            binding,
            serial: serial - WORKER,
        },
        serial: Some(serial),
        delivery,
    };
    c.remember(value, write);
    let update = c.local(binding, serial, value).unwrap();
    assert!(update.events.is_empty());
    assert_eq!(update.completed.len(), 1);
    assert_eq!(update.completed[0].result, ResultOf::Pipe(delivery));
}

#[test]
fn done_before_first_leg_requires_this_dials_active_and_written_hangup() {
    // D18 multi_observe's early done exception covers both arrival orders.
    let dial = WORKER + 1;
    let other = dial + 1;
    let release = other + 1;
    for slot in Slot::ALL {
        let b = Binding {
            slot,
            generation: 3,
        };
        let active = |serial| Notice {
            serial,
            ..notice(
                b,
                NoticeKind::Voice(EventKind::Outgoing {
                    dial,
                    event: client::CallEvent::Active,
                }),
            )
        };
        let done = |serial| Notice {
            serial,
            ..notice(b, NoticeKind::Voice(EventKind::MultiDone))
        };
        for release_first in [true, false] {
            for delivery in [Delivery::Written, Delivery::Unknown] {
                let (mut c, _) = bound(b);
                receipt(&mut c, b, dial, VoiceWrite::Dial, Delivery::Written);
                receipt(&mut c, b, other, VoiceWrite::Other, Delivery::Written);
                if release_first {
                    receipt(&mut c, b, release, VoiceWrite::Hangup, delivery);
                }
                let stale = c.route(vec![
                    active(None),
                    active(Some(other)),
                    notice(
                        b,
                        NoticeKind::Voice(EventKind::Leg {
                            key: client::LegKey {
                                position: 1,
                                serial: 11,
                            },
                            state: client::LegState::Active,
                            detail: None,
                        }),
                    ),
                    done(None),
                ]);
                assert!(stale.events.is_empty());
                assert!(c.voice_busy());
                let started = c.route(vec![active(Some(dial))]);
                assert_eq!(started.events.len(), 1);
                if !release_first {
                    assert!(c.route(vec![done(None)]).events.is_empty());
                    receipt(&mut c, b, release, VoiceWrite::Hangup, delivery);
                }
                assert!(c.route(vec![done(Some(other))]).events.is_empty());
                let terminal = c.route(vec![done(None)]);
                assert!(terminal.completed.is_empty() && terminal.uncertain.is_empty());
                if delivery == Delivery::Written {
                    assert_eq!(terminal.events.len(), 1);
                    assert_eq!(terminal.events[0].registration_epoch, Some(PUBLIC));
                    assert!(!c.voice_busy());
                } else {
                    assert!(terminal.events.is_empty());
                    assert!(c.voice_busy());
                }
            }
        }
    }
}

#[test]
fn delayed_in_range_status_cannot_retire_a_second_dial_or_incoming_call() {
    use client::CallEvent as Call;
    for slot in Slot::ALL {
        let b = Binding {
            slot,
            generation: 3,
        };
        let (mut c, _) = bound(b);
        let out = |dial, event| Notice {
            binding: b,
            serial: Some(dial),
            operation: None,
            kind: NoticeKind::Voice(EventKind::Outgoing { dial, event }),
        };
        let old = WORKER + 1;
        let next = old + 1;
        receipt(&mut c, b, old, VoiceWrite::Dial, Delivery::Written);
        let done = c.route(vec![out(old, Call::Ended("remote".into()))]);
        assert_eq!(done.events.len(), 1);
        assert!(!c.voice_busy());
        receipt(&mut c, b, next, VoiceWrite::Dial, Delivery::Written);
        let update = c.route(vec![
            out(old, Call::Active),
            out(old, Call::Ended("busy".into())),
            out(old, Call::Fallback(client::Fallback::IncomingCollision)),
            notice(b, NoticeKind::Voice(EventKind::Ended("remote".into()))),
            out(next, Call::Ringing),
        ]);
        let [ringing] = update.events.as_slice() else {
            panic!("stale dial escaped")
        };
        assert_eq!(
            (
                ringing.route,
                ringing.notice.serial,
                ringing.registration_epoch
            ),
            (Route::Voice, Some(next), Some(PUBLIC))
        );
        assert!(c.voice_busy());
        let update = c.route(vec![
            out(next, Call::Ended("remote".into())),
            notice(b, NoticeKind::Voice(EventKind::Incoming(None))),
            out(next, Call::Ended("local".into())),
        ]);
        assert_eq!(update.events.len(), 2);
        assert!(matches!(
            update.events[1].notice.kind,
            NoticeKind::Voice(EventKind::Incoming(None))
        ));
        assert!(c.voice_busy());
        let _ = route(
            &mut c,
            b,
            NoticeKind::Voice(EventKind::Ended("remote".into())),
        );
        assert!(!c.voice_busy());
    }
}

#[test]
fn only_written_dial_can_handoff_and_only_multi_done_releases_the_group() {
    use client::CallEvent as Call;
    for slot in Slot::ALL {
        let b = Binding {
            slot,
            generation: 3,
        };
        let dial = WORKER + 1;
        let out = |event| Notice {
            binding: b,
            serial: Some(dial),
            operation: None,
            kind: NoticeKind::Voice(EventKind::Outgoing { dial, event }),
        };
        let leg = |state| {
            notice(
                b,
                NoticeKind::Voice(EventKind::Leg {
                    key: client::LegKey {
                        position: 1,
                        serial: 11,
                    },
                    state,
                    detail: None,
                }),
            )
        };
        let (mut lost, _) = bound(b);
        receipt(&mut lost, b, dial, VoiceWrite::Dial, Delivery::Unknown);
        assert!(lost.route(vec![out(Call::Active)]).events.is_empty());
        assert!(lost.worker(b).unwrap().voice_key.is_none());

        let (mut c, _) = bound(b);
        receipt(&mut c, b, dial, VoiceWrite::Dial, Delivery::Written);
        let start = c.route(vec![out(Call::Active), leg(client::LegState::Active)]);
        assert_eq!(start.events.len(), 2);
        let group = c.route(vec![
            out(Call::Ended("local".into())),
            leg(client::LegState::Ended),
            notice(b, NoticeKind::Voice(EventKind::Ended("remote".into()))),
        ]);
        assert_eq!(group.events.len(), 1);
        assert!(matches!(
            group.events[0].notice.kind,
            NoticeKind::Voice(EventKind::Leg { .. })
        ));
        assert!(c.voice_busy());
        let _ = route(&mut c, b, NoticeKind::Voice(EventKind::MultiDone));
        assert!(!c.voice_busy());
        assert!(c.worker(b).unwrap().voice_key.is_none());
        let late = c.route(vec![
            leg(client::LegState::Active),
            notice(b, NoticeKind::Voice(EventKind::MultiDone)),
            leg(client::LegState::Active),
            notice(b, NoticeKind::Voice(EventKind::Incoming(None))),
        ]);
        assert_eq!(late.events.len(), 1);
        assert!(matches!(
            late.events[0].notice.kind,
            NoticeKind::Voice(EventKind::Incoming(None))
        ));
        let _ = route(
            &mut c,
            b,
            NoticeKind::Voice(EventKind::Ended("remote".into())),
        );
        assert!(!c.voice_busy());

        receipt(&mut c, b, dial + 1, VoiceWrite::Dial, Delivery::Written);
        let _ = route(
            &mut c,
            b,
            NoticeKind::Withdraw(EventKind::Fault(client::Fault::ChannelClosed)),
        );
        assert!(!c.voice_busy());
        assert!(c.worker(b).unwrap().voice_key.is_none());
    }
}

#[test]
fn original_dial_survives_status_updates_and_uses_its_own_final_cause() {
    use client::mm::{transition, CallState::*, Transition};
    use client::{CallEvent as Call, Fallback};
    const DIAL: u64 = WORKER + 1;
    const RELEASE: u64 = DIAL + 1;
    for slot in Slot::ALL {
        let b = Binding {
            slot,
            generation: 3,
        };
        // Model the public notices for an existing dial, with a separate
        // serial for its local release. No Dial or Hangup is submitted.
        let opened = || {
            let (mut c, _) = bound(b);
            receipt(&mut c, b, DIAL, VoiceWrite::Dial, Delivery::Written);
            receipt(&mut c, b, RELEASE, VoiceWrite::Hangup, Delivery::Written);
            c
        };
        let line = |dial, serial, event| Notice {
            binding: b,
            serial: Some(serial),
            operation: None,
            kind: NoticeKind::Voice(EventKind::Outgoing { dial, event }),
        };
        let status = |c: &mut Controller, serial, event, phase, eligible| {
            let mut batch = c.route(vec![line(DIAL, serial, event)]);
            assert!(batch.completed.is_empty() && batch.uncertain.is_empty());
            let event = batch.events.pop().unwrap();
            assert!(batch.events.is_empty());
            assert_eq!(event.route, Route::Voice);
            assert_eq!(event.registration_epoch, Some(PUBLIC));
            assert_eq!(event.notice.serial, Some(serial));
            let NoticeKind::Voice(kind @ EventKind::Outgoing { dial: DIAL, .. }) =
                event.notice.kind
            else {
                panic!("unexpected voice attribution")
            };
            transition(&kind, phase, eligible)
        };
        for (detail, reason) in [
            ("busy", 5),
            ("declined", 5),
            ("failed-media", 6),
            ("other", 4),
        ] {
            let mut c = opened();
            for stale in [WORKER, RELEASE + 1] {
                let batch = c.route(vec![line(stale, DIAL, Call::Ended("remote".into()))]);
                assert_eq!(batch.events[0].route, Route::Owner);
                assert!(matches!(
                    batch.events[0].notice.kind,
                    NoticeKind::Failed { .. }
                ));
                assert!(c.voice_busy());
            }
            assert_eq!(status(&mut c, DIAL, Call::Progress, Dialing, true), None);
            let ring = status(&mut c, DIAL, Call::Ringing, Dialing, false).unwrap();
            assert_eq!(ring.publication(), Some((Alerting, 1)));
            let active = status(&mut c, DIAL, Call::Active, Alerting, false).unwrap();
            assert_eq!(active.publication(), Some((Active, 3)));
            assert!(c.voice_busy());
            let end = Call::Ended(detail.into());
            let result = status(&mut c, RELEASE, end, Active, false).unwrap();
            assert_eq!(result.publication(), Some((Ended, reason)));
            assert!(!c.voice_busy());
        }
        for reason in [
            Fallback::NotRegistered,
            Fallback::NotFullNumber,
            Fallback::IncomingCollision,
        ] {
            for eligible in [false, true] {
                let mut c = opened();
                let fallback = Call::Fallback(reason);
                let result = status(&mut c, DIAL, fallback, Dialing, eligible).unwrap();
                if eligible {
                    assert_eq!(result, Transition::Candidate(reason));
                } else {
                    assert_eq!(result.publication(), Some((Ended, 6)));
                }
                assert!(!c.voice_busy());
            }
        }
    }
}
