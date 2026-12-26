//! Synthetic public line samples and unnamed AF_UNIX datagram pairs only.
use super::super::{
    ims_adapter::{Completion, Event},
    ims_pump::Stamp,
};
use super::*;
use a22x_ims_channel_native::{Route as Wire, Session};
use a22x_ims_line_native::{Ids, Line, Radio, Snapshot, Status};
use a22x_ims_runtime::{self as rt, Slot};
use std::os::unix::net::UnixDatagram;

pub(crate) fn session() -> Session {
    Session::new(
        "2001:db8::1".parse().unwrap(),
        "2001:db8::2".parse().unwrap(),
        None,
    )
    .unwrap()
}

fn scope(slot: Slot) -> Scope {
    Scope {
        binding: Binding {
            slot,
            generation: 1,
        },
        worker_epoch: 7,
        registration_epoch: 1,
    }
}

fn leg(n: u32) -> Leg {
    Leg {
        sequence: n,
        branch: n.into(),
    }
}

struct Public {
    line: Line,
    reads: usize,
    denied: bool,
}

impl Public {
    fn new(binding: Binding) -> Self {
        let mut line = Line::new(binding, "00101", None).unwrap();
        let radio = match binding.slot {
            Slot::One => Radio::Primary {
                card: Status::Ready,
                packet: 2,
                access: 1 << 14,
            },
            Slot::Two => {
                let sample = Snapshot::parse(b"version=2 run_ns=100 channel=195 boundary=1 card_event=3 cs_event=4 ps_event=5 epoch=1 events=6 status=READY cs=2 ps=6 cs_act=33 ps_act=33\n").unwrap();
                Radio::Secondary {
                    card: sample.key(),
                    sample,
                }
            }
        };
        assert!(line.network(binding, radio, Some(session())).unwrap().lte);
        Self {
            line,
            reads: 0,
            denied: false,
        }
    }
}
const BYTES: &[u8] = b"synthetic owner's record";
impl Values for Public {
    fn prepare(&mut self, output: &Output) -> Result<(Leg, Option<Initial<'_>>)> {
        let Output::Prepare { ticket, .. } = output else {
            return Err(Error::Protocol);
        };
        if ticket.kind != Kind::Initial {
            return Ok((leg(3), None));
        }
        let init = self.line.initial(
            output,
            "local",
            "reg@example.invalid",
            Ids {
                primary: 1,
                backup: None,
            },
        )?;
        Ok((leg(1), Some(init)))
    }

    fn protected(&mut self, h: registration::Handoff) -> Result<(u64, Leg, EndpointFields<'_>)> {
        assert_eq!(h.selected.id, 1);
        Ok((
            2,
            leg(2),
            EndpointFields {
                client_port: h.client_port,
                proxy_port: 5100,
                server: "synthetic",
                naming: Default::default(),
            },
        ))
    }

    fn record(&mut self, sub: &Submission) -> Result<Datagram<'_>> {
        self.reads += 1;
        assert_eq!(sub.attempt, 1);
        if self.denied {
            Err(Error::Rejected)
        } else {
            Ok(Datagram {
                bytes: BYTES,
                channel: None,
            })
        }
    }
}

fn channel(native: &mut Native, id: u64) -> UnixDatagram {
    let (a, b) = UnixDatagram::pair().unwrap();
    native.attach(Wire::datagram(id), a.into()).unwrap();
    b.set_nonblocking(true).unwrap();
    b
}

fn empty(peer: &UnixDatagram) {
    assert_eq!(
        peer.recv(&mut [0; 64]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

fn received_once(peer: &UnixDatagram) {
    let mut buf = [0; 64];
    let len = peer.recv(&mut buf).unwrap();
    assert_eq!(&buf[..len], BYTES);
    empty(peer);
}

pub(crate) fn fixture_line(binding: Binding) -> Line {
    Public::new(binding).line
}

fn job(s: Scope, serial: u64) -> Dispatch {
    fixture_dispatch(s, serial, 100)
}

pub(crate) fn fixture_dispatch(s: Scope, serial: u64, deadline_ns: u64) -> Dispatch {
    let key = Key {
        binding: s.binding,
        serial,
    };
    let ticket = Ticket {
        owner: s.binding,
        serial: s.registration_epoch,
        kind: Kind::Initial,
    };
    let output = if serial == 1 {
        Output::Prepare {
            key,
            ticket,
            session: session(),
            requested: 7200,
            deadline_ns,
        }
    } else {
        Output::Send {
            key,
            source: Source::Registration,
            deadline_ns,
            transmission: Transmission::Registration {
                ticket,
                path: 1,
                attempt: 1,
            },
        }
    };
    let operation = Some(Operation::Dispatch(key));
    let stamp = Stamp {
        binding: s.binding,
        worker_epoch: s.worker_epoch,
        registration_epoch: Some(s.registration_epoch),
        operation,
        serial: None,
        route: Route::Execute,
    };
    Dispatch {
        action: Action {
            stamp,
            mm_serial: 10 + serial,
            deadline_ns: Some(deadline_ns),
        },
        notice: rt::Notice {
            binding: s.binding,
            serial: None,
            operation,
            kind: NoticeKind::Action(output),
        },
    }
}

fn queued(slot: Slot) -> (Signaling, Public, UnixDatagram) {
    let s = scope(slot);
    let mut native = Native::new(s.binding, s.worker_epoch, s.registration_epoch).unwrap();
    let peer = channel(&mut native, 1);
    let mut signal = Signaling::new(native).unwrap();
    let mut values = Public::new(s.binding);
    assert_eq!(signal.handoff(job(s, 1), Some(s), 1), Handoff::Submitted);
    assert!(matches!(
        signal.consume(Some(s), 2, &mut values, || Ok(3)).unwrap(),
        Some(Feed::Result {
            input: Input::Begin { paths: [1], .. },
            ..
        })
    ));
    assert_eq!(signal.handoff(job(s, 2), Some(s), 4), Handoff::Submitted);
    assert!(signal.pending());
    assert_eq!(signal.deadline_ns(), Some(0));
    empty(&peer);
    (signal, values, peer)
}

fn delivery(feed: Option<Feed<'_>>, s: Scope, expected: Outcome) {
    let Some(Feed::Result {
        action,
        input: Input::Delivery { key, outcome },
    }) = feed
    else {
        panic!("missing delivery")
    };
    assert_eq!(action, job(s, 2).action);
    assert_eq!(
        key,
        Key {
            binding: s.binding,
            serial: 2
        }
    );
    assert_eq!(outcome, expected);
}

#[test]
fn the_issuer_must_still_own_the_same_line_worker_and_registration() {
    for slot in Slot::ALL {
        let s = scope(slot);
        let other = if slot == Slot::One {
            Slot::Two
        } else {
            Slot::One
        };
        for stale in [
            None,
            Some(scope(other)),
            Some(Scope {
                binding: Binding {
                    generation: 2,
                    ..s.binding
                },
                ..s
            }),
            Some(Scope {
                worker_epoch: 8,
                ..s
            }),
            Some(Scope {
                registration_epoch: 2,
                ..s
            }),
        ] {
            let (mut signal, mut v, peer) = queued(slot);
            delivery(
                signal.consume(stale, 5, &mut v, || panic!()).unwrap(),
                s,
                Outcome::Rejected,
            );
            assert!(signal
                .consume(Some(s), 6, &mut v, || panic!())
                .unwrap()
                .is_none());
            assert_eq!(signal.handoff(job(s, 2), Some(s), 7), Handoff::Rejected);
            assert_eq!(v.reads, 0);
            empty(&peer);
        }
    }
}

#[test]
fn expired_send_during_lookup_is_fenced_without_a_write() {
    let s = scope(Slot::Two);
    let (mut signal, mut v, peer) = queued(s.binding.slot);
    delivery(
        signal.consume(Some(s), 5, &mut v, || Ok(100)).unwrap(),
        s,
        Outcome::Unknown,
    );
    assert!(signal.parts().0.stopped());
    assert_eq!(v.reads, 1);
    assert_eq!(signal.handoff(job(s, 2), Some(s), 101), Handoff::Unknown);
    empty(&peer);
}

/// The phone slept, or the loop was held, past the deadline of a send
/// that was handed over and never written: a known refusal, no doubt.
#[test]
fn a_send_expired_before_its_turn_is_refused_without_a_doubt() {
    let s = scope(Slot::Two);
    let (mut signal, mut v, peer) = queued(s.binding.slot);
    delivery(
        signal.consume(Some(s), 100, &mut v, || panic!()).unwrap(),
        s,
        Outcome::Rejected,
    );
    assert_eq!(signal.uncertain(), None);
    assert!(!signal.parts().0.stopped());
    assert_eq!(v.reads, 0);
    assert_eq!(signal.handoff(job(s, 2), Some(s), 101), Handoff::Rejected);
    empty(&peer);
}

#[test]
fn one_local_write_never_implies_a_grant_or_a_second_submission() {
    for slot in Slot::ALL {
        let s = scope(slot);
        let (mut signal, mut v, peer) = queued(slot);
        assert_eq!(signal.handoff(job(s, 2), Some(s), 4), Handoff::Rejected);
        delivery(
            signal.consume(Some(s), 5, &mut v, || Ok(6)).unwrap(),
            s,
            Outcome::Confirmed,
        );
        assert!(signal.parts().0.epoch().is_none());
        assert!(matches!(
            signal.parts().0.state(),
            ExchangeState::Watching(_)
        ));
        assert!(signal
            .consume(Some(s), 7, &mut v, || panic!())
            .unwrap()
            .is_none());
        assert_eq!(signal.handoff(job(s, 2), Some(s), 8), Handoff::Rejected);
        assert_eq!(v.reads, 1);
        received_once(&peer);
    }
}

#[test]
fn provider_denial_and_clock_failure_are_final_without_a_write() {
    let s = scope(Slot::One);
    for denied in [true, false] {
        let (mut signal, mut v, peer) = queued(s.binding.slot);
        v.denied = denied;
        delivery(
            signal
                .consume(Some(s), 5, &mut v, || {
                    if denied {
                        Ok(6)
                    } else {
                        Err(Error::Aborted)
                    }
                })
                .unwrap(),
            s,
            Outcome::Rejected,
        );
        assert_eq!(signal.parts().0.state(), ExchangeState::Idle);
        assert_eq!(signal.uncertain(), None);
        assert_eq!(signal.handoff(job(s, 2), Some(s), 7), Handoff::Rejected);
        assert_eq!(signal.handoff(job(s, 3), Some(s), 8), Handoff::Rejected);
        assert_eq!(v.reads, 1);
        empty(&peer);
    }
}

#[test]
fn lost_peer_retains_unknown_and_stops_the_registration() {
    let s = scope(Slot::Two);
    let (mut signal, mut v, peer) = queued(s.binding.slot);
    drop(peer);
    delivery(
        signal.consume(Some(s), 5, &mut v, || Ok(6)).unwrap(),
        s,
        Outcome::Unknown,
    );
    let key = Some(Key {
        binding: s.binding,
        serial: 2,
    });
    assert_eq!(signal.uncertain(), key);
    assert_eq!(signal.parts().1.uncertain(), key);
    assert_eq!(signal.parts().0.uncertain(), key);
    assert!(signal.parts().0.stopped());
    assert_eq!(signal.handoff(job(s, 2), Some(s), 7), Handoff::Unknown);
    assert!(signal
        .consume(Some(s), 8, &mut v, || panic!())
        .unwrap()
        .is_none());
    assert_eq!(v.reads, 1);
}

#[test]
fn terminal_records_preempt_the_pending_action_only_for_its_owner() {
    let s = scope(Slot::One);
    for unknown in [false, true] {
        let (mut signal, mut v, peer) = queued(s.binding.slot);
        let action = job(s, 2).action;
        let done = |worker_epoch| {
            Record::Complete(Completion {
                worker_epoch,
                operation: action.stamp.operation.unwrap(),
                serial: None,
                result: ResultOf::Failed(Error::Timeout),
            })
        };
        signal.observe(&done(99), 5);
        assert!(signal.pending());
        let record = if unknown {
            Record::Unknown(action)
        } else {
            done(s.worker_epoch)
        };
        signal.observe(&record, 6);
        assert_eq!(signal.uncertain().is_some(), unknown);
        assert_eq!(
            signal.parts().0.state(),
            if unknown {
                ExchangeState::Stopped
            } else {
                ExchangeState::Idle
            }
        );
        assert_eq!(signal.handoff(job(s, 3), Some(s), 7), Handoff::Rejected);
        assert!(!signal.pending());
        assert!(signal
            .consume(Some(s), 7, &mut v, || panic!())
            .unwrap()
            .is_none());
        assert_eq!(v.reads, 0);
        empty(&peer);
    }
}

#[test]
fn exact_cancel_overtakes_queued_send() {
    let s = scope(Slot::Two);
    let (mut signal, mut v, peer) = queued(s.binding.slot);
    let ticket = signal.parts().0.ticket().unwrap();
    let cancel = Record::Notice(Event {
        worker_epoch: s.worker_epoch,
        registration_epoch: Some(s.registration_epoch),
        route: Route::Owner,
        notice: rt::Notice {
            binding: s.binding,
            operation: None,
            serial: None,
            kind: NoticeKind::Action(Output::Cancel {
                binding: s.binding,
                ticket,
            }),
        },
    });
    signal.observe(&cancel, 5);
    assert_eq!(signal.parts().0.state(), ExchangeState::Idle);
    assert!(signal
        .consume(Some(s), 6, &mut v, || panic!())
        .unwrap()
        .is_none());
    assert_eq!(v.reads, 0);
    empty(&peer);
}

#[test]
fn mismatched_scope_stamp_or_deadline_is_refused_before_lookup() {
    let s = scope(Slot::Two);
    for bad in 0..7 {
        let native = Native::new(s.binding, s.worker_epoch, s.registration_epoch).unwrap();
        let mut signal = Signaling::new(native).unwrap();
        let mut d = job(s, 1);
        let mut current = Some(s);
        let mut at = 1;
        match bad {
            0 => d.action.stamp.worker_epoch += 1,
            1 => d.action.stamp.registration_epoch = Some(2),
            2 => d.action.deadline_ns = Some(500),
            3 => d.notice.operation = None,
            4 => d.notice.binding.slot = Slot::One,
            5 => current = None,
            _ => at = 100,
        }
        assert_eq!(signal.handoff(d, current, at), Handoff::Rejected);
        assert!(!signal.pending());
        assert_eq!(signal.parts().0.state(), ExchangeState::Idle);
    }
}

#[test]
fn late_unknown_after_a_local_write_never_reenters_the_channel() {
    let s = scope(Slot::One);
    let (mut signal, mut v, peer) = queued(s.binding.slot);
    delivery(
        signal.consume(Some(s), 5, &mut v, || Ok(6)).unwrap(),
        s,
        Outcome::Confirmed,
    );
    received_once(&peer);
    let action = job(s, 2).action;
    signal.observe(&Record::Unknown(action), 7);
    assert_eq!(
        signal.uncertain(),
        Some(Key {
            binding: s.binding,
            serial: 2
        })
    );
    assert!(signal.parts().0.stopped());
    assert_eq!(signal.handoff(job(s, 2), Some(s), 8), Handoff::Unknown);
    assert_eq!(signal.handoff(job(s, 3), Some(s), 9), Handoff::Rejected);
    assert_eq!(
        signal.uncertain(),
        Some(Key {
            binding: s.binding,
            serial: 2
        })
    );
    assert_eq!(v.reads, 1);
    empty(&peer);
}

mod scheduler;
