//! Jump the supplied BOOTTIME across a deadline. No sleeps, clock or I/O.
use super::*;

fn state(b: &mut Backend, owner: Binding, state: LineState) {
    b.update_line(Line { owner, state }).unwrap();
}

fn return_card(b: &mut Backend, old: Binding) -> Binding {
    let absent = Binding {
        generation: old.generation + 1,
        ..old
    };
    let fresh = Binding {
        generation: old.generation + 2,
        ..old
    };
    state(b, absent, LineState::Absent);
    state(b, fresh, LineState::Home);
    fresh
}

fn assert_waiting(u: Update) {
    assert_eq!(u.step, Step::Ignored);
    assert!(u.replies.is_empty() && u.journal.is_none() && u.next.is_none());
}

#[test]
fn wake_without_an_outstanding_write_expires_only_the_overdue_send() {
    for (owner, other) in [(A, B), (B, A)] {
        for phase in 0..3 {
            let (mut s, mut b) = fixture();
            let first = enqueue(&mut s, &mut b, 1, owner, 161);
            let second = enqueue(&mut s, &mut b, 7, other, 1);
            let previous = match phase {
                0 => None,
                1 => {
                    // A transport tag cannot stand in for the Send serial.
                    let (_, m, _) = reserve(&mut s, &mut b, 17);
                    issue(&mut s, &mut b, m, 10);
                    let u = s
                        .observe_from(&mut b, at(10), m, owner, event(owner.slot, 11, true))
                        .unwrap();
                    assert_eq!(u.step, Step::Ready);
                    Some(m)
                }
                _ => {
                    let m = first_submit(&mut s, &mut b);
                    let u = s
                        .observe_from(&mut b, at(10), m, owner, event(owner.slot, 12, false))
                        .unwrap();
                    assert_eq!(u.step, Step::Ready);
                    Some(m)
                }
            };
            for card in [owner, other] {
                state(&mut b, card, LineState::Searching);
            }
            assert_waiting(s.send_next(&mut b, at(11)).unwrap());
            let due = TIMEOUT_NS + 1;
            let (u, _) = s.poll(&mut b, at(due), None).unwrap();
            assert_eq!(u.step, Step::Timeout);
            assert_eq!(u.journal, previous.map(Journal::Settle));
            assert_eq!(u.replies.len(), 1);
            assert_eq!(u.replies[0].intent.id, first.id);
            assert_eq!(u.replies[0].result, Err(Error::Timeout));
            assert!(!u.replies[0].uncertain);
            assert!(u.next.is_none() && b.unresolved().is_none());
            assert_eq!(s.view(&b, None, first.id).unwrap().state, SmsState::Failed);
            assert_waiting(s.send_next(&mut b, at(due + 1)).unwrap());
            assert_eq!(s.deadline_ns(None), Some(TIMEOUT_NS + 7));
            assert_eq!(
                s.view(&b, None, second.id).unwrap().state,
                SmsState::Sending
            );
            state(&mut b, other, LineState::Roaming);
            let next = s.send_next(&mut b, at(due + 2)).unwrap();
            assert!(next.replies.is_empty() && next.journal.is_none());
            let p = next.next.unwrap();
            assert_eq!(
                (p.intent.id, p.ticket.owner(), p.ticket.deadline()),
                (second.id, other, TIMEOUT_NS + 7)
            );
            let m = Marker {
                owner: other,
                tag: 18,
            };
            assert_eq!(s.reserve(p, m), Ok(None));
            assert!(matches!(
                s.request_from(&mut b, at(due + 2), m, Some((other, 0))).unwrap(),
                Dispatch::Issue(Request::Lookup { owner: line }) if line == other
            ));
            if let Some(old) = previous {
                let current = s.issued(&b).unwrap();
                assert_eq!(
                    s.observe_from(
                        &mut b,
                        at(due + 3),
                        old,
                        owner,
                        event(owner.slot, 99, phase == 1)
                    )
                    .unwrap_err(),
                    Error::Stale
                );
                assert_eq!(s.issued(&b), Some(current));
            }
        }
    }
}

#[test]
fn a_deferred_searching_card_can_resume_but_its_replacement_cannot_claim_the_send() {
    for (owner, other) in [(A, B), (B, A)] {
        for replaced in [false, true] {
            let (mut s, mut b) = fixture();
            let first = enqueue(&mut s, &mut b, 1, owner, 1);
            let second = enqueue(&mut s, &mut b, 7, other, 1);
            let m = first_submit(&mut s, &mut b);
            for card in [owner, other] {
                state(&mut b, card, LineState::Searching);
            }
            let u = s
                .observe_from(
                    &mut b,
                    at(TIMEOUT_NS),
                    m,
                    owner,
                    event(owner.slot, 12, false),
                )
                .unwrap();
            assert_eq!(u.journal, Some(Journal::Settle(m)));
            assert_eq!(u.replies.len(), 1);
            assert_eq!(
                (u.replies[0].intent.id, u.replies[0].result),
                (first.id, Ok(42))
            );
            assert_waiting(s.poll(&mut b, at(TIMEOUT_NS + 1), None).unwrap().0);
            assert_waiting(s.send_next(&mut b, at(TIMEOUT_NS + 2)).unwrap());
            assert!(b.unresolved().is_none());
            let current = if replaced {
                return_card(&mut b, other)
            } else {
                state(&mut b, other, LineState::Home);
                other
            };
            let u = s.send_next(&mut b, at(TIMEOUT_NS + 6)).unwrap();
            assert!(u.journal.is_none());
            if replaced {
                assert!(u.next.is_none() && b.unresolved().is_none());
                assert_eq!(u.replies.len(), 1);
                assert_eq!(u.replies[0].intent.id, second.id);
                assert_eq!(u.replies[0].result, Err(Error::WrongState));
                assert!(!u.replies[0].uncertain);
                assert!(s.list(&b, current.slot).is_empty());
            } else {
                assert!(u.replies.is_empty());
                let p = u.next.unwrap();
                assert_eq!(
                    (p.intent.id, p.ticket.owner(), p.ticket.deadline()),
                    (second.id, other, TIMEOUT_NS + 7)
                );
            }
        }
    }
}

#[test]
fn late_second_part_after_resume_fences_once_even_if_card_transition_precedes_poll() {
    for (owner, other) in [(A, B), (B, A)] {
        for replaced in [false, true] {
            for poll_first in [false, true] {
                let (mut s, mut b) = fixture();
                let first = enqueue(&mut s, &mut b, 1, owner, 161);
                let second = enqueue(&mut s, &mut b, 7, other, 1);
                let prefix = first_submit(&mut s, &mut b);
                let u = s
                    .observe_from(&mut b, at(10), prefix, owner, event(owner.slot, 12, false))
                    .unwrap();
                assert_eq!(u.step, Step::Ready);
                let (p, m, journal) = reserve(&mut s, &mut b, 3);
                assert_eq!(journal, Some(Journal::Settle(prefix)));
                assert_eq!(p.part, 2);
                issue(&mut s, &mut b, m, 12);
                let pending = s.issued(&b).unwrap();
                let wake = at(TIMEOUT_NS + 2);
                let current = if replaced {
                    let current = return_card(&mut b, owner);
                    assert_eq!(
                        s.observe_from(&mut b, wake, m, current, event(owner.slot, 13, false))
                            .unwrap_err(),
                        Error::Stale
                    );
                    assert_eq!(s.issued(&b), Some(pending));
                    current
                } else {
                    state(&mut b, owner, LineState::Searching);
                    state(&mut b, owner, LineState::Roaming);
                    owner
                };
                let u = if poll_first {
                    s.poll(&mut b, wake, None).unwrap().0
                } else {
                    s.observe_from(&mut b, wake, m, owner, event(owner.slot, 13, false))
                        .unwrap()
                };
                let reason = if replaced {
                    Error::Aborted
                } else {
                    Error::Timeout
                };
                assert_eq!(u.journal, Some(Journal::Fence(m)));
                assert_eq!(u.replies.len(), 2);
                for (reply, msg) in u.replies.iter().zip([first, second]) {
                    assert_eq!(reply.intent.id, msg.id);
                    assert_eq!(reply.result, Err(reason));
                    assert_eq!(reply.uncertain, msg == first);
                }
                assert!(u.next.is_none());
                assert_eq!(
                    s.observe_from(&mut b, wake, m, owner, event(owner.slot, 14, false))
                        .unwrap_err(),
                    Error::Stale
                );
                assert_eq!(
                    s.write_failed(&mut b, wake.now_ns, m, pending.1)
                        .unwrap_err(),
                    Error::Stale
                );
                assert_waiting(s.send_next(&mut b, wake).unwrap());
                assert_eq!(s.outbox().uncertain_ticket(owner.slot), Some(p.ticket));
                assert_eq!(s.outbox().uncertain_ticket(other.slot), None);
                assert_eq!(b.unresolved(), Some(p.ticket));
                if replaced {
                    assert!(s.list(&b, current.slot).is_empty());
                } else {
                    assert_eq!(
                        s.view(&b, None, first.id).unwrap().state,
                        SmsState::Uncertain
                    );
                    assert!(b.object(first.id).unwrap().sms_reference.is_none());
                }
                for card in [current, other] {
                    let fresh = create(&mut s, &mut b, card, 1);
                    assert_eq!(
                        s.prepare(
                            &mut b,
                            None,
                            Call {
                                owner: card,
                                serial: 8
                            },
                            wake,
                            Method::Send(fresh.id)
                        ),
                        Err(Error::WrongState)
                    );
                }
            }
        }
    }
}
