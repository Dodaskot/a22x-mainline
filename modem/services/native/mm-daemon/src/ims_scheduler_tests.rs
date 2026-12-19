//! In-memory inputs and typed outputs only. No worker, network, bus,
//! signaling endpoint, hardware, subscription data or other service.
use super::super::{
    ims_adapter::{Event, Route},
    ims_pump::{Owner as _, Stamp},
};
use super::*;
use a22x_telephony::subscription::{Line, LineState};
use rt::{
    service::dispatch::{Source, Transmission},
    Key, Notice, NoticeKind, Output, Slot,
};
use std::{collections::VecDeque, num::NonZeroU32};

struct Script {
    input: VecDeque<Result<Feed<'static>>>,
    reads: usize,
    sent: Vec<Action>,
    records: Vec<Record>,
    handoff: Handoff,
}

impl Transport for Script {
    fn input(&mut self) -> Result<Option<Feed<'_>>> {
        self.reads += 1;
        self.input.pop_front().transpose()
    }
    fn handoff(&mut self, dispatch: Dispatch) -> Handoff {
        assert_eq!(dispatch.action.stamp.operation, dispatch.notice.operation);
        self.sent.push(dispatch.action);
        self.handoff
    }
    fn record(&mut self, record: Record) {
        self.records.push(record);
    }
}

fn binding(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 1,
    }
}

fn setup() -> (Scheduler, Work, Backend, Script) {
    let mut b = Backend::new(NonZeroU32::new(1).unwrap());
    for slot in Slot::ALL {
        b.update_line(Line {
            owner: binding(slot),
            state: LineState::Home,
        })
        .unwrap();
    }
    (
        Scheduler::default(),
        Work::new(None),
        b,
        Script {
            input: VecDeque::new(),
            reads: 0,
            sent: vec![],
            records: vec![],
            handoff: Handoff::Submitted,
        },
    )
}

fn offer(slot: Slot, serial: u64, step: Option<u8>) -> Dispatch {
    let binding = binding(slot);
    let key = Key { binding, serial };
    let (operation, deadline_ns, output) = if let Some(step) = step {
        (
            Operation::Cp { key, step },
            None,
            Output::Cp(cp::Intent {
                binding,
                token: cp::Token { serial, step },
                command: cp::Command::Status,
                wait: cp::Wait::Verdict { quick: true },
                data: vec![],
            }),
        )
    } else {
        (
            Operation::Dispatch(key),
            Some(150),
            Output::Send {
                key,
                source: Source::Idle,
                deadline_ns: 150,
                transmission: Transmission::Packet {
                    epoch: 5,
                    answer: true,
                    text: String::new(),
                },
            },
        )
    };
    let stamp = Stamp {
        binding,
        worker_epoch: 7,
        registration_epoch: Some(5),
        operation: Some(operation),
        serial: None,
        route: Route::Execute,
    };
    Dispatch {
        action: Action {
            stamp,
            mm_serial: 10 + serial,
            deadline_ns,
        },
        notice: Notice {
            binding,
            serial: None,
            operation: Some(operation),
            kind: NoticeKind::Action(output),
        },
    }
}

#[test]
fn empty_turn_uses_live_controller_without_attaching_or_opening_a_reader() {
    let (mut scheduler, mut work, mut b, mut io) = setup();
    assert!(scheduler.idle(&work));
    for n in 1..=3 {
        let p = scheduler
            .turn(&mut work, &mut b, &mut (), [None; 2], 10, &mut io)
            .unwrap();
        assert_eq!(
            p,
            Progress {
                turn: n,
                ..Progress::default()
            }
        );
    }
    assert_eq!(io.reads, 3);
    assert!(io.sent.is_empty() && io.records.is_empty());
    assert_eq!(scheduler.deadline_ns(&work), None);
    assert_eq!(scheduler.poll_fds(&work), [-1; 4]);
    for slot in Slot::ALL {
        assert!(!scheduler.reader_available(&work, binding(slot)));
        assert!(!scheduler.holds(binding(slot)));
    }
}

#[test]
fn delayed_outcome_is_taken_before_the_next_input_and_never_resubmitted() {
    for slot in Slot::ALL {
        let (mut scheduler, mut work, mut b, mut io) = setup();
        let a = offer(slot, 3, None).action;
        scheduler.deferred = Some((a.stamp.binding, negative(a, true).unwrap()));
        assert!(scheduler.holds(a.stamp.binding));
        assert!(!scheduler.idle(&work));
        assert_eq!(scheduler.deadline_ns(&work), Some(0));
        // No worker exists to accept the synthetic feedback.
        assert_eq!(
            scheduler.turn(&mut work, &mut b, &mut (), [None; 2], 1, &mut io),
            Err(Error::Stale)
        );
        assert!(scheduler.deferred.is_none());
        assert_eq!(io.reads, 0);
        let p = scheduler
            .turn(&mut work, &mut b, &mut (), [None; 2], 2, &mut io)
            .unwrap();
        assert_eq!(p.turn, 2);
        assert!(!p.input && !p.issued && io.sent.is_empty());
        assert_eq!(io.reads, 1);
    }
}

#[test]
fn handoff_never_invents_confirmation_or_turns_uncertainty_into_a_refusal() {
    for slot in Slot::ALL {
        for step in [None, Some(2)] {
            let (_, _, _, mut io) = setup();
            let a = offer(slot, 3, step).action;
            let key = Key {
                binding: binding(slot),
                serial: 3,
            };
            assert!(handoff(&mut io, offer(slot, 2, step)).unwrap().is_none());
            io.handoff = Handoff::Rejected;
            let Some(Feed::Result { action, input }) =
                handoff(&mut io, offer(slot, 3, step)).unwrap()
            else {
                panic!()
            };
            assert_eq!(action, a);
            match input {
                rt::Input::Cp(cp::Event::SendFailed(t)) => {
                    assert_eq!((t.serial, Some(t.step)), (key.serial, step));
                }
                rt::Input::Delivery {
                    key: k,
                    outcome: rt::Outcome::Rejected,
                } => {
                    assert_eq!(k, key);
                    assert!(step.is_none());
                }
                _ => panic!(),
            }
            io.handoff = Handoff::Unknown;
            let Some(Feed::Unknown(action)) = handoff(&mut io, offer(slot, 4, step)).unwrap()
            else {
                panic!()
            };
            assert_eq!(action, offer(slot, 4, step).action);
            let key = Key { serial: 4, ..key };
            match negative(action, true).unwrap() {
                rt::Input::Cp(cp::Event::SendUnknown(t)) => {
                    assert_eq!((t.serial, Some(t.step)), (key.serial, step))
                }
                rt::Input::Delivery {
                    key: k,
                    outcome: rt::Outcome::Unknown,
                } => {
                    assert_eq!(k, key);
                    assert!(step.is_none());
                }
                _ => panic!(),
            }
            assert_eq!(io.sent, [offer(slot, 2, step).action, a, action]);
            assert_eq!(io.reads, 0);
        }
    }
}

#[test]
fn one_refused_head_per_turn_with_the_original_binding_and_no_duplicate() {
    for [first, second] in [Slot::ALL, [Slot::Two, Slot::One]] {
        let (mut scheduler, mut work, mut b, mut io) = setup();
        let mut ports = ();
        let mut owner = scheduler.owner(&mut ports, [Some(binding(Slot::One)), None]);
        for d in [offer(first, 1, None), offer(second, 2, Some(0))] {
            owner.reserve(d.action).unwrap();
            owner.enqueue(d.action, d.notice);
        }
        assert!(!scheduler.idle(&work));
        assert_eq!(scheduler.deadline_ns(&work), Some(0));
        assert_eq!(
            scheduler.turn(&mut work, &mut b, &mut (), [None; 2], 150, &mut io),
            Err(Error::Timeout)
        );
        assert!(
            matches!(io.records.as_slice(), [Record::Rejected(s, Error::Timeout)] if s.binding == binding(first))
        );
        assert_eq!(
            scheduler.turn(&mut work, &mut b, &mut (), [None; 2], 151, &mut io),
            Err(Error::Stale)
        );
        assert!(
            matches!(io.records.last(), Some(Record::Rejected(s, Error::Stale)) if s.binding == binding(second))
        );
        let p = scheduler
            .turn(&mut work, &mut b, &mut (), [None; 2], 152, &mut io)
            .unwrap();
        assert_eq!(
            p,
            Progress {
                turn: 3,
                ..Progress::default()
            }
        );
        assert!(io.sent.is_empty());
        assert_eq!(io.records.len(), 2);
        assert!(scheduler.idle(&work));
    }
}

#[test]
fn records_are_fifo_bounded_and_keep_the_loop_immediately_ready() {
    let (mut s, mut w, mut b, mut io) = setup();
    let mut ports = ();
    let mut owner = s.owner(&mut ports, [None; 2]);
    for n in 0..=RECORD_BUDGET {
        owner
            .notice(Event {
                worker_epoch: n as u64 + 1,
                registration_epoch: None,
                route: Route::Owner,
                notice: Notice {
                    binding: binding(Slot::ALL[n % 2]),
                    serial: None,
                    operation: None,
                    kind: NoticeKind::Publish(rt::EventKind::AlarmUnavailable),
                },
            })
            .unwrap();
    }
    let p = s
        .turn(&mut w, &mut b, &mut (), [None; 2], 1, &mut io)
        .unwrap();
    assert_eq!(p.records, RECORD_BUDGET);
    assert_eq!(io.reads, 0);
    assert!(s.deadline_ns(&w).is_some_and(|t| t <= 1));
    let p = s
        .turn(&mut w, &mut b, &mut (), [None; 2], 2, &mut io)
        .unwrap();
    assert_eq!(p.records, 1);
    assert_eq!(io.reads, 1);
    assert!(s.idle(&w));
    for (n, record) in io.records.into_iter().enumerate() {
        assert!(
            matches!(record, Record::Notice(e) if e.worker_epoch == n as u64 + 1 && e.notice.binding == binding(Slot::ALL[n % 2]))
        );
    }
}

#[test]
fn bad_clock_unrelated_completion_and_missing_admission_cannot_issue_work() {
    let (mut s, mut w, mut b, mut io) = setup();
    let a = offer(Slot::One, 3, None).action;
    io.input.push_back(Ok(Feed::Result {
        action: a,
        input: negative(a, false).unwrap(),
    }));
    io.input.push_back(Ok(Feed::Unknown(a)));
    io.input.push_back(Err(Error::Aborted));
    for (now, error, reads) in [
        (2, Error::Stale, 1),
        (1, Error::Stale, 1),
        (3, Error::Stale, 2),
        (4, Error::Aborted, 3),
    ] {
        assert_eq!(
            s.turn(&mut w, &mut b, &mut (), [None; 2], now, &mut io),
            Err(error)
        );
        assert_eq!(io.reads, reads);
        assert!(io.sent.is_empty() && io.records.is_empty());
    }
    s.turn = u64::MAX;
    assert_eq!(
        s.turn(&mut w, &mut b, &mut (), [None; 2], 5, &mut io),
        Err(Error::TooMany)
    );
    assert_eq!(io.reads, 3);
}

#[test]
fn active_packet_and_tentative_response_remain_distinct() {
    let mut s = Scheduler::default();
    for slot in Slot::ALL {
        let owner = binding(slot);
        let ticket = rt::client::Ticket {
            owner,
            serial: 4,
            kind: rt::client::Kind::Refresh,
        };
        let response = Response {
            path: 8,
            message: "",
            peer: "2001:db8::1".parse().unwrap(),
            contact: "",
            desired: None,
        };
        let (b, i) = s.validate(Feed::Response { ticket, response }).unwrap();
        assert_eq!(b, owner);
        assert!(
            matches!(i, rt::Input::Response { ticket: t, response: r } if t == ticket && r.path == 8)
        );
        let (b, i) = s
            .validate(Feed::Packet {
                binding: owner,
                epoch: 5,
                text: "",
            })
            .unwrap();
        assert_eq!(b, owner);
        assert!(matches!(i, rt::Input::Packet { epoch: 5, text: "" }));
    }
}

#[test]
fn profile_borrows_the_same_journal_and_queue_as_the_owner() {
    let (mut s, w, _, _) = setup();
    let owner = binding(Slot::One);
    let a = rt::Attempt {
        binding: owner,
        serial: 10,
        kind: rt::Kind::Attach,
    };
    let marker = crate::transport::Attempt::fixture(0x1_0000_000a, owner, 10, 0);
    s.journal_mut().expect(a, marker).unwrap();
    let (q, j) = s.parts();
    assert!(std::ptr::eq(q, s.queue()) && std::ptr::eq(j, s.journal()));
    assert!(s.holds(owner) && !s.idle(&w));
    s.journal_mut().cancel_unissued(10, marker).unwrap();
    assert!(s.idle(&w) && !s.fault());
}
