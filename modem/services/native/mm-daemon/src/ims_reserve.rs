//! MM authorization for an explicitly selected worker or an observation.
//! One durable transport prefix, one scheduler journal entry, one Runtime
//! admission. No demand update, queued action, or timer implicitly retries it.
use super::super::{ims_journal, ims_scheduler::Scheduler};
use super::{
    admitted, current, rt, written, Backend, Binding, Controller, Error, Journal, Owner, Result,
    Work,
};
use crate::transport::{Attempt as Marker, Transport};

/// The pre-reserved and caller-journaled paths share all receipt handling.
pub(super) enum Issue<'a> {
    Attach(rt::Config),
    Observe(rt::Observation<'a>),
}

impl Issue<'_> {
    pub(super) fn enter(
        self,
        controller: &mut Controller,
        binding: Binding,
        serial: u64,
        journal: &mut impl Journal,
        confirm: impl FnOnce() -> Result<()>,
    ) -> Result<Option<rt::Receipt>> {
        let local = admitted(journal, |accept| {
            // Runtime invokes this only after checking the serial, the live
            // worker and the permitted observation type for this generation.
            let gate = |attempt| {
                confirm()?;
                accept(attempt)
            };
            match self {
                Self::Attach(config) => controller
                    .attach(binding, serial, config, gate)
                    .map(|()| None),
                Self::Observe(observation) => controller
                    .observe(binding, serial, observation, gate)
                    .map(Some),
            }
        })?;
        Ok(local.map(|r| written(controller, binding, serial, r, journal)))
    }
}

/// A returned receipt remains authoritative even if the durable prefix
/// cannot be retired. Fence the transport in that case instead of returning
/// an apparent refusal to the caller. Only the exact marker may be settled.
fn finish(
    io: &mut Transport,
    journal: &mut ims_journal::Journal,
    attempt: rt::Attempt,
    marker: Marker,
    result: Result<Option<rt::Receipt>>,
) -> Result<Option<rt::Receipt>> {
    let owner = attempt.binding;
    let known = match result {
        Err(_) => journal.cancel_unissued(attempt.serial, marker).is_ok(),
        Ok(None) => attempt.kind == rt::Kind::Attach && !journal.holds(owner),
        Ok(Some(r)) => {
            attempt.kind != rt::Kind::Attach
                && r.serial == Some(attempt.serial)
                && r.key.binding == owner
                && r.key.serial != 0
                && r.delivery == rt::Delivery::Written
                && !journal.holds(owner)
        }
    };
    if !known {
        io.unknown();
        // An unknown write is a real receipt the caller must consume.
        // Never report another unproven outcome (including attach) as OK.
        return match result {
            Ok(Some(receipt))
                if receipt.delivery == rt::Delivery::Unknown
                    && receipt.serial == Some(attempt.serial)
                    && receipt.key.binding == owner
                    && attempt.kind != rt::Kind::Attach =>
            {
                Ok(Some(receipt))
            }
            _ => Err(Error::Aborted),
        };
    }
    if io.settle(marker).is_err() {
        io.unknown();
        return Err(Error::Aborted);
    }
    result
}

impl Work {
    /// Pure projection before obtaining the admitted Config. The calling
    /// loop applies Stop and Revoke separately and only once.
    pub(crate) fn ims_decision(
        &self,
        b: &Backend,
        owner: Binding,
        demand: rt::Demand,
    ) -> Result<rt::Decision> {
        current(b, owner)?;
        self.ims.decision(owner, demand)
    }

    fn reserve_ims(
        &mut self,
        b: &Backend,
        scheduler: &mut Scheduler,
        owner: Binding,
        kind: rt::Kind,
        issue: impl FnOnce(
            &mut Controller,
            &mut Scheduler,
            &Transport,
            u64,
        ) -> Result<Option<rt::Receipt>>,
    ) -> Result<(u64, Option<rt::Receipt>)> {
        current(b, owner)?;
        if scheduler.fault()
            || scheduler.journal().holds(owner)
            || self.ims_journal.holds(owner)
            || self.ims.uncertain(owner.slot).is_some()
        {
            return Err(Error::InProgress);
        }
        self.io()?.ready()?;
        let serial = self.next_serial()?;
        let io = self.io.as_mut().ok_or(Error::Unsupported)?;
        let op_kind = match kind {
            rt::Kind::Attach => crate::transport::OpKind::ImsAttach,
            rt::Kind::Network | rt::Kind::Error | rt::Kind::Removed => {
                crate::transport::OpKind::ImsNetwork
            }
            _ => crate::transport::OpKind::ImsControl,
        };
        let marker = io.reserve_op(owner, serial, 0, op_kind)?;
        let attempt = rt::Attempt {
            binding: owner,
            serial,
            kind,
        };
        if let Err(e) = scheduler.journal_mut().expect(attempt, marker) {
            // No call to Runtime yet, and no authority over the entry that
            // refused our reservation. Retire only the prefix just created.
            io.settle(marker)?;
            return Err(e);
        }
        let result = issue(&mut self.ims, scheduler, io, serial);
        finish(io, scheduler.journal_mut(), attempt, marker, result)
            .map(|receipt| (serial, receipt))
    }

    /// The caller supplies one validated demand and a final live-owner
    /// check. No unchecked default transport or fallback is selected.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ims_attach_reserved(
        &mut self,
        b: &Backend,
        scheduler: &mut Scheduler,
        owner: Binding,
        demand: rt::Demand,
        config: rt::Config,
        ports: &mut impl rt::Ports,
        circuit: [Option<Binding>; 2],
        check: impl FnOnce(&Transport, Binding) -> Result<()>,
    ) -> Result<u64> {
        if self.ims_decision(b, owner, demand)? != rt::Decision::Start {
            return Err(Error::WrongState);
        }
        if scheduler.holds(owner) {
            return Err(Error::InProgress);
        }
        let (serial, _) = self.reserve_ims(
            b,
            scheduler,
            owner,
            rt::Kind::Attach,
            |controller, s, io, serial| {
                let mut writer = s.owner(ports, circuit);
                writer.ports()?;
                // No mutable update for a Stop, Revoke, or cooldown. There is
                // only one controller owner between the projection and update.
                if controller.update(owner, demand)? != rt::Decision::Start {
                    return Err(Error::WrongState);
                }
                Issue::Attach(config).enter(controller, owner, serial, &mut writer, || {
                    current(b, owner)?;
                    check(io, owner)
                })
            },
        )?;
        Ok(serial)
    }

    pub(crate) fn ims_observe_reserved(
        &mut self,
        b: &Backend,
        scheduler: &mut Scheduler,
        owner: Binding,
        observation: rt::Observation<'_>,
        check: impl FnOnce(&Transport, Binding) -> Result<()>,
    ) -> Result<rt::Receipt> {
        current(b, owner)?;
        let kind = match &observation {
            rt::Observation::Network(_) => rt::Kind::Network,
            rt::Observation::Error { .. } | rt::Observation::Failure { .. } => rt::Kind::Error,
            rt::Observation::Removed { .. } => rt::Kind::Removed,
            _ => return Err(Error::InvalidArgs),
        };
        if self.ims.binding(owner.slot) != Some(owner) {
            return Err(Error::Stale);
        }
        let (_, receipt) =
            self.reserve_ims(b, scheduler, owner, kind, |controller, s, io, serial| {
                // Observations need no media or network ports. They must still
                // feed the scheduler's own completion queue and uncertainty set.
                Issue::Observe(observation).enter(
                    controller,
                    owner,
                    serial,
                    &mut s.owner(&mut (), [None; 2]),
                    || {
                        current(b, owner)?;
                        check(io, owner)
                    },
                )
            })?;
        receipt.ok_or(Error::Protocol)
    }
}

#[cfg(all(test, not(feature = "service")))]
mod tests {
    use super::super::super::{
        clocks,
        ims_adapter::{Completion, ResultOf},
        ims_scheduler::{self as scheduler, Record},
    };
    use super::*;
    use crate::transport::Configuration;
    use a22x_telephony::subscription::{Line, LineState};
    use std::{
        fs::{self, DirBuilder, File, Permissions},
        num::NonZeroU32,
        os::unix::{
            fs::{DirBuilderExt, MetadataExt, PermissionsExt},
            net::UnixDatagram,
        },
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
        time::{Duration, Instant},
    };

    const LINES: [Binding; 2] = [
        Binding {
            slot: rt::Slot::One,
            generation: 1,
        },
        Binding {
            slot: rt::Slot::Two,
            generation: 2,
        },
    ];

    fn demand() -> rt::Demand {
        rt::Demand {
            selected: true,
            switch_on: true,
            sim_ready: true,
            sim2_ready: true,
            ..rt::Demand::default()
        }
    }

    fn lines(io: Option<Transport>) -> (Work, Backend) {
        let mut b = Backend::new(NonZeroU32::new(1).unwrap());
        let mut work = Work::new(io);
        for owner in LINES {
            b.update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
            work.voice.seed(owner, 0).unwrap();
            work.voice.registration(owner, true, false, false).unwrap();
            work.ussd.bind_at(owner, 0, clocks().unwrap()).unwrap();
        }
        b.drain().for_each(drop);
        (work, b)
    }

    #[test]
    fn projection_does_not_authorize_or_advance_the_backend() {
        let (w, b) = lines(None);
        for line in LINES {
            assert_eq!(w.ims_decision(&b, line, demand()), Ok(rt::Decision::Start));
            assert_eq!(
                w.ims_decision(&b, line, rt::Demand::default()),
                Ok(rt::Decision::Disabled)
            );
            let stale = Binding {
                generation: line.generation + 1,
                ..line
            };
            assert_eq!(w.ims_decision(&b, stale, demand()), Err(Error::Stale));
            assert_eq!(w.ims.binding(line.slot), None);
        }
        assert_eq!(w.serial, 0);
        assert!(w.ims_drained());
        assert_eq!(w.ims_poll_fds(), [-1; 4]);
    }

    // Only the private test transport is constructed, never read or sent to.
    // Keep every synthetic directory, including any unresolved markers.
    struct Sandbox {
        root: PathBuf,
        _peer: UnixDatagram,
    }
    impl Sandbox {
        fn setup() -> (Self, Work, Backend, Scheduler) {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let tmp = PathBuf::from(std::env::var_os("TMPDIR").expect("synthetic TMPDIR"));
            let md = tmp.symlink_metadata().unwrap();
            assert!(tmp.is_absolute() && md.is_dir());
            assert_eq!((md.uid(), md.gid(), md.mode() & 0o7777), (0, 0, 0o700));
            let root = tmp.join(format!(
                "ims-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            DirBuilder::new().mode(0o700).create(&root).unwrap();
            DirBuilder::new()
                .mode(0o700)
                .create(root.join("worker"))
                .unwrap();
            let target = root.join("peer.sock");
            let peer = UnixDatagram::bind(&target).unwrap();
            fs::set_permissions(&target, Permissions::from_mode(0o600)).unwrap();
            let io = Transport::attach(Configuration::Datagram(&root), 0, 7).unwrap();
            let (work, b) = lines(Some(io));
            (Self { root, _peer: peer }, work, b, Scheduler::default())
        }

        fn config(&self, real: bool) -> rt::Config {
            let marker_dir = File::open(self.root.join("worker")).unwrap();
            let (worker, digest) = if real {
                let hex = std::env::var("A22X_TEST_DIGEST").unwrap();
                assert_eq!(hex.len(), 64);
                (
                    File::open(std::env::var_os("A22X_TEST_WORKER").unwrap()).unwrap(),
                    std::array::from_fn(|i| {
                        u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()
                    }),
                )
            } else {
                (marker_dir.try_clone().unwrap(), [0; 32])
            };
            rt::Config {
                worker,
                digest,
                marker_dir,
                wake: false,
            }
        }

        fn pending(&self) -> Vec<PathBuf> {
            self.root
                .read_dir()
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| {
                    p.file_name()
                        .unwrap()
                        .as_encoded_bytes()
                        .starts_with(b"pending.")
                })
                .collect()
        }

        fn assert_prefix(&self, owner: Binding, serial: u64, sequence: u32) {
            let tag = (7u64 << 32) | u64::from(sequence);
            let path = self.root.join(format!("pending.{tag:016x}"));
            let md = path.symlink_metadata().unwrap();
            assert!(md.is_file() && md.nlink() == 1);
            assert_eq!(
                (md.mode() & 0o7777, md.len()),
                (0o600, crate::transport::MARKER_BYTES as u64)
            );
            let mut prefix = b"MMIO02".to_vec();
            prefix.extend([
                owner.slot.number(),
                0,
                crate::transport::OpKind::ImsAttach as u8,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
            ]);
            prefix.extend(owner.generation.to_le_bytes());
            prefix.extend(tag.to_le_bytes());
            prefix.extend(serial.to_le_bytes());
            assert_eq!(fs::read(path).unwrap(), prefix);
        }
    }

    #[test]
    #[ignore = "isolated synthetic TMPDIR, uid=gid=0"]
    fn only_a_fresh_start_can_reserve_and_only_a_current_owner_can_enter() {
        for line in LINES {
            let (lab, mut work, b, mut s) = Sandbox::setup();
            for disabled in [
                rt::Demand::default(),
                rt::Demand {
                    interface_helper: true,
                    ..demand()
                },
            ] {
                assert_eq!(
                    work.ims_attach_reserved(
                        &b,
                        &mut s,
                        line,
                        disabled,
                        lab.config(false),
                        &mut (),
                        [None; 2],
                        |_, _| panic!()
                    ),
                    Err(Error::WrongState)
                );
            }
            assert_eq!(work.serial, 0);
            let mut checks = 0;
            let result = work.ims_attach_reserved(
                &b,
                &mut s,
                line,
                demand(),
                lab.config(false),
                &mut (),
                [None; 2],
                |io, binding| {
                    checks += 1;
                    io.ready()?;
                    assert_eq!(binding, line);
                    lab.assert_prefix(line, 1, 1);
                    Err(Error::Stale)
                },
            );
            assert_eq!(result, Err(Error::Stale));
            assert_eq!((checks, work.serial), (1, 1));
            assert!(s.idle(&work));
            assert!(lab.pending().is_empty());
            assert_eq!(work.ims_poll_fds(), [-1; 4]);
        }
    }

    #[test]
    #[ignore = "isolated synthetic TMPDIR, uid=gid=0"]
    fn known_bad_image_does_not_settle_another_operation() {
        let (lab, mut work, b, mut s) = Sandbox::setup();
        let other = work.next_serial().unwrap();
        work.io().unwrap().reserve(LINES[0], other, 0).unwrap();
        let prior = lab.pending();
        assert_eq!(prior.len(), 1);
        let result = work.ims_attach_reserved(
            &b,
            &mut s,
            LINES[1],
            demand(),
            lab.config(false),
            &mut (),
            [None; 2],
            |_, binding| {
                lab.assert_prefix(binding, 2, 2);
                Ok(())
            },
        );
        assert_eq!(result, Err(Error::Rejected));
        assert_eq!(lab.pending(), prior);
        lab.assert_prefix(LINES[0], 1, 1);
        assert!(s.journal().idle() && work.ims_drained());
    }

    #[test]
    #[ignore = "isolated synthetic TMPDIR, uid=gid=0"]
    fn a_bound_scheduler_entry_survives_another_reservation() {
        let (lab, mut work, b, mut s) = Sandbox::setup();
        let serial = work.next_serial().unwrap();
        let binding = LINES[0];
        let first = work.io().unwrap().reserve(binding, serial, 0).unwrap();
        s.journal_mut()
            .expect(
                rt::Attempt {
                    binding,
                    serial,
                    kind: rt::Kind::Attach,
                },
                first,
            )
            .unwrap();
        let prior = lab.pending();
        assert_eq!(
            work.ims_attach_reserved(
                &b,
                &mut s,
                LINES[1],
                demand(),
                lab.config(false),
                &mut (),
                [None; 2],
                |_, _| panic!()
            ),
            Err(Error::InProgress)
        );
        assert!(s.holds(binding));
        assert_eq!(lab.pending(), prior);
        lab.assert_prefix(binding, serial, 1);
    }

    #[test]
    #[ignore = "isolated synthetic TMPDIR, uid=gid=0"]
    fn interrupted_after_admission_without_disposition_retains_the_original_prefix() {
        for binding in LINES {
            let (lab, mut work, b, mut s) = Sandbox::setup();
            let kind = rt::Kind::Attach;
            let outcome = work.reserve_ims(&b, &mut s, binding, kind, |_, s, _, serial| {
                s.owner(&mut (), [None; 2]).admit(rt::Attempt {
                    binding,
                    serial,
                    kind,
                })?;
                // Simulate losing the result between admission and finish.
                Err(Error::Timeout)
            });
            assert_eq!(outcome, Err(Error::Aborted));
            assert!(s.journal().holds(binding));
            assert_eq!(work.io().unwrap().ready(), Err(Error::InProgress));
            assert_eq!(lab.pending().len(), 1);
            lab.assert_prefix(binding, 1, 1);
        }
    }

    #[test]
    #[ignore = "isolated synthetic TMPDIR, uid=gid=0"]
    fn attach_success_requires_the_original_durable_prefix() {
        let binding = LINES[0];
        let (lab, mut work, b, mut scheduler) = Sandbox::setup();
        let kind = rt::Kind::Attach;
        let result = work.reserve_ims(&b, &mut scheduler, binding, kind, |_, s, _, serial| {
            let mut ports = ();
            let mut writer = s.owner(&mut ports, [None; 2]);
            let attempt = rt::Attempt {
                binding,
                serial,
                kind,
            };
            writer.admit(attempt)?;
            writer.finish(attempt, Ok(None));
            let mut changed = lab.pending();
            assert_eq!(changed.len(), 1);
            fs::set_permissions(changed.pop().unwrap(), Permissions::from_mode(0o400)).unwrap();
            Ok(None)
        });
        assert_eq!(result, Err(Error::Aborted));
        assert_eq!(work.io().unwrap().ready(), Err(Error::InProgress));
        assert_eq!(lab.pending().len(), 1);
    }

    #[test]
    #[ignore = "isolated synthetic TMPDIR, uid=gid=0"]
    fn unknown_receipt_survives_empty_doubts_and_blocks_fresh_traffic() {
        for [line, other] in [LINES, [LINES[1], LINES[0]]] {
            let (lab, mut work, b, mut s) = Sandbox::setup();
            let epoch = work.next_serial().unwrap();
            let (serial, receipt) = work
                .reserve_ims(&b, &mut s, line, rt::Kind::Network, |_, s, _, serial| {
                    lab.assert_prefix(line, serial, 1);
                    let mut ports = ();
                    let mut writer = s.owner(&mut ports, [None; 2]);
                    let attempt = rt::Attempt {
                        binding: line,
                        serial,
                        kind: rt::Kind::Network,
                    };
                    writer.admit(attempt)?;
                    let receipt = rt::Receipt {
                        key: rt::Key {
                            binding: line,
                            serial: 9,
                        },
                        serial: Some(serial),
                        delivery: rt::Delivery::Unknown,
                    };
                    writer.finish(attempt, Ok(Some(receipt)));
                    writer.complete(Completion {
                        worker_epoch: epoch,
                        operation: rt::Operation::Pipe(receipt.key),
                        serial: receipt.serial,
                        result: ResultOf::Pipe(receipt.delivery),
                    });
                    writer.doubts(&[]);
                    Ok(Some(receipt))
                })
                .unwrap();
            assert_eq!(
                (serial, receipt.unwrap().delivery),
                (2, rt::Delivery::Unknown)
            );
            assert!(s.holds(line) && s.journal().holds(line));
            assert_eq!(work.io().unwrap().ready(), Err(Error::InProgress));
            assert_eq!(
                work.ims_attach_reserved(
                    &b,
                    &mut s,
                    other,
                    demand(),
                    lab.config(false),
                    &mut (),
                    [None; 2],
                    |_, _| panic!()
                ),
                Err(Error::InProgress)
            );
            assert_eq!(work.serial, serial);
            assert_eq!(lab.pending().len(), 1);
            lab.assert_prefix(line, serial, 1);
        }
    }

    #[derive(Default)]
    struct Offline {
        completed: Vec<Completion>,
    }
    impl scheduler::Transport for Offline {
        fn input(&mut self) -> Result<Option<scheduler::Feed<'_>>> {
            Ok(None)
        }
        fn handoff(&mut self, _: scheduler::Dispatch) -> scheduler::Handoff {
            panic!("a disconnected fixture cannot authorize external effects")
        }
        fn record(&mut self, r: Record) {
            match r {
                Record::Complete(c) => self.completed.push(c),
                Record::Notice(_) => (),
                Record::Rejected(_, e) => panic!("unexpected rejection {e:?}"),
                Record::Unknown(_) => panic!("unexpected external action"),
            }
        }
    }

    fn drive(
        work: &mut Work,
        b: &mut Backend,
        s: &mut Scheduler,
        io: &mut Offline,
        done: impl Fn(&Work, &Scheduler) -> bool,
    ) {
        let until = Instant::now() + Duration::from_secs(8);
        while !done(work, s) {
            assert!(Instant::now() < until, "bounded private worker drain");
            let turn = s
                .turn(
                    work,
                    b,
                    &mut (),
                    LINES.map(Some),
                    clocks().unwrap().boot_ns,
                    io,
                )
                .unwrap();
            assert!(!turn.input && !turn.issued);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    #[ignore = "isolated synthetic TMPDIR + A22X_TEST_WORKER and A22X_TEST_DIGEST"]
    fn one_scheduler_two_workers_one_prefix_for_each_private_observation() {
        let (lab, mut work, mut b, mut s) = Sandbox::setup();
        let mut io = Offline::default();
        for (i, line) in LINES.into_iter().enumerate() {
            let n = i as u64 + 1;
            assert_eq!(
                work.ims_decision(&b, line, demand()),
                Ok(rt::Decision::Start)
            );
            let serial = work
                .ims_attach_reserved(
                    &b,
                    &mut s,
                    line,
                    demand(),
                    lab.config(true),
                    &mut (),
                    LINES.map(Some),
                    |input, owner| {
                        input.ready()?;
                        assert_eq!(owner, line);
                        lab.assert_prefix(owner, n, n as u32);
                        Ok(())
                    },
                )
                .unwrap();
            assert_eq!(serial, n);
            assert_eq!(work.ims.worker_epoch(line), Some(serial));
            assert!(s.journal().idle() && lab.pending().is_empty());
        }
        drive(&mut work, &mut b, &mut s, &mut io, |w, _| {
            LINES.iter().all(|l| w.ims.readiness(*l).worker)
        });

        let mut expected = Vec::new();
        for (i, line) in LINES.into_iter().enumerate() {
            // Project a possible replacement against an independent sample.
            // Neither advancing the floor nor revoking this worker is allowed.
            let mut sample = Backend::new(NonZeroU32::new(1).unwrap());
            let next = Binding {
                generation: line.generation + 1,
                ..line
            };
            sample
                .update_line(Line {
                    owner: next,
                    state: LineState::Home,
                })
                .unwrap();
            assert_eq!(
                work.ims_decision(&sample, next, demand()),
                Ok(rt::Decision::Revoke(line))
            );
            assert_eq!(
                work.ims_attach_reserved(
                    &sample,
                    &mut s,
                    next,
                    demand(),
                    lab.config(false),
                    &mut (),
                    [None; 2],
                    |_, _| panic!()
                ),
                Err(Error::WrongState)
            );
            // Merely projecting Stop must not send a shutdown or take a serial.
            assert_eq!(
                work.ims_decision(&b, line, rt::Demand::default()),
                Ok(rt::Decision::Stop(line))
            );
            assert_eq!(
                work.ims_attach_reserved(
                    &b,
                    &mut s,
                    line,
                    rt::Demand::default(),
                    lab.config(false),
                    &mut (),
                    [None; 2],
                    |_, _| panic!()
                ),
                Err(Error::WrongState)
            );
            assert_eq!(
                work.ims_decision(&b, line, demand()),
                Ok(rt::Decision::Running(line))
            );
            let n = 3 + i as u64;
            let r = work
                .ims_observe_reserved(
                    &b,
                    &mut s,
                    line,
                    rt::Observation::Network(Default::default()),
                    |input, owner| {
                        input.ready()?;
                        assert_eq!(owner, line);
                        lab.assert_prefix(owner, n, n as u32);
                        Ok(())
                    },
                )
                .unwrap();
            assert_eq!(r.key.binding, line);
            assert_eq!(r.serial, Some(n));
            assert_eq!(r.delivery, rt::Delivery::Written);
            assert!(s.journal().idle() && lab.pending().is_empty());
            expected.push(Completion {
                worker_epoch: i as u64 + 1,
                operation: rt::Operation::Pipe(r.key),
                serial: r.serial,
                result: ResultOf::Pipe(rt::Delivery::Written),
            });
        }
        assert!(!s.queue().idle());
        drive(&mut work, &mut b, &mut s, &mut io, |_, s| s.queue().idle());
        assert_eq!(io.completed, expected);

        let line = LINES[0];
        let refused = work.ims_observe_reserved(
            &b,
            &mut s,
            line,
            rt::Observation::Network(rt::client::Network {
                lte: true,
                session: None,
            }),
            |_, owner| {
                lab.assert_prefix(owner, 5, 5);
                Err(Error::Stale)
            },
        );
        assert_eq!(refused, Err(Error::Stale));
        assert!(lab.pending().is_empty() && s.journal().idle());
        assert_eq!(
            work.ims_observe_reserved(
                &b,
                &mut s,
                LINES[1],
                rt::Observation::Error { epoch: 1 },
                |_, _| panic!()
            ),
            Err(Error::Stale)
        );
        assert_eq!(
            work.ims_observe_reserved(
                &b,
                &mut s,
                LINES[1],
                rt::Observation::Incoming { epoch: 1 },
                |_, _| panic!()
            ),
            Err(Error::InvalidArgs)
        );
        assert!(lab.pending().is_empty() && s.journal().idle());
        work.ims_shutdown().unwrap();
        drive(&mut work, &mut b, &mut s, &mut io, |w, s| s.idle(w));
        assert_eq!(work.ims_poll_fds(), [-1; 4]);
        assert_eq!(io.completed, expected);
    }

    // Exercise the MM transition at service::update with a real local worker.
    // The test transport only owns the private reservation journal. There is
    // no data session, pending helper, or route to release on this boundary.
    #[test]
    #[ignore = "isolated synthetic TMPDIR + A22X_TEST_WORKER and A22X_TEST_DIGEST"]
    fn generation_change_at_worker_boundaries() {
        use crate::source::Witness;
        let mut errors = 0;
        for old in LINES {
            for cut in 0..4 {
                let (lab, mut work, mut b, mut scheduler) = Sandbox::setup();
                let mut io = Offline::default();
                let next = Binding {
                    generation: old.generation + 1,
                    ..old
                };
                let epoch = work
                    .ims_attach_reserved(
                        &b,
                        &mut scheduler,
                        old,
                        demand(),
                        lab.config(true),
                        &mut (),
                        LINES.map(Some),
                        |input, owner| {
                            input.ready()?;
                            lab.assert_prefix(owner, 1, 1);
                            Ok(())
                        },
                    )
                    .unwrap();
                assert_eq!(epoch, 1);
                if cut > 0 {
                    drive(&mut work, &mut b, &mut scheduler, &mut io, |w, _| {
                        w.ims.readiness(old).worker
                    });
                }
                if cut == 2 {
                    for (n, lte) in [(2, false), (3, true)] {
                        let result = work
                            .ims_observe_reserved(
                                &b,
                                &mut scheduler,
                                old,
                                rt::Observation::Network(rt::client::Network {
                                    lte,
                                    session: None,
                                }),
                                |input, owner| {
                                    input.ready()?;
                                    lab.assert_prefix(owner, n, n as u32);
                                    Ok(())
                                },
                            )
                            .unwrap();
                        assert_eq!(
                            (result.delivery, result.serial),
                            (rt::Delivery::Written, Some(n))
                        );
                        drive(&mut work, &mut b, &mut scheduler, &mut io, |_, s| {
                            s.queue().idle()
                        });
                    }
                }
                if cut == 3 {
                    assert_eq!(
                        work.ims_update(&b, old, rt::Demand::default()),
                        Ok(rt::Decision::Stop(old))
                    );
                }
                assert!(b.line(old.slot).state.unlocked());
                work.interrupt(&mut b, old).unwrap();
                b.update_line(Line {
                    owner: next,
                    state: LineState::Home,
                })
                .unwrap();
                let witness = if next.slot == rt::Slot::One {
                    Witness::Primary(7)
                } else {
                    let card = a22x_profile_service::Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=3 ps_act=3\n").unwrap().key();
                    Witness::Secondary(a22x_profile_native::Generation { card, serial: 1 })
                };
                work.bind(next, witness).unwrap();
                work.voice.registration(next, true, false, false).unwrap();
                let mut current = LINES.map(Some);
                current[next.slot as usize] = Some(next);
                let mut retirement = Retirement {
                    old,
                    exited: 0,
                    rejected: 0,
                };
                let until = Instant::now() + Duration::from_secs(8);
                let result = loop {
                    assert!(Instant::now() < until);
                    match scheduler.turn(
                        &mut work,
                        &mut b,
                        &mut (),
                        current,
                        clocks().unwrap().boot_ns,
                        &mut retirement,
                    ) {
                        Err(e) => break Err(e),
                        Ok(progress) => assert!(!progress.input && !progress.issued),
                    }
                    if scheduler.idle(&work) {
                        break Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(2));
                };
                assert!(work.ims_drained() && lab.pending().is_empty());
                assert_eq!(work.ims_poll_fds(), [-1; 4]);
                let count = if cut == 2 { 2 } else { 0 };
                assert_eq!(io.completed.len(), count);
                assert_eq!(work.serial, 1 + count as u64);
                println!(
                    "MM_RETIRE|{}|{cut}|{result:?}|{}|{}|{}",
                    old.slot.number(),
                    retirement.exited,
                    retirement.rejected,
                    io.completed.len()
                );
                if result.is_err() {
                    errors += 1;
                    continue;
                }
                assert_eq!((retirement.exited, retirement.rejected), (1, 0));
                assert_eq!(
                    work.ims_decision(&b, next, demand()),
                    Ok(rt::Decision::Start)
                );
                let serial = work.serial + 1;
                let epoch = work
                    .ims_attach_reserved(
                        &b,
                        &mut scheduler,
                        next,
                        demand(),
                        lab.config(true),
                        &mut (),
                        current,
                        |input, owner| {
                            input.ready()?;
                            lab.assert_prefix(owner, serial, serial as u32);
                            Ok(())
                        },
                    )
                    .unwrap();
                assert_eq!(epoch, serial);
                drive(&mut work, &mut b, &mut scheduler, &mut io, |w, _| {
                    w.ims.readiness(next).worker
                });
                assert_eq!(
                    work.ims_observe_reserved(
                        &b,
                        &mut scheduler,
                        old,
                        rt::Observation::Network(Default::default()),
                        |_, _| panic!("stale write")
                    ),
                    Err(Error::Stale)
                );
                assert_eq!(
                    work.ims_update(&b, old, rt::Demand::default()),
                    Err(Error::Stale)
                );
                assert_eq!(work.ims.worker_epoch(next), Some(epoch));
                assert!(work.ims.readiness(next).worker && lab.pending().is_empty());
                assert_eq!(work.serial, serial);
                work.ims_shutdown().unwrap();
                drive(&mut work, &mut b, &mut scheduler, &mut io, |w, s| s.idle(w));
                assert!(lab.pending().is_empty());
                assert_eq!(io.completed.len(), count);
                assert_eq!(work.ims_poll_fds(), [-1; 4]);
                println!(
                    "MM_SUCCESSOR|{}|{cut}|{serial}|{:?}|{}",
                    next.slot.number(),
                    work.ims.worker_epoch(next),
                    io.completed.len()
                );
            }
        }
        assert_eq!(errors, 0);
    }

    struct Retirement {
        old: Binding,
        exited: usize,
        rejected: usize,
    }
    impl scheduler::Transport for Retirement {
        fn input(&mut self) -> Result<Option<scheduler::Feed<'_>>> {
            Ok(None)
        }
        fn handoff(&mut self, _: scheduler::Dispatch) -> scheduler::Handoff {
            panic!("no external handoff during withdrawal")
        }
        fn record(&mut self, r: Record) {
            match r {
                Record::Notice(e) => {
                    assert_eq!((e.worker_epoch, e.notice.binding), (1, self.old));
                    match e.notice.kind {
                        rt::NoticeKind::Withdraw(rt::EventKind::Exited {
                            planned: true, ..
                        }) => self.exited += 1,
                        rt::NoticeKind::Failed { error, .. } => panic!("worker failed {error:?}"),
                        _ => (),
                    }
                }
                Record::Rejected(s, error) => {
                    assert_eq!(
                        (s.worker_epoch, s.binding, error),
                        (1, self.old, Error::Stale)
                    );
                    self.rejected += 1;
                }
                _ => panic!("unexpected delivery"),
            }
        }
    }
}
