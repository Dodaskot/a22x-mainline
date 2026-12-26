//! Opt-in sealed worker. Only inherited pipes and an empty marker directory.
//! The service-side controller has no hardware transport, bus, or SIP owner.
use super::super::{
    clocks,
    ims_adapter::{Completion, ResultOf, Route},
    ims_pump::{Journal, Owner, Stamp},
    ims_scheduler::{self as sched, Scheduler},
};
use super::*;
use crate::transport::Attempt;
use a22x_ims_runtime as rt;
use a22x_telephony::subscription::{Line, LineState, Selection};
use std::{
    fs::{DirBuilder, File},
    num::NonZeroU32,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::PathBuf,
    time::{Duration, Instant},
};

struct Log {
    old: Binding,
    retired: Option<(Binding, u64)>,
    stale: usize,
    completed: usize,
}

impl sched::Transport for Log {
    fn input(&mut self) -> Result<Option<sched::Feed<'_>>> {
        Ok(None)
    }
    fn handoff(&mut self, _: sched::Dispatch) -> sched::Handoff {
        panic!("no session can reach the external owner")
    }
    fn record(&mut self, r: sched::Record) {
        match r {
            sched::Record::Rejected(s, e) => {
                assert_eq!(
                    (s.route, s.binding, s.worker_epoch, e),
                    (Route::Withdraw, self.old, 1, Error::Stale)
                );
                self.stale += 1;
            }
            sched::Record::Complete(c) => {
                assert_eq!(c.worker_epoch, 1);
                assert!(matches!(c.operation,rt::Operation::Pipe(k) if k.binding == self.old));
                self.completed += 1;
            }
            sched::Record::Notice(e) => {
                assert_eq!((e.worker_epoch, e.notice.binding), (1, self.old));
                match e.notice.kind {
                    rt::NoticeKind::Withdraw(rt::EventKind::Exited {
                        code,
                        signal,
                        planned,
                    }) => {
                        assert_eq!(e.route, Route::Owner);
                        assert!(e.notice.serial.is_none() && e.notice.operation.is_none());
                        assert_eq!((code, signal, planned), (Some(0), None, true));
                        let process = (e.notice.binding, e.worker_epoch);
                        assert_eq!(self.retired.replace(process), None, "duplicate wait result");
                    }
                    rt::NoticeKind::Failed { error, .. } => panic!("worker failed {error:?}"),
                    _ => {}
                }
            }
            sched::Record::Unknown(_) => panic!("unexpected handoff"),
        }
    }
}

fn config(slot: Slot, step: u8) -> rt::Config {
    let dir = PathBuf::from(std::env::var_os("TMPDIR").expect("isolated synthetic TMPDIR"));
    let md = dir.symlink_metadata().unwrap();
    assert!(dir.is_absolute() && md.is_dir());
    assert_eq!((md.mode() & 0o7777, md.uid(), md.gid()), (0o700, 0, 0));
    let path = dir.join(format!(
        "live-{}-{}-{}",
        std::process::id(),
        slot.number(),
        step
    ));
    DirBuilder::new().mode(0o700).create(&path).unwrap();
    let hex = std::env::var("A22X_TEST_DIGEST").unwrap();
    assert_eq!(hex.len(), 64);
    rt::Config {
        worker: File::open(std::env::var_os("A22X_TEST_WORKER").unwrap()).unwrap(),
        digest: std::array::from_fn(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()),
        marker_dir: File::open(path).unwrap(),
        wake: false,
    }
}

fn expect(s: &mut Scheduler, binding: Binding, serial: u64, kind: rt::Kind) {
    let marker = Attempt::fixture((9_u64 << 32) + serial, binding, serial, 0);
    s.journal_mut()
        .expect(
            rt::Attempt {
                binding,
                serial,
                kind,
            },
            marker,
        )
        .unwrap();
}

fn break_queue(s: &mut Scheduler, owner: Binding) {
    let stamp = Stamp {
        binding: owner,
        worker_epoch: 1,
        registration_epoch: None,
        operation: None,
        serial: None,
        route: Route::Owner,
    };
    for _ in 0..=256 {
        s.owner(&mut (), [None; 2]).reject(stamp, Error::Stale);
    }
    assert!(s.fault());
}

#[test]
fn owner_fault_seals_an_empty_controller_without_permitting_a_new_attach() {
    let mut work = Work::new(None);
    let mut b = Backend::new(NonZeroU32::new(1).unwrap());
    let mut scheduler = Scheduler::default();
    assert_eq!(work.ims_drain_failed(&mut b, &mut scheduler), Ok(false));
    let old = Binding {
        slot: Slot::One,
        generation: 1,
    };
    break_queue(&mut scheduler, old);
    assert_eq!(
        work.ims_drain_failed(&mut b, &mut scheduler),
        Err(Error::Aborted)
    );
    assert!(scheduler.fault() && !scheduler.idle(&work));
    assert!(!work.failed_ims_reaped(old));
    assert!(matches!(work.ims_process(), Err(Error::Aborted)));
    for slot in Slot::ALL {
        let next = Binding {
            slot,
            generation: 2,
        };
        let demand = rt::Demand {
            selected: true,
            switch_on: true,
            sim_ready: true,
            sim2_ready: true,
            ..Default::default()
        };
        assert_eq!(work.ims.decision(next, demand), Ok(rt::Decision::Disabled));
        assert!(!work.ims_reader_available(next));
    }
}

#[test]
fn owner_fence_survives_without_a_controller_snapshot_or_queue_overflow() {
    for slot in Slot::ALL {
        let binding = Binding {
            slot,
            generation: 1,
        };
        let key = rt::Key { binding, serial: 2 };
        for pipe in [false, true] {
            let mut work = Work::new(None);
            let mut b = Backend::new(NonZeroU32::new(1).unwrap());
            let mut scheduler = Scheduler::default();
            if pipe {
                scheduler.owner(&mut (), [None; 2]).complete(Completion {
                    worker_epoch: 1,
                    operation: rt::Operation::Pipe(key),
                    serial: Some(3),
                    result: ResultOf::Pipe(rt::Delivery::Unknown),
                });
            } else {
                scheduler.owner(&mut (), [None; 2]).doubts(&[rt::Doubt {
                    key,
                    space: rt::Space::Dispatch,
                    serial: None,
                }]);
            }
            assert!(work.ims.uncertain(slot).is_none());
            assert!(scheduler.queue().uncertain() && !scheduler.fault());
            assert_eq!(
                work.ims_drain_failed(&mut b, &mut scheduler),
                Err(Error::Aborted)
            );
            assert!(scheduler.queue().uncertain());
            assert_eq!(scheduler.journal().holds(binding), !pipe);
        }
    }
}

#[test]
fn ownership_is_the_voice_dialog_not_a_draft_or_a_public_registration() {
    for slot in Slot::ALL {
        let mut work = Work::new(None);
        let mut b = Backend::new(NonZeroU32::new(1).unwrap());
        let owner = Binding {
            slot,
            generation: 1,
        };
        b.update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
        work.voice.seed(owner, 0).unwrap();
        work.gate(&b, owner);
        for (now, kind) in [(1, rt::EventKind::Ready), (2, rt::EventKind::Registered)] {
            let n = rt::Notice {
                binding: owner,
                serial: None,
                operation: None,
                kind: rt::NoticeKind::Publish(kind),
            };
            let _ = work
                .voice
                .observe_worker(&mut b, owner, now, 7, None, &n)
                .unwrap();
        }
        assert!(!work.ims_owns_voice());
        let _draft = b
            .create_call(Selection::Explicit(slot), "555".into())
            .unwrap();
        assert!(work.ims_voice_pending(&b) && !work.ims_owns_voice());
        let event = |kind| rt::Notice {
            binding: owner,
            serial: None,
            operation: None,
            kind,
        };
        let incoming = event(rt::NoticeKind::Voice(rt::EventKind::Incoming(None)));
        let opened = work
            .voice
            .observe_worker(&mut b, owner, 3, 7, None, &incoming)
            .unwrap();
        assert!(opened.announce[0].is_some());
        assert!(work.ims_owns_voice() && work.ims_voice_pending(&b));
        let eof = event(rt::NoticeKind::Withdraw(rt::EventKind::Exited {
            code: Some(0),
            signal: None,
            planned: true,
        }));
        assert!(matches!(
            work.voice.observe_worker(&mut b, owner, 4, 6, None, &eof),
            Err(Error::Stale)
        ));
        assert!(work.ims_owns_voice());
        let _ = work
            .voice
            .observe_worker(&mut b, owner, 4, 7, None, &eof)
            .unwrap();
        assert!(!work.ims_owns_voice() && !work.ims_voice_pending(&b));
    }
}

fn drive(
    w: &mut Work,
    b: &mut Backend,
    s: &mut Scheduler,
    log: &mut Log,
    wait_ready: bool,
) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        assert!(Instant::now() < until, "bounded drain");
        let p = s.turn(w, b, &mut (), [None; 2], clocks()?.boot_ns, log)?;
        assert!(!p.input && !p.issued);
        match w.ims_process()? {
            Some(proc) => {
                assert_eq!((proc.owner, proc.worker), (log.old, 1));
                if wait_ready && proc.accepts(log.old, 1) {
                    return Ok(());
                }
            }
            None => {
                assert!(!wait_ready && w.ims_drained() && s.idle(w));
                assert_eq!(w.ims_poll_fds(), [-1; 4]);
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

// 0 before private Ready, 1 immediately after Ready, 2 after no session,
// 3 while closing, 4 normal shutdown with the same owner,
// 5 changed backend without any acknowledged controller revocation,
// 9/10 whole-daemon shutdown before/after Ready. 6..8 are fault cases below.
#[test]
#[ignore = "sealed TMPDIR and SHA-256-pinned A22X_TEST_WORKER"]
fn real_worker_retires_across_ready_and_reap_without_notifying_a_successor() {
    let mut failures = 0;
    for slot in Slot::ALL {
        for cut in (0..6).chain([9, 10]) {
            let shutdown = cut >= 9;
            let replace = cut != 4 && !shutdown;
            let old = Binding {
                slot,
                generation: 1,
            };
            let next = Binding {
                slot,
                generation: 2,
            };
            let mut work = Work::new(None);
            let mut b = Backend::new(NonZeroU32::new(1).unwrap());
            b.update_line(Line {
                owner: old,
                state: LineState::Home,
            })
            .unwrap();
            work.voice.seed(old, 0).unwrap();
            work.voice.registration(old, true, false, false).unwrap();
            work.ussd.bind_at(old, 0, clocks().unwrap()).unwrap();
            b.drain().for_each(drop);
            let mut scheduler = Scheduler::default();
            let demand = rt::Demand {
                selected: true,
                switch_on: true,
                sim_ready: true,
                sim2_ready: true,
                ..Default::default()
            };
            assert_eq!(work.ims_update(&b, old, demand), Ok(rt::Decision::Start));
            expect(&mut scheduler, old, 1, rt::Kind::Attach);
            let epoch = work
                .ims_attach(
                    &b,
                    old,
                    config(slot, cut),
                    &mut scheduler.owner(&mut (), [None; 2]),
                )
                .unwrap();
            assert_eq!(epoch, 1);
            let p = work.ims_process().unwrap().unwrap();
            assert_eq!((p.phase, p.ready, p.worker), (Phase::Starting, false, 1));
            let mut log = Log {
                old,
                retired: None,
                stale: 0,
                completed: 0,
            };
            if cut != 0 && cut != 9 {
                drive(&mut work, &mut b, &mut scheduler, &mut log, true).unwrap();
                let p = work.ims_process().unwrap().unwrap();
                assert!(
                    p.accepts(old, 1)
                        && !p.accepts(next, 1)
                        && !p.registered
                        && p.registration.is_none()
                );
            }
            if cut == 2 || cut == 4 {
                for lte in [false, true] {
                    let serial = work.next_serial().unwrap();
                    expect(&mut scheduler, old, serial, rt::Kind::Network);
                    let event =
                        rt::Observation::Network(rt::client::Network { lte, session: None });
                    let receipt = work
                        .ims_observe(
                            &b,
                            old,
                            serial,
                            event,
                            &mut scheduler.owner(&mut (), [None; 2]),
                        )
                        .unwrap();
                    assert_eq!(receipt.delivery, rt::Delivery::Written);
                    assert_eq!((receipt.key.binding, receipt.serial), (old, Some(serial)));
                    drive(&mut work, &mut b, &mut scheduler, &mut log, true).unwrap();
                    let p = work.ims_process().unwrap().unwrap();
                    assert!(!p.registered && p.registration.is_none());
                }
            }
            if shutdown {
                work.ims_shutdown().unwrap();
            } else if cut >= 3 {
                assert_eq!(
                    work.ims_update(&b, old, rt::Demand::default()),
                    Ok(rt::Decision::Stop(old))
                );
            }
            if replace {
                // Force the controller boundary in isolation. Without that
                // explicit interrupt a stale withdrawal must remain visible.
                if cut != 5 {
                    work.ims.interrupt(old).unwrap();
                }
                b.update_line(Line {
                    owner: next,
                    state: LineState::Absent,
                })
                .unwrap();
                assert_eq!(
                    work.ims_decision(&b, next, demand),
                    Ok(rt::Decision::Revoke(old))
                );
            }
            let p = work.ims_process().unwrap().unwrap();
            assert!(p.closing() && !p.ready && !p.accepts(old, 1));
            if slot == Slot::Two {
                assert!(work.ims2_interface_busy());
            }
            let result = drive(&mut work, &mut b, &mut scheduler, &mut log, false);
            let reaped = work.ims_process().unwrap().is_none()
                && work.ims_drained()
                && work.ims_poll_fds() == [-1; 4];
            assert_eq!(work.ims.wait_status(old, epoch), Some((0, true)));
            assert_eq!(work.ims.wait_status(next, epoch), None);
            assert_eq!(work.ims.wait_status(old, epoch + 1), None);
            if slot == Slot::Two && cut == 4 && reaped {
                // The old record must survive for attribution. This worker
                // no longer uses the interface and has no pending result.
                assert_eq!(work.ims.binding(slot), Some(old));
                assert!(work.ims.profile_ports()[slot as usize].stopped());
                assert!(!work.ims2_interface_busy());
            }
            println!(
                "REAP|{}|{cut}|{result:?}|{reaped}|{}|{}|{}",
                slot.number(),
                log.stale,
                usize::from(log.retired.is_some()),
                log.completed
            );
            assert_eq!(b.line(slot).owner, if replace { next } else { old });
            if cut == 5 {
                assert_eq!(result, Err(Error::Stale));
                // The absent revocation still rejects the view. The proven
                // child wait belongs to the old scheduler independently.
                assert_eq!(
                    (log.stale, log.retired, reaped),
                    (1, Some((old, epoch)), true)
                );
            } else if result.is_err()
                || !reaped
                || log.stale > 0
                // A normal stop also reports wait to the original scheduler.
                // Explicit revocation only suppresses consumer notification.
                || log.retired != Some((old, epoch))
            {
                failures += 1;
            }
            assert_eq!(log.completed, if cut == 2 || cut == 4 { 2 } else { 0 });
            if shutdown {
                assert_eq!(work.ims.decision(next, demand), Ok(rt::Decision::Disabled));
            } else if replace && reaped {
                assert_eq!(work.ims_decision(&b, next, demand), Ok(rt::Decision::Start));
            }
        }
    }
    assert_eq!(failures, 0);
}

#[test]
#[ignore = "sealed TMPDIR and SHA-256-pinned A22X_TEST_WORKER"]
fn failed_queue_or_unconfirmed_control_only_drains_the_original_worker() {
    for slot in Slot::ALL {
        for (case, queue_fault, pending) in [(6, true, false), (7, false, true), (8, true, true)] {
            let old = Binding {
                slot,
                generation: 1,
            };
            let next = Binding {
                slot,
                generation: 2,
            };
            let mut work = Work::new(None);
            let mut b = Backend::new(NonZeroU32::new(1).unwrap());
            b.update_line(Line {
                owner: old,
                state: LineState::Home,
            })
            .unwrap();
            work.voice.seed(old, 0).unwrap();
            work.voice.registration(old, true, false, false).unwrap();
            work.ussd.bind_at(old, 0, clocks().unwrap()).unwrap();
            let mut scheduler = Scheduler::default();
            let demand = rt::Demand {
                selected: true,
                switch_on: true,
                sim_ready: true,
                sim2_ready: true,
                ..Default::default()
            };
            assert_eq!(work.ims_update(&b, old, demand), Ok(rt::Decision::Start));
            expect(&mut scheduler, old, 1, rt::Kind::Attach);
            let epoch = work
                .ims_attach(
                    &b,
                    old,
                    config(slot, case),
                    &mut scheduler.owner(&mut (), [None; 2]),
                )
                .unwrap();
            let mut log = Log {
                old,
                retired: None,
                stale: 0,
                completed: 0,
            };
            drive(&mut work, &mut b, &mut scheduler, &mut log, true).unwrap();
            assert_eq!(work.ims_drain_failed(&mut b, &mut scheduler), Ok(false));
            let original = if pending {
                let serial = work.next_serial().unwrap();
                expect(&mut scheduler, old, serial, rt::Kind::EnableMulti);
                let receipt = work
                    .ims_submit(
                        &b,
                        old,
                        serial,
                        rt::Command::EnableMulti,
                        &mut scheduler.owner(&mut (), [None; 2]),
                    )
                    .unwrap();
                assert_eq!(receipt.delivery, rt::Delivery::Written);
                assert!(!scheduler.queue().uncertain());
                assert_eq!(work.ims_drain_failed(&mut b, &mut scheduler), Ok(false));
                // Stop before any possible MultiReady can be read from stdout.
                work.ims_stop(old).unwrap();
                let d = work.ims.uncertain(slot).unwrap();
                assert_eq!(d.key, receipt.key);
                Some(d)
            } else {
                None
            };
            if queue_fault {
                break_queue(&mut scheduler, old);
            }
            if case == 8 {
                b.update_line(Line {
                    owner: next,
                    state: LineState::Absent,
                })
                .unwrap();
            }
            let until = Instant::now() + Duration::from_secs(8);
            loop {
                assert!(Instant::now() < until, "bounded child drain");
                let result = work.ims_drain_failed(&mut b, &mut scheduler);
                assert_eq!(scheduler.fault(), queue_fault);
                assert_eq!(scheduler.queue().uncertain(), pending);
                assert_eq!(scheduler.journal().holds(old), pending);
                assert_eq!(work.ims.uncertain(slot), original);
                assert!(!work.ims_reader_available(old));
                assert!(!work.ims.readiness(old).worker);
                assert!(!work.ims.readiness(next).worker);
                assert!(!scheduler.idle(&work));
                if result == Err(Error::Aborted) {
                    break;
                }
                assert_eq!(result, Ok(true));
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(work.ims_poll_fds(), [-1; 4]);
            assert_eq!(work.ims.phase(old), Some(Phase::Exited));
            assert_eq!(work.ims.wait_status(old, epoch), Some((0, true)));
            assert_eq!(work.ims.wait_status(next, epoch), None);
            assert_eq!(work.failed_ims_reaped(old), pending);
            assert!(!work.failed_ims_reaped(next));
            assert_eq!(b.line(slot).owner, if case == 8 { next } else { old });
            assert!(matches!(work.ims_process(), Err(Error::Aborted)));
            assert_ne!(work.ims.decision(next, demand), Ok(rt::Decision::Start));
            assert!(work
                .ims
                .submit(old, 10, rt::Command::EnableMulti, |_| panic!(
                    "no admission after failure"
                ))
                .is_err());
            assert_eq!(work.ims.uncertain(slot), original);
        }
    }
}
