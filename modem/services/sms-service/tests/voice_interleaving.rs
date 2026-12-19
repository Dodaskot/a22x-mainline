//! One shared backend, both slot orders, no transport, clock or private input.
use a22x_sms_service::*;
use a22x_telephony::{
    backend::{Action, Backend, CallState, Id, Outcome, Reason, SmsState, Start, State},
    subscription::{Binding, Line, LineState, Slot},
    Error,
};
use std::num::NonZeroU32;

const A: Binding = Binding {
    slot: Slot::One,
    generation: 3,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};
const ORDERS: [(Binding, Binding); 2] = [(A, B), (B, A)];
const OPEN: Context = Context {
    gate: Gate {
        owns_bus_name: true,
        present: true,
        blocked: false,
    },
    now_ns: 10,
};

struct Rig {
    s: Service,
    b: Backend,
}

impl Rig {
    fn new() -> Self {
        let mut b = Backend::new(NonZeroU32::MIN);
        for owner in [A, B] {
            b.update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
        }
        Self {
            s: Service::default(),
            b,
        }
    }
    fn draft(&mut self, owner: Binding, length: usize) -> Id {
        let method = Method::Create {
            number: "000".into(),
            text: "x".repeat(length),
            options: Default::default(),
        };
        let Admission::Created(message) = self
            .s
            .prepare(&mut self.b, None, Call { owner, serial: 0 }, OPEN, method)
            .unwrap()
        else {
            panic!("create")
        };
        assert_eq!(message.owner, owner);
        message.id
    }
    fn send(&mut self, owner: Binding, serial: u64, id: Id) -> Result<Admission, Error> {
        self.s.prepare(
            &mut self.b,
            None,
            Call { owner, serial },
            OPEN,
            Method::Send(id),
        )
    }
    fn enqueue(&mut self, owner: Binding, serial: u64, length: usize) -> Intent {
        let id = self.draft(owner, length);
        let Admission::Sending(job) = self.send(owner, serial, id).unwrap() else {
            panic!("send")
        };
        job
    }
    fn reserve(&mut self, tag: u64, prior: Option<Marker>) -> (Reservation, Marker) {
        let u = self.s.send_next(&mut self.b, OPEN).unwrap();
        assert!(u.replies.is_empty() && u.journal.is_none());
        let p = u.next.unwrap();
        let m = Marker {
            owner: p.intent.owner,
            tag,
        };
        assert_eq!(self.s.reserve(p, m), Ok(prior.map(Journal::Settle)));
        (p, m)
    }
    fn issue(&mut self, m: Marker, floor: u64, lookup: bool) -> Issued {
        let Dispatch::Issue(req) = self.s.request(&mut self.b, OPEN, m, Some(floor)).unwrap()
        else {
            panic!("not issued")
        };
        assert_eq!(matches!(req, Request::Lookup { .. }), lookup);
        let (marker, issued) = self.s.issued(&self.b).unwrap();
        assert_eq!(marker, m);
        assert_eq!(issued.ticket.owner(), m.owner);
        issued
    }
    fn ready(&mut self) -> Marker {
        let (_, lookup) = self.reserve(1, None);
        self.issue(lookup, 0, true);
        let u = self
            .s
            .observe(&mut self.b, OPEN, lookup, response(lookup.owner, 1, true))
            .unwrap();
        assert_eq!(u.step, Step::Ready);
        assert!(u.replies.is_empty() && u.journal.is_none());
        lookup
    }
    fn replace(&mut self, old: Binding) -> Binding {
        let owner = Binding {
            generation: old.generation + 1,
            ..old
        };
        self.b
            .update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
        owner
    }
    fn ring(&mut self, owner: Binding) -> Id {
        self.b.incoming(owner, 1, String::new(), None).unwrap()
    }
    fn idle(&mut self) {
        let u = self.s.send_next(&mut self.b, OPEN).unwrap();
        assert!(u.replies.is_empty() && u.journal.is_none() && u.next.is_none());
        assert_eq!(self.s.issued(&self.b), None);
    }
}

fn response(owner: Binding, seq: u64, lookup: bool) -> Event<'static> {
    let (command, kind, data): (u16, u8, &[u8]) = if lookup {
        (0x040a, 2, &[1; 12])
    } else {
        (0x0401, 3, &[0, 0, 0, 9])
    };
    Event {
        slot: owner.slot,
        sequence: Some(seq),
        command,
        kind,
        data,
    }
}

fn completion(job: Intent, result: Result<u8, Error>, uncertain: bool) -> Completion {
    Completion {
        intent: job,
        result,
        uncertain,
    }
}

#[test]
fn opposite_voice_after_reservation_stops_unissued_lookup_submit_and_tail() {
    for (owner, other) in ORDERS {
        for phase in 0..3 {
            let mut r = Rig::new();
            let job = r.enqueue(owner, 1, 161);
            let mut prior = (phase != 0).then(|| r.ready());
            if phase == 2 {
                let (_, part) = r.reserve(2, prior);
                r.issue(part, 1, false);
                let u =
                    r.s.observe(&mut r.b, OPEN, part, response(owner, 2, false))
                        .unwrap();
                assert_eq!(u.step, Step::Ready);
                prior = Some(part);
            }
            let (_, m) = r.reserve(3, prior);
            let call = r.ring(other);
            let Dispatch::Finished(u) = r.s.request(&mut r.b, OPEN, m, Some(3)).unwrap() else {
                panic!("issued across other SIM's incoming call at phase {phase}")
            };
            assert_eq!(u.step, Step::Rejected);
            assert_eq!(u.journal, Some(Journal::Settle(m)));
            assert_eq!(u.replies, [completion(job, Err(Error::Rejected), false)]);
            assert_eq!(r.b.unresolved(), None);
            assert_eq!(r.send(owner, 2, job.id), Err(Error::WrongState));
            r.idle();
            assert!(matches!(
                r.b.begin(call, Action::Answer, OPEN.now_ns),
                Ok(Start::Submit(_))
            ));
        }
    }
}

#[test]
fn stale_deferred_owner_completes_even_when_voice_blocks_following_job() {
    for (owner, other) in ORDERS {
        let mut r = Rig::new();
        let first = r.enqueue(owner, 1, 1);
        let stale = r.enqueue(other, 2, 1);
        let last = r.enqueue(owner, 3, 1);
        let (p, _) = r.reserve(1, None);
        let done = r.s.refuse(&mut r.b, p, OPEN.now_ns).unwrap();
        assert_eq!(
            done.replies,
            [completion(first, Err(Error::Rejected), false)]
        );
        let new = r.replace(other);
        let call = r.ring(new);
        let Start::Submit(voice) = r.b.begin(call, Action::Answer, OPEN.now_ns).unwrap() else {
            panic!("answer")
        };
        let u = r.s.send_next(&mut r.b, OPEN).unwrap();
        assert_eq!(
            u.replies,
            [completion(stale, Err(Error::WrongState), false)]
        );
        assert!(u.journal.is_none() && u.next.is_none());
        assert_eq!(r.s.outbox().head(), Some(last));
        assert_eq!(r.b.unresolved(), Some(voice));
        r.idle();
        r.b.finish(voice, Outcome::Confirmed, OPEN.now_ns).unwrap();
        r.idle();
        r.b.call_observed(new, call, CallState::Ended, Reason::Ended)
            .unwrap();
        let (next, _) = r.reserve(2, None);
        assert_eq!(next.intent, last);
        assert_eq!(next.ticket.deadline(), last.deadline_ns);
        assert_eq!(next.ticket.owner(), owner);
    }
}

#[test]
fn shared_reader_checks_generation_at_boundary_and_again_on_deferred_reply() {
    for (owner, other) in ORDERS {
        for source in [owner, other] {
            let mut r = Rig::new();
            let current = r.replace(owner);
            let job = r.enqueue(current, 1, 1);
            let (_, m) = r.reserve(1, None);
            let Dispatch::Finished(u) =
                r.s.request_from(&mut r.b, OPEN, m, Some((source, 1)))
                    .unwrap()
            else {
                panic!("foreign floor")
            };
            assert_eq!(u.replies, [completion(job, Err(Error::Aborted), false)]);
            assert_eq!(u.journal, Some(Journal::Settle(m)));
            assert_eq!(r.b.unresolved(), None);
            r.idle();

            let fresh = r.enqueue(current, 2, 1);
            let (_, lookup) = r.reserve(2, None);
            for (marker, seq, centre) in [
                (lookup, 2, true),
                (
                    Marker {
                        owner: current,
                        tag: 3,
                    },
                    3,
                    false,
                ),
            ] {
                if !centre {
                    assert_eq!(r.reserve(3, Some(lookup)).1, marker);
                }
                assert!(matches!(
                    r.s.request_from(&mut r.b, OPEN, marker, Some((current, seq - 1)))
                        .unwrap(),
                    Dispatch::Issue(_)
                ));
                let pending = r.s.issued(&r.b).unwrap();
                // A stale event has the current slot and a much newer cursor.
                // Neither the pending request nor its cursor may change.
                assert_eq!(
                    r.s.observe_from(
                        &mut r.b,
                        OPEN,
                        marker,
                        source,
                        response(current, 999, centre)
                    )
                    .unwrap_err(),
                    Error::Stale
                );
                assert_eq!(r.s.issued(&r.b), Some(pending));
                let u =
                    r.s.observe_from(
                        &mut r.b,
                        OPEN,
                        marker,
                        current,
                        response(current, seq, centre),
                    )
                    .unwrap();
                if centre {
                    assert_eq!(u.step, Step::Ready);
                    assert!(u.replies.is_empty() && u.journal.is_none());
                } else {
                    assert_eq!(u.replies, [completion(fresh, Ok(9), false)]);
                    assert_eq!(u.journal, Some(Journal::Settle(marker)));
                }
            }
            r.idle();
        }
    }
}

#[test]
fn owner_loss_before_or_after_issue_preserves_exact_fence_and_reply_order() {
    for (owner, other) in ORDERS {
        for replaced in [false, true] {
            for issued in [false, true] {
                let mut r = Rig::new();
                let job = r.enqueue(owner, 1, 161);
                let follower = r.enqueue(other, 2, 1);
                let prior = r.ready();
                let (p, m) = r.reserve(2, Some(prior));
                let write = issued.then(|| r.issue(m, 1, false));
                let call = r.ring(other);
                let mut lost = OPEN;
                let current = if replaced {
                    r.replace(owner)
                } else {
                    lost.gate.owns_bus_name = false;
                    owner
                };
                let u = if issued {
                    r.s.observe_from(&mut r.b, lost, m, owner, response(owner, 2, false))
                        .unwrap()
                } else {
                    let Dispatch::Finished(u) =
                        r.s.request_from(&mut r.b, lost, m, Some((owner, 1)))
                            .unwrap()
                    else {
                        panic!("issued after owner loss")
                    };
                    u
                };
                assert_eq!(u.step, Step::Aborted);
                assert_eq!(
                    u.replies,
                    [
                        completion(job, Err(Error::Aborted), issued),
                        completion(follower, Err(Error::Aborted), false),
                    ]
                );
                assert_eq!(
                    u.journal,
                    Some(if issued {
                        Journal::Fence(m)
                    } else {
                        Journal::Settle(m)
                    })
                );
                assert_eq!(r.b.unresolved(), issued.then_some(p.ticket));
                assert_eq!(
                    r.s.outbox().uncertain_ticket(owner.slot),
                    issued.then_some(p.ticket)
                );
                assert_eq!(r.s.outbox().uncertain_ticket(other.slot), None);
                assert_eq!(
                    r.b.object(call).unwrap().state,
                    State::Call(CallState::Incoming, Reason::Incoming)
                );
                assert_eq!(r.send(other, 3, follower.id), Err(Error::WrongState));
                if replaced {
                    assert!(r.s.list(&r.b, current.slot).is_empty());
                    assert_eq!(r.send(owner, 3, job.id), Err(Error::Stale));
                } else {
                    assert_eq!(r.send(owner, 3, job.id), Err(Error::WrongState));
                    let expected = if issued {
                        SmsState::Uncertain
                    } else {
                        SmsState::Failed
                    };
                    assert_eq!(r.s.view(&r.b, None, job.id).unwrap().state, expected);
                }
                r.idle();
                assert_eq!(
                    r.s.observe_from(&mut r.b, OPEN, m, owner, response(owner, 3, false))
                        .unwrap_err(),
                    Error::Stale
                );
                if let Some(write) = write {
                    assert_eq!(
                        r.s.write_failed(&mut r.b, OPEN.now_ns, m, write)
                            .unwrap_err(),
                        Error::Stale
                    );
                    assert_eq!(
                        r.b.begin(call, Action::Answer, OPEN.now_ns),
                        Err(Error::InProgress)
                    );
                    for binding in [current, other] {
                        let draft = r.draft(binding, 1);
                        assert_eq!(r.send(binding, 3, draft), Err(Error::WrongState));
                    }
                    assert_eq!(
                        r.s.reconcile(&mut r.b, p.ticket, 2, Outcome::Confirmed),
                        Err(Error::Stale)
                    );
                    assert_eq!(
                        r.s.reconcile(&mut r.b, p.ticket, 1, Outcome::Unknown),
                        Err(Error::Timeout)
                    );
                    assert_eq!(r.b.unresolved(), Some(p.ticket));
                    // Independent evidence for a prefix cannot resume its tail.
                    assert_eq!(
                        r.s.reconcile(&mut r.b, p.ticket, 1, Outcome::Confirmed),
                        Err(if replaced {
                            Error::Stale
                        } else {
                            Error::Rejected
                        })
                    );
                    assert_eq!(
                        r.s.reconcile(&mut r.b, p.ticket, 1, Outcome::Confirmed),
                        Err(Error::Stale)
                    );
                    assert_eq!(r.b.unresolved(), None);
                    assert!(!r.s.outbox().uncertain(owner.slot));
                }
                r.idle();
                assert!(matches!(
                    r.b.begin(call, Action::Answer, OPEN.now_ns),
                    Ok(Start::Submit(_))
                ));
            }
        }
    }
}

#[test]
fn incoming_after_issue_does_not_replace_receipt_or_replay_confirmed_prefix() {
    for (owner, other) in ORDERS {
        for length in [1, 161] {
            let mut r = Rig::new();
            let job = r.enqueue(owner, 1, length);
            let prior = r.ready();
            let (_, m) = r.reserve(2, Some(prior));
            let issued = r.issue(m, 1, false);
            let call = r.ring(other);
            let (poll, _) = r.s.poll(&mut r.b, OPEN, None).unwrap();
            assert!(poll.replies.is_empty() && poll.journal.is_none());
            assert_eq!(r.s.issued(&r.b), Some((m, issued)));
            assert_eq!(
                r.b.begin(call, Action::Answer, OPEN.now_ns),
                Err(Error::InProgress)
            );
            let u =
                r.s.observe_from(&mut r.b, OPEN, m, owner, response(owner, 2, false))
                    .unwrap();
            if length == 1 {
                assert_eq!(u.replies, [completion(job, Ok(9), false)]);
                assert_eq!(u.journal, Some(Journal::Settle(m)));
            } else {
                assert_eq!(u.step, Step::Ready);
                assert!(u.replies.is_empty() && u.journal.is_none());
                let u = r.s.send_next(&mut r.b, OPEN).unwrap();
                assert_eq!(u.replies, [completion(job, Err(Error::Rejected), false)]);
                assert_eq!(u.journal, Some(Journal::Settle(m)));
                assert!(u.next.is_none());
            }
            assert_eq!(
                r.s.write_failed(&mut r.b, OPEN.now_ns, m, issued)
                    .unwrap_err(),
                Error::Stale
            );
            assert_eq!(r.send(owner, 2, job.id), Err(Error::WrongState));
            r.idle();
            assert!(matches!(
                r.b.begin(call, Action::Answer, OPEN.now_ns),
                Ok(Start::Submit(_))
            ));
        }
    }
}

#[test]
fn unavailable_source_wins_over_competing_voice_and_retires_followers() {
    for (owner, other) in ORDERS {
        for boundary in [None, Some((other, 1)), Some((owner, 0))] {
            let mut r = Rig::new();
            let job = r.enqueue(owner, 1, 1);
            let follower = r.enqueue(other, 2, 1);
            let prev = r.ready();
            let (_, m) = r.reserve(2, Some(prev));
            r.ring(other);
            let Dispatch::Finished(u) = r.s.request_from(&mut r.b, OPEN, m, boundary).unwrap()
            else {
                panic!("issued without current cursor")
            };
            assert_eq!(
                u.replies,
                [
                    completion(job, Err(Error::Aborted), false),
                    completion(follower, Err(Error::Aborted), false),
                ]
            );
            assert_eq!(u.journal, Some(Journal::Settle(m)));
            assert_eq!(r.b.unresolved(), None);
            r.idle();
        }
    }
}

#[test]
fn unknown_voice_never_permits_sms_and_keeps_original_deferred_deadline() {
    for (owner, other) in ORDERS {
        let mut r = Rig::new();
        r.enqueue(owner, 1, 1);
        let pending = r.enqueue(owner, 2, 1);
        let (p, _) = r.reserve(1, None);
        let _done = r.s.refuse(&mut r.b, p, OPEN.now_ns).unwrap();
        let call = r.ring(other);
        let Start::Submit(voice) = r.b.begin(call, Action::Answer, OPEN.now_ns).unwrap() else {
            panic!("answer")
        };
        assert_eq!(
            r.b.finish(voice, Outcome::Unknown, OPEN.now_ns),
            Err(Error::Timeout)
        );
        let current = r.replace(other);
        let before = Context {
            now_ns: pending.deadline_ns - 1,
            ..OPEN
        };
        let u = r.s.send_next(&mut r.b, before).unwrap();
        assert!(u.replies.is_empty() && u.journal.is_none() && u.next.is_none());
        assert_eq!(r.s.outbox().head(), Some(pending));
        let at = Context {
            now_ns: pending.deadline_ns,
            ..OPEN
        };
        let u = r.s.send_next(&mut r.b, at).unwrap();
        assert_eq!(u.replies, [completion(pending, Err(Error::Timeout), false)]);
        assert!(u.journal.is_none() && u.next.is_none());
        assert_eq!(r.s.outbox().head(), None);
        assert_eq!(r.b.unresolved(), Some(voice));
        assert_eq!(
            r.s.reconcile(&mut r.b, voice, 1, Outcome::Confirmed),
            Err(Error::Stale)
        );
        assert_eq!(r.b.unresolved(), Some(voice));
        assert_eq!(r.b.line(other.slot).owner, current);
        let u = r.s.send_next(&mut r.b, at).unwrap();
        assert!(u.replies.is_empty() && u.journal.is_none() && u.next.is_none());
        assert_eq!(
            r.s.view(&r.b, None, pending.id).unwrap().state,
            SmsState::Failed
        );
    }
}

#[test]
fn same_subscription_and_ended_voice_do_not_trigger_cross_sim_refusal() {
    for (owner, other) in ORDERS {
        for ended in [false, true] {
            let mut r = Rig::new();
            let job = r.enqueue(owner, 1, 1);
            let (_, first) = r.reserve(1, None);
            let voice = if ended { other } else { owner };
            let call = r.ring(voice);
            r.b.call_observed(voice, call, CallState::Active, Reason::Accepted)
                .unwrap();
            if ended {
                r.b.call_observed(voice, call, CallState::Ended, Reason::Ended)
                    .unwrap();
            }
            r.issue(first, 0, true);
            let u =
                r.s.observe_from(&mut r.b, OPEN, first, owner, response(owner, 1, true))
                    .unwrap();
            assert_eq!(u.step, Step::Ready);
            let (_, m) = r.reserve(2, Some(first));
            r.issue(m, 1, false);
            let u =
                r.s.observe_from(&mut r.b, OPEN, m, owner, response(owner, 2, false))
                    .unwrap();
            assert_eq!(u.replies, [completion(job, Ok(9), false)]);
            assert_eq!(u.journal, Some(Journal::Settle(m)));
            assert_eq!(r.b.unresolved(), None);
            r.idle();
        }
    }
}

#[test]
fn polling_retires_only_unissued_head_and_invalidates_outstanding_proposal() {
    for (owner, other) in ORDERS {
        for phase in 0..3 {
            let mut r = Rig::new();
            let first = r.enqueue(owner, 1, 1);
            let second = r.enqueue(other, 2, 1);
            let proposal =
                (phase > 0).then(|| r.s.send_next(&mut r.b, OPEN).unwrap().next.unwrap());
            let m = Marker { owner, tag: 1 };
            if phase == 2 {
                assert_eq!(r.s.reserve(proposal.unwrap(), m), Ok(None));
            }
            r.ring(other);
            let (u, scan) = r.s.poll(&mut r.b, OPEN, None).unwrap();
            assert_eq!(scan, Scan::Unavailable);
            assert_eq!(u.replies, [completion(first, Err(Error::Rejected), false)]);
            assert_eq!(u.journal, (phase == 2).then_some(Journal::Settle(m)));
            assert_eq!(r.b.unresolved(), None);
            if let Some(p) = proposal {
                assert_eq!(r.s.reserve(p, m), Err(Error::Stale));
                assert_eq!(
                    r.s.refuse(&mut r.b, p, OPEN.now_ns).unwrap_err(),
                    Error::Stale
                );
                assert!(matches!(
                    r.s.request_from(&mut r.b, OPEN, m, Some((owner, 1))),
                    Err(Error::Stale)
                ));
            }
            let (p, _) = r.reserve(2, None);
            assert_eq!(p.intent, second);
            assert_eq!(p.ticket.owner(), other);
            assert_eq!(p.ticket.deadline(), second.deadline_ns);
        }
    }
}
