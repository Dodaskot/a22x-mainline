use a22x_sms_core::TIMEOUT_NS;
use a22x_sms_service::*;
use a22x_telephony::{
    backend::{Backend, Outcome, SmsState},
    subscription::{Binding, Line, LineState, Service as Preference, Slot},
    Error,
};
use std::num::NonZeroU32;

#[path = "lifecycle/resume.rs"]
mod resume;

const A: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 5,
};
const OPEN: Gate = Gate {
    owns_bus_name: true,
    present: true,
    blocked: false,
};
fn at(now_ns: u64) -> Context {
    Context { gate: OPEN, now_ns }
}
fn fixture() -> (Service, Backend) {
    let mut b = Backend::new(NonZeroU32::MIN);
    for owner in [A, B] {
        b.update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap()
    }
    (Service::default(), b)
}
fn create(s: &mut Service, b: &mut Backend, owner: Binding, length: usize) -> Message {
    let method = Method::Create {
        number: "(0) 00".into(),
        text: "a".repeat(length),
        options: Default::default(),
    };
    let Admission::Created(message) = s
        .prepare(b, None, Call { owner, serial: 0 }, at(0), method)
        .unwrap()
    else {
        panic!()
    };
    message
}
fn enqueue(s: &mut Service, b: &mut Backend, serial: u64, owner: Binding, len: usize) -> Message {
    let msg = create(s, b, owner, len);
    let Admission::Sending(job) = s
        .prepare(
            b,
            None,
            Call {
                owner: msg.owner,
                serial,
            },
            at(serial),
            Method::Send(msg.id),
        )
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(job.deadline_ns, TIMEOUT_NS + serial);
    msg
}
fn reserve(s: &mut Service, b: &mut Backend, tag: u64) -> (Reservation, Marker, Option<Journal>) {
    let u = s.send_next(b, at(10)).unwrap();
    assert!(u.replies.is_empty());
    let p = u.next.unwrap();
    let m = Marker {
        owner: p.intent.owner,
        tag,
    };
    (p, m, s.reserve(p, m).unwrap())
}
fn issue(s: &mut Service, b: &mut Backend, marker: Marker, floor: u64) {
    assert!(matches!(
        s.request(b, at(10), marker, Some(floor)).unwrap(),
        Dispatch::Issue(_)
    ));
}
fn event(slot: Slot, seq: u64, lookup: bool) -> Event<'static> {
    let (command, kind, data): (u16, u8, &[u8]) = if lookup {
        (0x040a, 2, &[1; 12])
    } else {
        (0x0401, 3, &[0, 0, 0, 42])
    };
    Event {
        slot,
        sequence: Some(seq),
        command,
        kind,
        data,
    }
}
fn first_submit(s: &mut Service, b: &mut Backend) -> Marker {
    let (lookup, m, j) = reserve(s, b, 1);
    assert_eq!(j, None);
    issue(s, b, m, 10);
    let (_, issued) = s.issued(b).unwrap();
    let u = s
        .observe(b, at(10), m, event(m.owner.slot, 11, true))
        .unwrap();
    assert_eq!(u.step, Step::Ready);
    assert_eq!(u.journal, None);
    let (part, n, j) = reserve(s, b, 2);
    assert_ne!(part, lookup);
    assert_eq!(j, Some(Journal::Settle(m)));
    assert_eq!(s.refuse(b, lookup, 10).unwrap_err(), Error::Stale);
    issue(s, b, n, 11);
    assert_eq!(s.write_failed(b, 10, m, issued).unwrap_err(), Error::Stale);
    assert_eq!(s.write_failed(b, 10, n, issued).unwrap_err(), Error::Stale);
    n
}

#[test]
fn gate_and_deadline_rechecked_after_reservation() {
    for case in 0..6 {
        let (mut s, mut b) = fixture();
        let msg = enqueue(&mut s, &mut b, 1, A, 1);
        enqueue(&mut s, &mut b, 2, B, 1);
        let (p, m, _) = reserve(&mut s, &mut b, 1);
        let mut ctx = at(10);
        let mut boundary = Some(0);
        match case {
            0 => ctx.now_ns = p.intent.deadline_ns,
            1 => ctx.gate.blocked = true,
            2 => ctx.gate.present = false,
            3 => ctx.gate.owns_bus_name = false,
            4 => boundary = None,
            _ => b
                .update_line(Line {
                    owner: Binding { generation: 2, ..A },
                    state: LineState::Home,
                })
                .unwrap(),
        }
        let Dispatch::Finished(u) = s.request(&mut b, ctx, m, boundary).unwrap() else {
            panic!()
        };
        assert_eq!(u.journal, Some(Journal::Settle(m)));
        assert_eq!(u.replies.len(), 2);
        assert_eq!(u.replies[0].intent.id, msg.id);
        for (i, r) in u.replies.iter().enumerate() {
            assert_eq!(r.intent.serial, 1 + i as u64);
            assert_eq!(
                r.result,
                Err(if case == 0 {
                    Error::Timeout
                } else {
                    Error::Aborted
                })
            );
            assert!(!r.uncertain);
        }
        assert!(b.unresolved().is_none());
        assert!(s.send_next(&mut b, ctx).unwrap().replies.is_empty());
        assert!(matches!(
            s.request(&mut b, ctx, m, Some(0)),
            Err(Error::Stale)
        ));
    }
}
#[test]
fn no_reissue_or_cross_lane_after_unknown() {
    let (mut s, mut b) = fixture();
    let msg = enqueue(&mut s, &mut b, 1, A, 161);
    enqueue(&mut s, &mut b, 2, B, 1);
    let m = first_submit(&mut s, &mut b);
    let (_, issued) = s.issued(&b).unwrap();
    assert!(matches!(
        s.request(&mut b, at(10), m, Some(11)),
        Err(Error::InProgress)
    ));
    let u = s.write_failed(&mut b, 11, m, issued).unwrap();
    assert_eq!(u.journal, Some(Journal::Fence(m)));
    assert!(u.replies[0].uncertain && !u.replies[1].uncertain);
    assert_eq!(s.view(&b, None, msg.id).unwrap().state, SmsState::Uncertain);
    let later = create(&mut s, &mut b, B, 1);
    assert_eq!(
        s.prepare(
            &mut b,
            None,
            Call {
                owner: B,
                serial: 3
            },
            at(12),
            Method::Send(later.id)
        ),
        Err(Error::WrongState)
    );
    assert_eq!(
        s.observe(&mut b, at(12), m, event(A.slot, 12, false))
            .unwrap_err(),
        Error::Stale
    );
    assert_eq!(
        s.reconcile(&mut b, issued.ticket, 2, Outcome::Confirmed),
        Err(Error::Stale)
    );
    assert!(s.outbox().uncertain(A.slot));
    assert_eq!(
        s.reconcile(&mut b, issued.ticket, 1, Outcome::Confirmed),
        Err(Error::Rejected)
    );
    assert!(!s.outbox().uncertain(A.slot));
    let u = s.send_next(&mut b, at(15)).unwrap();
    assert!(u.replies.is_empty() && u.next.is_none());
}
#[test]
fn multipart_boundary_and_correlation() {
    for regressed in [false, true] {
        let (mut s, mut b) = fixture();
        enqueue(&mut s, &mut b, 1, B, 161);
        let m = first_submit(&mut s, &mut b);
        let (_, issued) = s.issued(&b).unwrap();
        for marker in [
            Marker { tag: 1, ..m },
            Marker { owner: A, ..m },
            Marker {
                owner: Binding { generation: 6, ..B },
                ..m
            },
        ] {
            assert_eq!(
                s.observe(&mut b, at(10), marker, event(B.slot, 12, false))
                    .unwrap_err(),
                Error::Stale
            );
        }
        assert_eq!(
            s.observe(&mut b, at(10), m, event(A.slot, 12, false))
                .unwrap_err(),
            Error::Stale
        );
        assert_eq!(
            s.observe(&mut b, at(10), m, event(B.slot, 11, false))
                .unwrap()
                .step,
            Step::Ignored
        );
        assert_eq!(
            s.observe(&mut b, at(10), m, event(B.slot, 12, false))
                .unwrap()
                .step,
            Step::Ready
        );
        let u = s.send_next(&mut b, at(10)).unwrap();
        let p = u.next.unwrap();
        assert_eq!((p.part, p.total), (2, 2));
        assert!(s.send_next(&mut b, at(10)).unwrap().next.is_none());
        assert_eq!(s.reserve(p, m), Err(Error::Stale));
        let n = Marker { tag: 3, ..m };
        assert_eq!(s.reserve(p, n).unwrap(), Some(Journal::Settle(m)));
        if regressed {
            let Dispatch::Finished(u) = s.request(&mut b, at(10), n, Some(11)).unwrap() else {
                panic!()
            };
            assert_eq!(u.step, Step::Aborted);
            assert_eq!(u.journal, Some(Journal::Settle(n)));
            assert!(!u.replies[0].uncertain);
        } else {
            issue(&mut s, &mut b, n, 12);
            assert_eq!(
                s.write_failed(&mut b, 10, n, issued).unwrap_err(),
                Error::Stale
            );
            let u = s
                .observe(&mut b, at(10), n, event(B.slot, 13, false))
                .unwrap();
            assert_eq!(u.journal, Some(Journal::Settle(n)));
            assert_eq!(u.replies[0].result, Ok(42));
        }
    }
}
#[test]
fn queued_follower_and_terminal_draft_rules() {
    let (mut s, mut b) = fixture();
    let first = enqueue(&mut s, &mut b, 1, A, 1);
    let second = enqueue(&mut s, &mut b, 2, B, 1);
    let call = Call {
        owner: B,
        serial: 3,
    };
    for method in [Method::Send(second.id), Method::Delete(second.id)] {
        assert_eq!(
            s.prepare(&mut b, None, call, at(5), method),
            Err(Error::InProgress)
        );
    }
    assert_eq!(
        s.prepare(&mut b, None, call, at(5), Method::Delete(first.id)),
        Err(Error::InvalidArgs)
    );
    let u = s.send_next(&mut b, at(5)).unwrap();
    let reply = s.refuse(&mut b, u.next.unwrap(), 5).unwrap();
    assert_eq!(reply.replies[0].result, Err(Error::Rejected));
    assert!(reply.journal.is_none());
    assert_eq!(
        s.prepare(
            &mut b,
            None,
            Call { owner: A, ..call },
            at(5),
            Method::Send(first.id)
        ),
        Err(Error::WrongState)
    );
    let (p, m, _) = reserve(&mut s, &mut b, 1);
    assert_eq!(p.intent.id, second.id);
    issue(&mut s, &mut b, m, 0);
    assert_eq!(s.refuse(&mut b, p, 10).unwrap_err(), Error::InProgress);
    let (u, scan) = s.poll(&mut b, at(TIMEOUT_NS + 2), None).unwrap();
    assert_eq!(scan, Scan::Unavailable);
    assert_eq!(u.journal, Some(Journal::Settle(m)));
    assert!(!u.replies[0].uncertain);
    assert_eq!(s.deadline_ns(None), None);
}
#[test]
fn primary_withdrawal_skips_all_local_aliases_without_redirecting_a_sim2_draft() {
    let (_, mut b) = fixture();
    let mut s = Service::new(Routing::LegacySend);
    b.prefer(Preference::Messaging, B.slot);
    let x = enqueue(&mut s, &mut b, 1, A, 161);
    let y = enqueue(&mut s, &mut b, 2, A, 1);
    let ordinary = enqueue(&mut s, &mut b, 3, B, 1);
    assert_eq!((x.owner, y.owner, ordinary.owner), (B, B, B));
    b.update_line(Line {
        owner: Binding { generation: 2, ..A },
        state: LineState::Home,
    })
    .unwrap();
    let u = s.send_next(&mut b, at(10)).unwrap();
    assert_eq!(u.replies.len(), 2);
    for (reply, msg) in u.replies.iter().zip([x, y]) {
        assert_eq!(reply.intent.id, msg.id);
        assert_eq!(reply.result, Err(Error::WrongState));
        assert!(!reply.uncertain);
        assert_eq!(s.check_send(&b, B, msg.id, OPEN), Err(Error::Stale));
    }
    let p = u.next.unwrap();
    assert_eq!((p.intent.id, p.intent.owner), (ordinary.id, B));
    assert_eq!(p.ticket.deadline(), TIMEOUT_NS + 3);
    assert!(s.list(&b, A.slot).is_empty());
    assert_eq!(s.list(&b, B.slot), [ordinary.id]);
    assert!(u.journal.is_none() && s.issued(&b).is_none());
    let again = s.send_next(&mut b, at(11)).unwrap();
    assert!(again.next.is_none() && again.replies.is_empty());
}

#[test]
fn replacing_the_origin_of_a_redirected_send_cannot_credit_or_reissue_a_part() {
    for phase in 0..3 {
        let (_, mut b) = fixture();
        let mut s = Service::new(Routing::LegacySend);
        b.prefer(Preference::Messaging, B.slot);
        let original = enqueue(&mut s, &mut b, 1, A, 161);
        let follower = enqueue(&mut s, &mut b, 2, B, 1);
        let marker = if phase == 2 {
            first_submit(&mut s, &mut b)
        } else {
            let (_, m, _) = reserve(&mut s, &mut b, 1);
            if phase == 1 {
                issue(&mut s, &mut b, m, 10);
            }
            m
        };
        assert_eq!(marker.owner, B);
        let ticket = b.unresolved().unwrap();
        let current = Binding { generation: 2, ..A };
        b.update_line(Line {
            owner: current,
            state: LineState::Home,
        })
        .unwrap();
        let u = if phase == 0 {
            let Dispatch::Finished(u) = s
                .request_from(&mut b, at(11), marker, Some((B, 10)))
                .unwrap()
            else {
                panic!("request issued on an obsolete alias");
            };
            u
        } else {
            s.observe_from(&mut b, at(11), marker, B, event(B.slot, 12, phase == 1))
                .unwrap()
        };
        assert_eq!(u.step, Step::Aborted);
        assert_eq!(u.replies.len(), 2);
        let uncertain = phase == 2;
        assert_eq!(
            u.journal,
            Some(if uncertain {
                Journal::Fence(marker)
            } else {
                Journal::Settle(marker)
            })
        );
        for (c, msg) in u.replies.iter().zip([original, follower]) {
            assert_eq!(c.intent.id, msg.id);
            assert_eq!(c.result, Err(Error::Aborted));
            assert_eq!(c.uncertain, uncertain && msg == original);
            assert!(b.object(msg.id).unwrap().sms_reference.is_none());
        }
        assert_eq!(
            s.outbox().uncertain_ticket(B.slot),
            uncertain.then_some(ticket)
        );
        assert_eq!(b.unresolved(), uncertain.then_some(ticket));
        assert_eq!(
            s.observe_from(&mut b, at(12), marker, B, event(B.slot, 13, false))
                .unwrap_err(),
            Error::Stale
        );
        let later = s.send_next(&mut b, at(12)).unwrap();
        assert!(later.next.is_none() && later.replies.is_empty() && later.journal.is_none());
        if uncertain {
            b.prefer(Preference::Messaging, A.slot);
            for owner in [current, B] {
                let id = create(&mut s, &mut b, owner, 1).id;
                assert_eq!(
                    s.prepare(
                        &mut b,
                        None,
                        Call { owner, serial: 3 },
                        at(13),
                        Method::Send(id)
                    ),
                    Err(Error::WrongState)
                );
            }
            assert_eq!(b.unresolved(), Some(ticket));
        }
    }
}

#[test]
fn generation_and_explicit_legacy_routing() {
    let (_, mut b) = fixture();
    let mut s = Service::new(Routing::LegacySend);
    b.prefer(Preference::Messaging, B.slot);
    let msg = create(&mut s, &mut b, A, 1);
    assert_eq!(msg.owner, B);
    b.prefer(Preference::Messaging, A.slot);
    let a = Call {
        owner: A,
        serial: 1,
    };
    assert_eq!(
        s.prepare(&mut b, None, a, at(1), Method::Send(msg.id)),
        Err(Error::Stale)
    );
    assert_eq!(
        s.prepare(&mut b, None, a, at(1), Method::Store),
        Err(Error::Unsupported)
    );
    assert_eq!(
        s.prepare(
            &mut b,
            None,
            Call { owner: B, ..a },
            at(1),
            Method::Delete(msg.id)
        ),
        Err(Error::InvalidArgs)
    );
    let next = Binding { generation: 6, ..B };
    b.update_line(Line {
        owner: next,
        state: LineState::Home,
    })
    .unwrap();
    assert!(s.list(&b, A.slot).is_empty());
    assert_eq!(
        s.prepare(
            &mut b,
            None,
            Call { owner: B, ..a },
            at(2),
            Method::Send(msg.id)
        ),
        Err(Error::Stale)
    );
    let id = b.incoming(next, 1, "000".into(), Some("x".into())).unwrap();
    assert_eq!(
        s.prepare(
            &mut b,
            None,
            Call { owner: next, ..a },
            at(2),
            Method::Delete(id)
        ),
        Err(Error::Unsupported)
    );
    assert!(b.object(id).is_ok());
}

#[test]
fn loss_between_ack_and_next_reservation_never_replays_prefix() {
    for cancel in [false, true] {
        let (mut s, mut b) = fixture();
        let msg = enqueue(&mut s, &mut b, 1, A, 161);
        let m = first_submit(&mut s, &mut b);
        assert_eq!(
            s.observe(&mut b, at(10), m, event(A.slot, 12, false))
                .unwrap()
                .step,
            Step::Ready
        );
        let p = s.send_next(&mut b, at(11)).unwrap().next.unwrap();
        assert_eq!(p.part, 2);
        let u = if cancel {
            s.refuse(&mut b, p, 12).unwrap()
        } else {
            s.poll(&mut b, at(TIMEOUT_NS + 1), None).unwrap().0
        };
        assert_eq!(u.journal, Some(Journal::Settle(m)));
        assert_eq!(u.replies.len(), 1);
        assert_eq!(
            u.replies[0].result,
            Err(if cancel {
                Error::Rejected
            } else {
                Error::Timeout
            })
        );
        assert!(!u.replies[0].uncertain);
        assert_eq!(s.reserve(p, Marker { tag: 3, ..m }), Err(Error::Stale));
        assert_eq!(
            s.prepare(
                &mut b,
                None,
                Call {
                    owner: A,
                    serial: 2
                },
                at(TIMEOUT_NS + 2),
                Method::Send(msg.id)
            ),
            Err(Error::WrongState)
        );
        assert_eq!(
            s.prepare(
                &mut b,
                None,
                Call {
                    owner: A,
                    serial: 3
                },
                at(TIMEOUT_NS + 2),
                Method::Delete(msg.id)
            ),
            Ok(Admission::Deleted(msg))
        );
    }
}

#[test]
fn creation_never_falls_back_and_gate_is_closed_by_default() {
    let (_, mut b) = fixture();
    let mut s = Service::new(Routing::LegacySend);
    let msg = create(&mut s, &mut b, A, 1);
    let call = Call {
        owner: A,
        serial: 1,
    };
    assert_eq!(
        s.prepare(&mut b, None, call, Context::default(), Method::Send(msg.id)),
        Err(Error::WrongState)
    );
    b.prefer(Preference::Messaging, B.slot);
    b.update_line(Line {
        owner: B,
        state: LineState::Searching,
    })
    .unwrap();
    let method = Method::Create {
        number: "000".into(),
        text: "x".into(),
        options: Default::default(),
    };
    assert_eq!(
        s.prepare(&mut b, None, call, at(0), method),
        Err(Error::WrongState)
    );
    assert_eq!(s.list(&b, A.slot), [msg.id]);
    assert!(s.outbox().head().is_none());
}
