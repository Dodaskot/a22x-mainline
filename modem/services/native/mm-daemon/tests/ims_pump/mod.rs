//! Offline pump checks. Only the opt-in response fixture starts a local
//! synthetic worker on private pipes. No bus, radio, audio or network.
mod response;
use super::super::ims_adapter::ResultOf;
use super::*;
use a22x_telephony::subscription::{Line, LineState};
use rt::{
    client::{Reason, UssiEvent},
    service::dispatch::{Source, Transmission},
    EventKind, Key,
};
use std::{cell::RefCell, fs::File, num::NonZeroU32, rc::Rc};

#[derive(Debug, PartialEq, Eq)]
enum Log {
    Ports,
    Admit(rt::Attempt),
    Finish(rt::Attempt, Result<Option<rt::Receipt>>),
    Complete(Completion),
    Doubts(Vec<rt::Doubt>),
    Reserve(Action),
    Enqueue(Action),
    Reject(Stamp, Error),
    Notice(Slot),
    Exit(Stamp, Option<i32>, Option<i32>, bool),
    Target(Slot),
    Voice(Route, Slot),
    Ussd(Route, Option<u64>),
}

type Trace = Rc<RefCell<Vec<Log>>>;

#[derive(Default)]
struct Port {
    trace: Trace,
    io: Option<()>,
    deny: bool,
    pending: Vec<rt::Notice>,
    feedback_seen: bool,
}

impl Journal for Port {
    fn admit(&mut self, a: rt::Attempt) -> Result<()> {
        self.trace.borrow_mut().push(Log::Admit(a));
        if self.deny {
            Err(Error::Rejected)
        } else {
            Ok(())
        }
    }
    fn finish(&mut self, a: rt::Attempt, result: Result<Option<rt::Receipt>>) {
        self.trace.borrow_mut().push(Log::Finish(a, result));
    }
    fn complete(&mut self, value: Completion) {
        self.trace.borrow_mut().push(Log::Complete(value));
    }
    fn doubts(&mut self, values: &[rt::Doubt]) {
        self.trace.borrow_mut().push(Log::Doubts(values.to_vec()));
    }
}

impl Owner for Port {
    type Io = ();
    fn ports(&mut self) -> Result<&mut ()> {
        self.trace.borrow_mut().push(Log::Ports);
        self.io.as_mut().ok_or(Error::Unsupported)
    }
    fn circuit(&self, b: Binding) -> bool {
        b.slot == Slot::Two
    }
    fn reserve(&mut self, a: Action) -> Result<()> {
        self.trace.borrow_mut().push(Log::Reserve(a));
        if self.deny {
            Err(Error::Rejected)
        } else {
            Ok(())
        }
    }
    fn enqueue(&mut self, a: Action, notice: rt::Notice) {
        assert_eq!(a.stamp.operation, notice.operation);
        assert_eq!(a.stamp.binding, notice.binding);
        self.pending.push(notice);
        self.trace.borrow_mut().push(Log::Enqueue(a));
    }
    fn reject(&mut self, stamp: Stamp, error: Error) {
        self.trace.borrow_mut().push(Log::Reject(stamp, error));
    }
    fn notice(&mut self, event: Event) -> Result<()> {
        assert_eq!(event.route, Route::Owner);
        if let NoticeKind::Withdraw(EventKind::Exited {
            code,
            signal,
            planned,
        }) = event.notice.kind
        {
            self.trace
                .borrow_mut()
                .push(Log::Exit(Stamp::from(&event), code, signal, planned));
        }
        self.feedback_seen |= matches!(
            event.notice.kind,
            NoticeKind::Publish(EventKind::AlarmUnavailable)
        );
        self.trace
            .borrow_mut()
            .push(Log::Notice(event.notice.binding.slot));
        Ok(())
    }
}

struct Views {
    trace: Trace,
    target: Id,
    fail: Option<Slot>,
    replace: bool,
}
impl Consumers for Views {
    fn voice_target(&mut self, _: &Work, e: &Event) -> Result<Option<Id>> {
        self.trace
            .borrow_mut()
            .push(Log::Target(e.notice.binding.slot));
        Ok((e.notice.binding.slot == Slot::One).then_some(self.target))
    }
    fn voice_event(
        &mut self,
        _: &mut Work,
        b: &mut Backend,
        e: &Event,
        target: Option<Id>,
        cs: bool,
    ) -> Result<()> {
        let binding = e.notice.binding;
        self.trace
            .borrow_mut()
            .push(Log::Voice(e.route, binding.slot));
        assert_eq!(target, (binding.slot == Slot::One).then_some(self.target));
        assert_eq!(cs, binding.slot == Slot::Two);
        if self.replace {
            b.update_line(Line {
                owner: Binding {
                    generation: binding.generation + 1,
                    ..binding
                },
                state: LineState::Home,
            })
            .unwrap();
        }
        if self.fail == Some(binding.slot) {
            Err(Error::Protocol)
        } else {
            Ok(())
        }
    }
    fn ussd_event(&mut self, _: &mut Work, _: &mut Backend, event: &Event) -> Result<()> {
        assert_eq!(event.notice.binding.slot, Slot::One);
        self.trace
            .borrow_mut()
            .push(Log::Ussd(event.route, event.registration_epoch));
        Ok(())
    }
    fn ussd_refresh(&mut self, _: &mut Work, _: &Backend, _: Binding) -> Result<()> {
        panic!("no worker was attached")
    }
}

fn binding(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 1,
    }
}

fn rig() -> (Work, Backend, Port, Views) {
    let mut b = Backend::new(NonZeroU32::new(1).unwrap());
    for slot in Slot::ALL {
        b.update_line(Line {
            owner: binding(slot),
            state: LineState::Home,
        })
        .unwrap();
    }
    let target = b
        .incoming(binding(Slot::One), 1, String::new(), None)
        .unwrap();
    let port = Port::default();
    let views = Views {
        target,
        trace: port.trace.clone(),
        fail: None,
        replace: false,
    };
    (Work::new(None), b, port, views)
}

// A directory is never a worker executable. Its contents are never read.
fn inert() -> rt::Config {
    let dir = File::open(env!("CARGO_MANIFEST_DIR")).unwrap();
    rt::Config {
        worker: dir.try_clone().unwrap(),
        marker_dir: dir,
        digest: [0; 32],
        wake: false,
    }
}

fn enabled() -> rt::Demand {
    rt::Demand {
        selected: true,
        switch_on: true,
        sim_ready: true,
        sim2_ready: true,
        ..Default::default()
    }
}

fn event(slot: Slot, route: Route) -> Event {
    let binding = binding(slot);
    let key = Key {
        binding,
        serial: 29,
    };
    let kind = match route {
        Route::Ussi => NoticeKind::Ussi(UssiEvent::Invalid { token: 42 }),
        Route::Voice => NoticeKind::Publish(EventKind::Registered),
        Route::Withdraw => NoticeKind::Withdraw(EventKind::Unregistered(Reason::Expired)),
        Route::Owner => NoticeKind::Publish(EventKind::AlarmUnavailable),
        Route::Execute => NoticeKind::Action(Output::Send {
            key,
            source: Source::Idle,
            deadline_ns: 111,
            transmission: Transmission::Packet {
                epoch: 5,
                answer: true,
                text: String::new(),
            },
        }),
    };
    Event {
        worker_epoch: 7,
        registration_epoch: Some(5),
        route,
        notice: rt::Notice {
            binding,
            serial: None,
            operation: (route == Route::Execute).then_some(Operation::Dispatch(key)),
            kind,
        },
    }
}

fn update(events: Vec<Event>) -> Update {
    Update {
        events,
        ..Default::default()
    }
}

#[test]
fn empty_and_disabled_turns_have_no_worker_no_registration_and_no_external_reader() {
    let (mut w, mut b, mut p, mut c) = rig();
    assert_eq!(w.ims_step(&mut b, &mut p, &mut c), Err(Error::Unsupported));
    p.io = Some(());
    w.ims_step(&mut b, &mut p, &mut c).unwrap();
    for slot in Slot::ALL {
        let owner = binding(slot);
        assert_eq!(
            w.ims_update(&b, owner, rt::Demand::default()),
            Ok(rt::Decision::Disabled)
        );
        assert_eq!(
            w.ims_attach(&b, owner, inert(), &mut p),
            Err(Error::WrongState)
        );
        assert_eq!(
            w.ims_input(&mut b, owner, rt::Input::Tick, &mut p, &mut c),
            Err(Error::Stale)
        );
        assert!(!w.ims_reader_available(owner));
        assert!(w
            .ims_ussd_registration(owner, ussd::Policy::default())
            .is_none());
    }
    assert!(p
        .trace
        .borrow()
        .iter()
        .all(|l| matches!(l, Log::Ports | Log::Doubts(_))));
    assert_eq!(w.ims_poll_fds(), [-1; 4]);
    assert_eq!(w.ims_deadline_ns(), None);
    w.ims_shutdown().unwrap();
    assert!(w.ims_drained());
}

#[test]
fn both_slots_need_ports_admission_and_an_explicit_start_for_each_attach() {
    let (mut w, b, mut p, _) = rig();
    for slot in Slot::ALL {
        let owner = binding(slot);
        assert_eq!(w.ims_update(&b, owner, enabled()), Ok(rt::Decision::Start));
        p.io = None;
        assert_eq!(
            w.ims_attach(&b, owner, inert(), &mut p),
            Err(Error::Unsupported)
        );
        p.io = Some(());
        p.deny = true;
        let serial = w.serial + 1;
        let attempt = rt::Attempt {
            binding: owner,
            serial,
            kind: rt::Kind::Attach,
        };
        p.trace.borrow_mut().clear();
        assert_eq!(
            w.ims_attach(&b, owner, inert(), &mut p),
            Err(Error::Rejected)
        );
        assert_eq!(
            w.ims_attach(&b, owner, inert(), &mut p),
            Err(Error::WrongState)
        );
        assert_eq!(
            *p.trace.borrow(),
            [Log::Ports, Log::Admit(attempt), Log::Ports]
        );
        p.deny = false;
        assert_eq!(w.ims_update(&b, owner, enabled()), Ok(rt::Decision::Start));
        p.trace.borrow_mut().clear();
        let admitted = rt::Attempt {
            serial: w.serial + 1,
            ..attempt
        };
        assert_eq!(
            w.ims_attach(&b, owner, inert(), &mut p),
            Err(Error::Rejected)
        );
        assert_eq!(
            *p.trace.borrow(),
            [
                Log::Ports,
                Log::Admit(admitted),
                Log::Finish(admitted, Err(Error::Rejected))
            ]
        );
        assert_eq!(w.ims_update(&b, owner, enabled()), Ok(rt::Decision::Start));
        w.ims_stop(owner).unwrap();
        assert_eq!(
            w.ims_attach(&b, owner, inert(), &mut p),
            Err(Error::WrongState)
        );
    }
    assert!(w.ims_drained());
}

#[test]
fn one_controller_preserves_both_consumer_orders_and_the_original_target() {
    let (mut w, mut b, mut p, mut c) = rig();
    let mut turn = Turn {
        work: &mut w,
        backend: &mut b,
        owner: &mut p,
        consumers: &mut c,
    };
    for [first, second] in [Slot::ALL, [Slot::Two, Slot::One]] {
        turn.owner.trace.borrow_mut().clear();
        let events = vec![
            event(first, Route::Voice),
            event(Slot::One, Route::Ussi),
            event(second, Route::Owner),
            event(Slot::One, Route::Withdraw),
            event(Slot::Two, Route::Withdraw),
        ];
        turn.route(
            update(events),
            |_, _| Some(7),
            |_, _, _| panic!("not an action"),
        )
        .unwrap();
        assert_eq!(
            *turn.owner.trace.borrow(),
            [
                Log::Doubts(vec![]),
                Log::Target(first),
                Log::Voice(Route::Voice, first),
                Log::Ussd(Route::Ussi, Some(5)),
                Log::Notice(second),
                Log::Target(Slot::One),
                Log::Voice(Route::Withdraw, Slot::One),
                Log::Ussd(Route::Withdraw, Some(5)),
                Log::Target(Slot::Two),
                Log::Voice(Route::Withdraw, Slot::Two),
            ]
        );
    }
}

#[test]
fn failed_voice_cleanup_still_closes_ussi_and_only_blocks_its_own_actions() {
    let (mut w, mut b, mut p, mut c) = rig();
    c.fail = Some(Slot::One);
    let loss = event(Slot::One, Route::Withdraw);
    let old = event(Slot::One, Route::Execute);
    let other = event(Slot::Two, Route::Execute);
    let failed = Stamp::from(&loss);
    let refused = Stamp::from(&old);
    let action = Action {
        stamp: Stamp::from(&other),
        mm_serial: 1,
        deadline_ns: Some(111),
    };
    let mut turn = Turn {
        work: &mut w,
        backend: &mut b,
        owner: &mut p,
        consumers: &mut c,
    };
    assert_eq!(
        turn.route(
            update(vec![loss, old, other]),
            |_, _| Some(7),
            |_, binding, e| {
                assert_eq!(binding.slot, Slot::Two);
                Ok(e.notice)
            }
        ),
        Err(Error::Protocol)
    );
    assert_eq!(
        *p.trace.borrow(),
        [
            Log::Doubts(vec![]),
            Log::Target(Slot::One),
            Log::Voice(Route::Withdraw, Slot::One),
            Log::Ussd(Route::Withdraw, Some(5)),
            Log::Reject(failed, Error::Protocol),
            Log::Reject(refused, Error::InProgress),
            Log::Reserve(action),
            Log::Enqueue(action)
        ]
    );
}

#[test]
fn retiring_callback_must_not_reach_a_replacement_generation() {
    let (mut w, mut b, mut p, mut c) = rig();
    c.replace = true;
    let loss = event(Slot::One, Route::Withdraw);
    let failed = Stamp::from(&loss);
    let mut turn = Turn {
        work: &mut w,
        backend: &mut b,
        owner: &mut p,
        consumers: &mut c,
    };
    assert_eq!(
        turn.route(
            update(vec![loss]),
            |_, _| Some(7),
            |_, _, _| panic!("not an action")
        ),
        Err(Error::Stale)
    );
    assert_eq!(b.line(Slot::One).owner.generation, 2);
    assert_eq!(
        *p.trace.borrow(),
        [
            Log::Doubts(vec![]),
            Log::Target(Slot::One),
            Log::Voice(Route::Withdraw, Slot::One),
            Log::Reject(failed, Error::Stale),
        ]
    );
}

#[test]
fn a_replaced_view_only_reports_a_wait_proved_for_the_original_worker() {
    for slot in Slot::ALL {
        let old = binding(slot);
        for (code, signal, planned, rc) in [
            (Some(0), None, true, 0),
            (Some(255), None, false, 255),
            (None, Some(9), false, -9),
            (None, Some(64), false, -64),
        ] {
            let exit = || {
                let mut e = event(slot, Route::Withdraw);
                e.notice.kind = NoticeKind::Withdraw(EventKind::Exited {
                    code,
                    signal,
                    planned,
                });
                e
            };
            let mut p = Port::default();
            for (bad_code, bad_signal) in [
                (Some(0), Some(1)),
                (None, None),
                (Some(-1), None),
                (Some(256), None),
                (None, Some(0)),
                (None, Some(65)),
            ] {
                let mut bad = exit();
                bad.notice.kind = NoticeKind::Withdraw(EventKind::Exited {
                    code: bad_code,
                    signal: bad_signal,
                    planned,
                });
                assert_eq!(
                    stale_view(&mut p, bad, |_, _| panic!("malformed wait")),
                    Err(Error::Stale)
                );
            }
            for case in 0..10 {
                let mut e = exit();
                let mut proof = Some((rc, planned));
                match case {
                    0 => e.worker_epoch = 0,
                    1 => e.worker_epoch += 1,
                    2 => e.notice.binding.generation += 1,
                    3 => e.notice.binding.slot = Slot::ALL[1 - slot as usize],
                    4 => e.notice.serial = Some(8),
                    5 => e.notice.operation = event(slot, Route::Execute).notice.operation,
                    6 => e.route = Route::Voice,
                    7 => proof = None,
                    8 => proof = Some((rc + 1, planned)),
                    _ => proof = Some((rc, !planned)),
                }
                assert_eq!(
                    stale_view(&mut p, e, |b, epoch| {
                        if (b, epoch) == (old, 7) {
                            proof
                        } else {
                            None
                        }
                    }),
                    Err(Error::Stale)
                );
            }
            assert!(p.trace.borrow().is_empty());
            let mut expected = Stamp::from(&exit());
            expected.route = Route::Owner;
            assert_eq!(
                stale_view(&mut p, exit(), |b, epoch| {
                    assert_eq!((b, epoch), (old, 7));
                    Some((rc, planned))
                }),
                Err(Error::Stale)
            );
            assert_eq!(
                *p.trace.borrow(),
                [
                    Log::Exit(expected, code, signal, planned),
                    Log::Notice(slot),
                ]
            );
        }
    }
}

#[test]
fn old_worker_and_invalid_ussi_are_not_delivered_to_a_new_consumer() {
    let (mut w, mut b, mut p, mut c) = rig();
    let mut old = event(Slot::One, Route::Voice);
    old.worker_epoch = 6;
    let mut absent = event(Slot::One, Route::Ussi);
    absent.registration_epoch = None;
    let events = vec![old, absent, event(Slot::Two, Route::Ussi)];
    let expected: Vec<_> = events
        .iter()
        .map(|e| Log::Reject(Stamp::from(e), Error::Stale))
        .collect();
    let mut turn = Turn {
        work: &mut w,
        backend: &mut b,
        owner: &mut p,
        consumers: &mut c,
    };
    assert_eq!(
        turn.route(
            update(events),
            |_, _| Some(7),
            |_, _, _| panic!("not an action")
        ),
        Err(Error::Stale)
    );
    assert_eq!(p.trace.borrow()[1..], expected);
}

#[test]
fn journal_reservation_precedes_final_controller_check_and_has_no_retry() {
    for slot in Slot::ALL {
        for denied in [true, false] {
            let (mut w, mut b, mut p, mut c) = rig();
            p.deny = denied;
            let offer = event(slot, Route::Execute);
            let action = Action {
                stamp: Stamp::from(&offer),
                mm_serial: 1,
                deadline_ns: Some(111),
            };
            let mut count = 0;
            let expected = if denied {
                Error::Rejected
            } else {
                Error::Timeout
            };
            let trace = p.trace.clone();
            let mut turn = Turn {
                work: &mut w,
                backend: &mut b,
                owner: &mut p,
                consumers: &mut c,
            };
            assert_eq!(
                turn.route(
                    update(vec![offer]),
                    |_, _| Some(7),
                    |_, _, _| {
                        assert_eq!(trace.borrow().last(), Some(&Log::Reserve(action)));
                        count += 1;
                        Err(Error::Timeout)
                    }
                ),
                Err(expected)
            );
            turn.drain(Update::default()).unwrap();
            assert_eq!(count, usize::from(!denied));
            assert_eq!(
                *trace.borrow(),
                [
                    Log::Doubts(vec![]),
                    Log::Reserve(action),
                    Log::Reject(action.stamp, expected),
                    Log::Doubts(vec![]),
                ]
            );
        }
    }
}

#[test]
fn pipe_receipt_never_confirms_an_external_command_or_retries_unknown() {
    for slot in Slot::ALL {
        let (mut w, mut b, mut p, mut c) = rig();
        let binding = binding(slot);
        let receipt = rt::Receipt {
            key: Key {
                binding,
                serial: 61,
            },
            serial: Some(8),
            delivery: rt::Delivery::Unknown,
        };
        let attempt = rt::Attempt {
            binding,
            serial: 8,
            kind: rt::Kind::Hangup,
        };
        let result = admitted(&mut p, |admit| {
            admit(attempt)?;
            Ok(Some(receipt))
        })
        .unwrap();
        assert_eq!(result, Some(receipt));
        let doubt = rt::Doubt {
            key: receipt.key,
            serial: receipt.serial,
            space: rt::Space::Pipe,
        };
        let completion = Completion {
            worker_epoch: 7,
            operation: Operation::Pipe(receipt.key),
            serial: receipt.serial,
            result: ResultOf::Pipe(rt::Delivery::Unknown),
        };
        let action = event(slot, Route::Execute);
        let stamp = Stamp::from(&action);
        let mut turn = Turn {
            work: &mut w,
            backend: &mut b,
            owner: &mut p,
            consumers: &mut c,
        };
        assert_eq!(
            turn.route(
                Update {
                    completed: vec![completion],
                    uncertain: vec![doubt],
                    events: vec![action]
                },
                |_, _| Some(7),
                |_, _, _| panic!("blocked by Unknown")
            ),
            // The trace below has the refusal of this one action.
            Ok(())
        );
        assert_eq!(
            *p.trace.borrow(),
            [
                Log::Admit(attempt),
                Log::Finish(attempt, Ok(Some(receipt))),
                Log::Complete(completion),
                Log::Doubts(vec![doubt]),
                Log::Reject(stamp, Error::InProgress),
            ]
        );
    }
}

#[test]
fn unowned_commands_and_packets_fail_before_authorization() {
    let (mut w, mut b, mut p, mut c) = rig();
    for slot in Slot::ALL {
        let stale = Binding {
            slot,
            generation: 2,
        };
        let serial = w.next_serial().unwrap();
        assert_eq!(w.ims_update(&b, stale, enabled()), Err(Error::Stale));
        assert_eq!(w.ims_attach(&b, stale, inert(), &mut p), Err(Error::Stale));
        assert_eq!(
            w.ims_input(
                &mut b,
                stale,
                rt::Input::Packet { epoch: 5, text: "" },
                &mut p,
                &mut c
            ),
            Err(Error::Stale)
        );
        assert_eq!(
            w.ims_submit(&b, stale, serial, rt::Command::Hangup, &mut p),
            Err(Error::Stale)
        );
        assert_eq!(
            w.ims_submit(&b, binding(slot), serial + 1, rt::Command::Busy, &mut p),
            Err(Error::Stale)
        );
        assert_eq!(
            w.ims_observe(
                &b,
                stale,
                serial,
                rt::Observation::Error { epoch: 1 },
                &mut p
            ),
            Err(Error::Stale)
        );
        assert_eq!(
            submit(
                &mut w.ims,
                &b,
                binding(slot),
                serial,
                rt::Command::Hangup,
                &mut p
            ),
            Err(Error::Stale)
        );
    }
    assert!(p.trace.borrow().is_empty());
}

#[test]
fn control_verdict_and_next_step_never_share_a_journal_key() {
    use rt::service::dispatch::cp;
    let (mut w, mut b, mut p, mut c) = rig();
    for slot in Slot::ALL {
        let binding = binding(slot);
        let key = Key {
            binding,
            serial: 41,
        };
        let prior = Completion {
            worker_epoch: 7,
            operation: Operation::Cp { key, step: 0 },
            serial: None,
            result: ResultOf::Control(cp::Verdict::Refused),
        };
        let mut next = event(slot, Route::Execute);
        next.notice.operation = Some(Operation::Cp { key, step: 1 });
        next.notice.kind = NoticeKind::Action(Output::Cp(cp::Intent {
            outgoing_start: None,
            closes: false,
            sound: None,
            binding,
            token: cp::Token {
                serial: key.serial,
                step: 1,
            },
            command: cp::Command::Status,
            data: Vec::new(),
            wait: cp::Wait::Immediate,
        }));
        let action = Action {
            stamp: Stamp::from(&next),
            mm_serial: w.serial + 1,
            deadline_ns: None,
        };
        p.trace.borrow_mut().clear();
        let mut turn = Turn {
            work: &mut w,
            backend: &mut b,
            owner: &mut p,
            consumers: &mut c,
        };
        turn.route(
            Update {
                events: vec![next],
                completed: vec![prior],
                uncertain: vec![],
            },
            |_, _| Some(7),
            |_, _, e| Ok(e.notice),
        )
        .unwrap();
        assert_eq!(
            *p.trace.borrow(),
            [
                Log::Complete(prior),
                Log::Doubts(vec![]),
                Log::Reserve(action),
                Log::Enqueue(action)
            ]
        );
    }
}
