use a22x_sms_core::{Event, Phase, Request, State, Step, TIMEOUT_NS};
use a22x_telephony::{
    backend::{Backend, Id, SmsOptions, SmsState, Ticket, MAX_OBJECTS},
    subscription::{
        Binding, Line, LineState,
        Selection::Explicit,
        Slot::{self, One, Two},
    },
    Error,
};
use std::num::NonZeroU32;

const CENTRE: [u8; 12] = [3, 0x91, 0x21, 0xf3, 0, 0, 0, 0, 0, 0, 0, 0];

fn binding(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 1,
    }
}

fn init() -> (Backend, State) {
    let mut core = Backend::new(NonZeroU32::new(1).unwrap());
    for slot in Slot::ALL {
        core.update_line(Line {
            owner: binding(slot),
            state: LineState::Home,
        })
        .unwrap();
    }
    (core, State::default())
}

fn draft(core: &mut Backend, slot: Slot, len: usize) -> Id {
    core.create_sms(Explicit(slot), "000".into(), "a".repeat(len))
        .unwrap()
}

#[test]
fn rejected_owner_replies_before_voice_releases_the_next_head() {
    for (slot, other) in [(One, Two), (Two, One)] {
        let (mut b, mut q) = init();
        let [first, stale, waiting] = [slot, other, slot].map(|s| draft(&mut b, s, 1));
        q.prepare(&mut b, binding(slot), 1, 0, first).unwrap();
        let old = q.prepare(&mut b, binding(other), 2, 1, stale).unwrap();
        let last = q.prepare(&mut b, binding(slot), 3, 2, waiting).unwrap();
        let t = q.next(&mut b, 3).unwrap().unwrap();
        q.refuse(&mut b, t, 3).unwrap();
        assert_eq!(q.pop_completion().unwrap().result, Err(Error::Rejected));
        let replacement = Binding {
            slot: other,
            generation: 2,
        };
        b.update_line(Line {
            owner: replacement,
            state: LineState::Home,
        })
        .unwrap();
        b.incoming_cs(replacement, 1).unwrap();
        assert_eq!(q.next(&mut b, 4), Ok(None));
        let reply = q.pop_completion().unwrap();
        assert_eq!(reply.intent, old);
        assert_eq!(reply.result, Err(Error::WrongState));
        assert_eq!(q.head(), Some(last));
        assert_eq!(q.state(&b, waiting), Ok(SmsState::Sending));
        assert!(q.pop_completion().is_none() && b.unresolved().is_none());
        assert_eq!(q.next(&mut b, last.deadline_ns), Ok(None));
        let reply = q.pop_completion().unwrap();
        assert_eq!(reply.intent, last);
        assert_eq!(reply.result, Err(Error::Timeout));
        assert!(!reply.uncertain && q.pop_completion().is_none());
        assert_eq!(q.state(&b, waiting), Ok(SmsState::Failed));
    }
}

#[test]
fn call_during_reservation_refuses_only_unissued_work() {
    for (slot, other) in [(One, Two), (Two, One)] {
        for issued in [false, true] {
            let (mut b, mut q) = init();
            let id = draft(&mut b, slot, 1);
            let job = q.prepare(&mut b, binding(slot), 1, 1, id).unwrap();
            let ticket = lookup(&mut b, &mut q, 2);
            assert_eq!(q.next(&mut b, 3), Ok(Some(ticket)));
            if issued {
                assert!(matches!(
                    q.request(&mut b, ticket, 11, 3),
                    Ok(Request::Submit { .. })
                ));
            }
            b.incoming_cs(binding(other), 1).unwrap();
            let result = if issued {
                assert_eq!(q.check_pending(&mut b, 4), Ok(Step::Ignored));
                assert!(q.pop_completion().is_none() && q.issued(&b).is_some());
                assert_eq!(q.expire(&mut b, job.deadline_ns), Ok(Step::Timeout));
                Error::Timeout
            } else {
                assert!(matches!(
                    q.request(&mut b, ticket, 11, 4),
                    Err(Error::Rejected)
                ));
                Error::Rejected
            };
            let reply = q.pop_completion().unwrap();
            assert_eq!(reply.intent, job);
            assert_eq!(reply.result, Err(result));
            assert_eq!(reply.uncertain, issued);
            assert_eq!(q.uncertain_ticket(slot), issued.then_some(ticket));
            assert_eq!(b.unresolved(), issued.then_some(ticket));
            assert!(q.pop_completion().is_none() && q.head().is_none());
        }
    }
}

fn event(slot: Slot, seq: u64, lookup: bool) -> Event<'static> {
    Event {
        slot,
        sequence: Some(seq),
        command: if lookup { 0x040a } else { 0x0401 },
        kind: if lookup { 2 } else { 3 },
        data: if lookup { &CENTRE } else { &[0, 0, 0, 45] },
    }
}

fn lookup(core: &mut Backend, q: &mut State, now: u64) -> Ticket {
    let ticket = q.next(core, now).unwrap().unwrap();
    assert!(
        matches!(q.request(core, ticket, 10, now), Ok(Request::Lookup{owner}) if owner==ticket.owner())
    );
    assert_eq!(q.phase(), Some(Phase::Centre));
    assert_eq!(q.next(core, now), Ok(None));
    let owner = ticket.owner();
    assert_eq!(
        q.observe(core, owner, now, event(owner.slot, 11, true)),
        Ok(Step::Ready)
    );
    ticket
}

fn submit(core: &mut Backend, q: &mut State, ticket: Ticket, now: u64, floor: u64, n: u8) {
    assert_eq!(q.next(core, now), Ok(Some(ticket)));
    let Request::Submit {
        owner,
        centre,
        part,
    } = q.request(core, ticket, floor, now).unwrap()
    else {
        panic!()
    };
    assert_eq!(owner, ticket.owner());
    assert_eq!(centre, &CENTRE[..4]);
    assert_eq!(part.number, n);
    assert!(!part.bytes.is_empty());
    assert_eq!(
        q.request(core, ticket, floor, now).err(),
        Some(Error::InProgress)
    );
}

#[test]
fn searching_pauses_reservations_without_restarting_the_fifo_or_a_part() {
    for (slot, other) in [(One, Two), (Two, One)] {
        for expire_prefix in [false, true] {
            let (mut b, mut q) = init();
            let [id, fresh] = [161, 1].map(|len| draft(&mut b, slot, len));
            let next = draft(&mut b, other, 1);
            let first = q.prepare(&mut b, binding(slot), 1, 0, id).unwrap();
            let second = q.prepare(&mut b, binding(other), 2, 100, next).unwrap();
            let update = |owner, state| Line { owner, state };
            b.update_line(update(first.owner, LineState::Searching))
                .unwrap();
            assert_eq!(q.next(&mut b, 101), Ok(None));
            assert_eq!(
                q.prepare(&mut b, first.owner, 3, 102, fresh),
                Err(Error::WrongState)
            );
            assert_eq!(q.head(), Some(first));
            b.update_line(update(first.owner, LineState::Home)).unwrap();
            let ticket = lookup(&mut b, &mut q, 103);
            submit(&mut b, &mut q, ticket, 104, 11, 1);
            b.update_line(update(first.owner, LineState::Searching))
                .unwrap();
            assert_eq!(
                q.observe(&mut b, first.owner, 105, event(slot, 12, false)),
                Ok(Step::Ready)
            );
            assert_eq!(q.next(&mut b, 106), Ok(None));
            assert_eq!(
                q.request(&mut b, ticket, 12, 106).err(),
                Some(Error::WrongState)
            );
            assert_eq!(q.state(&b, id), Ok(SmsState::Sending));
            assert_eq!(b.sms_progress(ticket), Some((2, 2)));
            assert_eq!(q.deadline_ns(), Some(first.deadline_ns));
            assert!(q.pop_completion().is_none());
            b.update_line(update(second.owner, LineState::Searching))
                .unwrap();
            let due = first.deadline_ns;
            let expected = if expire_prefix {
                let marker = Some((first.owner, first.serial));
                assert_eq!(q.expire_unissued(&mut b, due, marker), Ok(Step::Timeout));
                Err(Error::Timeout)
            } else {
                b.update_line(update(first.owner, LineState::Roaming))
                    .unwrap();
                submit(&mut b, &mut q, ticket, due - 2, 12, 2);
                assert_eq!(
                    q.observe(&mut b, first.owner, due - 1, event(slot, 13, false)),
                    Ok(Step::Confirmed { reference: 45 })
                );
                Ok(45)
            };
            let done = q.pop_completion().unwrap();
            assert_eq!(
                (done.intent, done.result, done.uncertain),
                (first, expected, false)
            );
            assert_eq!(q.next(&mut b, due), Ok(None));
            assert_eq!(q.head(), Some(second));
            assert!(b.unresolved().is_none() && q.pop_completion().is_none());
            b.update_line(update(second.owner, LineState::Home))
                .unwrap();
            let follower = q.next(&mut b, due + 1).unwrap().unwrap();
            assert_eq!(follower.object(), second.id);
            assert_eq!(follower.deadline(), second.deadline_ns);
        }
    }
}

#[test]
fn withdrawing_a_reader_does_not_consume_or_reissue_an_outstanding_part() {
    for slot in Slot::ALL {
        let owner = binding(slot);
        let (mut core, mut q) = init();
        let id = draft(&mut core, slot, 161);
        let intent = q.prepare(&mut core, owner, 1, 0, id).unwrap();
        let ticket = lookup(&mut core, &mut q, 1);
        submit(&mut core, &mut q, ticket, 2, 11, 1);
        let issued = q.issued(&core).unwrap();
        q.retire_reader(owner);
        assert_eq!(q.issued(&core), Some(issued));
        assert_eq!(q.head(), Some(intent));
        assert_eq!(
            q.observe(&mut core, owner, 3, event(slot, 12, false)),
            Ok(Step::Ignored)
        );
        assert_eq!(q.issued(&core), Some(issued));
        assert!(q.pop_completion().is_none());
        assert_eq!(q.interrupt(&mut core, owner, 4), Ok(Step::Aborted));
        let reply = q.pop_completion().unwrap();
        assert_eq!(reply.intent, intent);
        assert!(reply.uncertain && q.pop_completion().is_none());
        q.retire_reader(owner);
        assert_eq!(q.uncertain_ticket(slot), Some(ticket));
        assert_eq!(core.unresolved(), Some(ticket));
        assert_eq!(q.require_resolved(), Err(Error::WrongState));
        assert!(q.issued(&core).is_none());
    }
}

#[test]
fn replacement_requires_its_own_boundary_on_a_reset_or_continuing_ring() {
    use a22x_sms_core::{sms_floor, Cursors};
    for slot in Slot::ALL {
        for head in [0_u32, 5000] {
            let (mut core, mut q) = init();
            let old = binding(slot);
            let new = Binding {
                generation: 2,
                ..old
            };
            let mut cursors = Cursors::default();
            cursors.bind(old, 10);
            let id = draft(&mut core, slot, 1);
            q.prepare(&mut core, old, 1, 0, id).unwrap();
            let first = lookup(&mut core, &mut q, 1);
            assert!(cursors.advance(old, 11));
            cursors.interrupt(old);
            q.retire_reader(old);
            // The old lookup succeeded, but its owner has now been revoked.
            assert!(matches!(
                q.request(&mut core, first, 12, 2),
                Err(Error::Stale)
            ));
            assert_eq!(q.interrupt(&mut core, old, 3), Ok(Step::Aborted));
            assert!(!q.pop_completion().unwrap().uncertain);
            core.update_line(Line {
                owner: new,
                state: LineState::Home,
            })
            .unwrap();
            assert_eq!(
                sms_floor(cursors.cursor(new), |_| panic!()),
                Err(Error::WrongState)
            );
            cursors.bind(new, head);
            assert!(!cursors.advance(old, head + 1));
            assert_eq!(
                sms_floor(cursors.cursor(new), |_| Err(Error::Stale)),
                Err(Error::Stale)
            );
            let floor = u64::from(sms_floor(cursors.cursor(new), Ok).unwrap());
            assert_eq!(floor, u64::from(head));
            let id = draft(&mut core, slot, 1);
            q.prepare(&mut core, new, 2, 4, id).unwrap();
            let second = q.next(&mut core, 5).unwrap().unwrap();
            assert!(matches!(
                q.request(&mut core, second, floor, 5),
                Ok(Request::Lookup { owner }) if owner == new
            ));
            // A late withdrawal or receipt cannot affect the new reader.
            q.retire_reader(old);
            cursors.interrupt(old);
            assert_eq!(cursors.cursor(new), Some(head));
            assert_eq!(
                q.observe(&mut core, old, 6, event(slot, floor + 1, true)),
                Err(Error::Stale)
            );
            assert_eq!(
                q.observe(&mut core, new, 6, event(slot, floor, true)),
                Ok(Step::Ignored)
            );
            assert_eq!(
                q.observe(&mut core, new, 7, event(slot, floor + 1, true)),
                Ok(Step::Ready)
            );
            assert_eq!(q.phase(), None);
            assert!(q.pop_completion().is_none());
        }
    }
}

#[test]
fn fifo_binds_invocations_to_cards_and_the_original_deadlines() {
    let (mut core, mut q) = init();
    let a = draft(&mut core, Two, 161);
    let b = draft(&mut core, One, 1);
    let c = draft(&mut core, Two, 1);
    let first = q.prepare(&mut core, binding(Two), 21, 10, a).unwrap();
    let second = q.prepare(&mut core, binding(One), 22, 12, b).unwrap();
    let third = q.prepare(&mut core, binding(Two), 23, 15, c).unwrap();
    assert_eq!(q.deadline_ns(), Some(TIMEOUT_NS + 10));
    assert_eq!(q.state(&core, b), Ok(SmsState::Sending));
    assert_eq!(
        q.prepare(&mut core, binding(One), 24, 16, b),
        Err(Error::InProgress)
    );
    assert_eq!(q.delete(&mut core, binding(One), b), Err(Error::InProgress));
    assert_eq!(
        q.delete(&mut core, binding(Two), b),
        Err(Error::InvalidArgs)
    );
    let ticket = lookup(&mut core, &mut q, 20);
    assert_eq!(ticket.object(), a);
    submit(&mut core, &mut q, ticket, 21, 11, 1);
    assert_eq!(
        q.observe(&mut core, binding(Two), 22, event(Two, 12, false)),
        Ok(Step::Ready)
    );
    assert!(q.pop_completion().is_none());
    submit(&mut core, &mut q, ticket, 23, 12, 2);
    assert_eq!(
        q.observe(&mut core, binding(Two), 24, event(Two, 13, false)),
        Ok(Step::Confirmed { reference: 45 })
    );
    assert_eq!(q.deadline_ns(), Some(TIMEOUT_NS + 12));
    let t2 = lookup(&mut core, &mut q, 25);
    assert_eq!(t2.object(), b);
    assert_eq!(t2.deadline(), second.deadline_ns);
    assert_eq!(
        q.request(&mut core, ticket, 13, 26).err(),
        Some(Error::Stale)
    );
    submit(&mut core, &mut q, t2, 26, 11, 1);
    let rejected = Event {
        data: &[0, 1, 0, 55],
        ..event(One, 12, false)
    };
    assert_eq!(
        q.observe(&mut core, binding(One), 27, rejected),
        Ok(Step::Rejected)
    );
    let t3 = q.next(&mut core, 28).unwrap().unwrap();
    assert_eq!(t3.object(), c);
    assert_eq!(t3.deadline(), third.deadline_ns);
    submit(&mut core, &mut q, t3, 29, 13, 1);
    assert_eq!(
        q.observe(&mut core, binding(Two), 30, event(Two, 14, false)),
        Ok(Step::Confirmed { reference: 45 })
    );
    for (intent, result) in [
        (first, Ok(45)),
        (second, Err(Error::Rejected)),
        (third, Ok(45)),
    ] {
        let c = q.pop_completion().unwrap();
        assert_eq!((c.intent, c.result, c.uncertain), (intent, result, false));
        assert_eq!(core.object(c.intent.id).unwrap().sms_reference, result.ok());
        assert_eq!(q.state(&core, intent.id), Ok(c.state()));
        assert_eq!(
            q.prepare(&mut core, intent.owner, 25, 30, intent.id),
            Err(Error::WrongState)
        );
    }
    assert!(q.pop_completion().is_none());
    assert_eq!(q.deadline_ns(), None);
    assert_eq!(q.next(&mut core, 31), Ok(None));
}

#[test]
fn only_an_issued_unconfirmed_part_fences_the_slot_on_loss() {
    // Before lookup, during lookup, after lookup, during either submit, or
    // between confirmed parts. Interruptions and expiry cover every gap.
    for stage in 0..=5 {
        for expired in [true, false] {
            let (mut core, mut q) = init();
            let a = draft(&mut core, One, 161);
            let b = draft(&mut core, Two, 1);
            let first = q.prepare(&mut core, binding(One), 1, 1, a).unwrap();
            let second = q.prepare(&mut core, binding(Two), 2, 2, b).unwrap();
            let t = q.next(&mut core, 3).unwrap().unwrap();
            if stage >= 1 {
                assert!(matches!(
                    q.request(&mut core, t, 10, 4),
                    Ok(Request::Lookup { .. })
                ));
            }
            if stage >= 2 {
                assert_eq!(
                    q.observe(&mut core, binding(One), 5, event(One, 11, true)),
                    Ok(Step::Ready)
                );
            }
            if stage >= 3 {
                submit(&mut core, &mut q, t, 6, 11, 1);
            }
            if stage >= 4 {
                assert_eq!(
                    q.observe(&mut core, binding(One), 7, event(One, 12, false)),
                    Ok(Step::Ready)
                );
            }
            if stage >= 5 {
                submit(&mut core, &mut q, t, 8, 12, 2);
            }
            let result = if expired {
                assert_eq!(q.expire(&mut core, first.deadline_ns), Ok(Step::Timeout));
                Err(Error::Timeout)
            } else {
                assert_eq!(q.interrupt(&mut core, binding(Two), 9), Err(Error::Stale));
                assert_eq!(q.interrupt(&mut core, binding(One), 9), Ok(Step::Aborted));
                Err(Error::Aborted)
            };
            let unknown = matches!(stage, 3 | 5);
            assert_eq!(core.unresolved(), unknown.then_some(t));
            assert_eq!(q.uncertain_ticket(One), unknown.then_some(t));
            assert_eq!(q.uncertain_ticket(Two), None);
            for (intent, fenced) in [(first, unknown), (second, false)] {
                let c = q.pop_completion().unwrap();
                assert_eq!((c.intent, c.result, c.uncertain), (intent, result, fenced));
                assert_eq!(q.state(&core, intent.id), Ok(c.state()));
                assert!(c.message().unwrap().contains("Do not retry"));
                assert_eq!(
                    q.prepare(&mut core, intent.owner, 3, first.deadline_ns, intent.id),
                    Err(Error::WrongState)
                );
            }
            assert_eq!(
                q.observe(
                    &mut core,
                    binding(One),
                    first.deadline_ns + 1,
                    event(One, 13, false)
                ),
                Ok(Step::Ignored)
            );
            assert_eq!(q.next(&mut core, first.deadline_ns + 2), Ok(None));
            assert!(q.pop_completion().is_none());
            assert_eq!(q.delete(&mut core, binding(Two), b), Ok(()));
            assert_eq!(q.state(&core, b), Err(Error::NotFound));
            let fresh = draft(&mut core, One, 1);
            if unknown {
                assert_eq!(
                    q.prepare(&mut core, binding(One), 3, first.deadline_ns + 2, fresh),
                    Err(Error::WrongState)
                );
                assert_eq!(q.delete(&mut core, binding(One), a), Err(Error::InProgress));
            } else {
                q.prepare(&mut core, binding(One), 3, first.deadline_ns + 2, fresh)
                    .unwrap();
            }
        }
    }
}

#[test]
fn card_replacement_of_waiting_follower_does_not_redirect_or_abort_other_line() {
    let (mut core, mut q) = init();
    let a = draft(&mut core, One, 1);
    let b = draft(&mut core, Two, 1);
    let c = draft(&mut core, One, 1);
    for (i, (owner, id)) in [(One, a), (Two, b), (One, c)].into_iter().enumerate() {
        q.prepare(&mut core, binding(owner), i as u64 + 1, 0, id)
            .unwrap();
    }
    let t = lookup(&mut core, &mut q, 1);
    submit(&mut core, &mut q, t, 2, 11, 1);
    let replacement = Binding {
        slot: Two,
        generation: 2,
    };
    core.update_line(Line {
        owner: replacement,
        state: LineState::Home,
    })
    .unwrap();
    assert!(core.object(b).is_err());
    assert_eq!(q.state(&core, b), Ok(SmsState::Sending));
    assert_eq!(
        q.observe(&mut core, binding(Two), 3, event(Two, 15, false)),
        Err(Error::Stale)
    );
    assert_eq!(
        q.observe(&mut core, binding(One), 4, event(One, 12, false)),
        Ok(Step::Confirmed { reference: 45 })
    );
    let t = q.next(&mut core, 5).unwrap().unwrap();
    assert_eq!(t.object(), c);
    assert_eq!(q.pop_completion().unwrap().intent.id, a);
    let dropped = q.pop_completion().unwrap();
    assert_eq!(
        (dropped.intent.id, dropped.result),
        (b, Err(Error::WrongState))
    );
    assert_eq!(q.state(&core, b), Err(Error::NotFound));
    assert!(q.pop_completion().is_none());
}

#[test]
fn deadlines_and_cursors_do_not_regress_or_restart() {
    let (mut core, mut q) = init();
    let a = draft(&mut core, One, 161);
    let intent = q.prepare(&mut core, binding(One), 1, 100, a).unwrap();
    assert_eq!(q.expire(&mut core, 99), Err(Error::Protocol));
    let t = lookup(&mut core, &mut q, 101);
    assert_eq!(q.request(&mut core, t, 10, 102).err(), Some(Error::Stale));
    submit(&mut core, &mut q, t, 103, 11, 1);
    for seq in [None, Some(10), Some(11)] {
        assert_eq!(
            q.observe(
                &mut core,
                binding(One),
                104,
                Event {
                    sequence: seq,
                    ..event(One, 12, false)
                }
            ),
            Ok(Step::Ignored)
        );
    }
    assert_eq!(
        q.observe(
            &mut core,
            binding(One),
            intent.deadline_ns - 1,
            event(One, 12, false)
        ),
        Ok(Step::Ready)
    );
    assert_eq!(
        q.request(&mut core, t, 12, intent.deadline_ns).err(),
        Some(Error::Timeout)
    );
    assert_eq!(q.uncertain_ticket(One), None);
    assert_eq!(q.pop_completion().unwrap().result, Err(Error::Timeout));
    assert!(q.pop_completion().is_none());
    let b = draft(&mut core, One, 1);
    assert_eq!(
        q.prepare(&mut core, binding(One), 1, intent.deadline_ns, b),
        Err(Error::Stale)
    );
    assert_eq!(
        q.prepare(&mut core, binding(One), 2, u64::MAX, b),
        Err(Error::Protocol)
    );
    assert_eq!(q.state(&core, b), Ok(SmsState::Draft));
}

#[test]
fn only_the_exact_unissued_marker_can_expire_an_acknowledged_prefix_locally() {
    for (slot, other) in [(One, Two), (Two, One)] {
        let (mut core, mut q) = init();
        let [first, tied, later] =
            [(slot, 161, 1), (other, 1, 1), (other, 1, 99)].map(|(lane, len, time)| {
                let id = draft(&mut core, lane, len);
                q.prepare(&mut core, binding(lane), id.raw(), time, id)
                    .unwrap()
            });
        let marker = Some((first.owner, first.serial));
        let due = first.deadline_ns;
        // A purely local ticket cannot be credited with an invented marker.
        assert_eq!(q.expire_unissued(&mut core, due, marker), Err(Error::Stale));
        let ticket = lookup(&mut core, &mut q, 100);
        submit(&mut core, &mut q, ticket, 101, 11, 1);
        assert_eq!(
            q.expire_unissued(&mut core, due, marker),
            Err(Error::InProgress)
        );
        assert_eq!(
            q.observe(&mut core, first.owner, due - 1, event(slot, 12, false)),
            Ok(Step::Ready)
        );
        assert_eq!(core.sms_progress(ticket), Some((2, 2)));
        for stale in [
            None,
            Some((first.owner, tied.serial)),
            Some((tied.owner, first.serial)),
            Some((
                Binding {
                    generation: 2,
                    ..first.owner
                },
                first.serial,
            )),
        ] {
            assert_eq!(q.expire_unissued(&mut core, due, stale), Err(Error::Stale));
            assert_eq!(q.head(), Some(first));
            assert_eq!(core.unresolved(), Some(ticket));
            assert!(q.pop_completion().is_none());
        }
        assert_eq!(
            q.expire_unissued(&mut core, due - 1, marker),
            Ok(Step::Ignored)
        );
        assert_eq!(q.deadline_ns(), Some(due));
        assert_eq!(q.expire_unissued(&mut core, due, marker), Ok(Step::Timeout));
        for job in [first, tied] {
            let reply = q.pop_completion().unwrap();
            assert_eq!(
                (reply.intent, reply.result, reply.uncertain),
                (job, Err(Error::Timeout), false)
            );
            assert_eq!(q.state(&core, job.id), Ok(SmsState::Failed));
        }
        assert!(q.pop_completion().is_none() && core.unresolved().is_none());
        assert_eq!(q.head(), Some(later));
        assert_eq!(q.deadline_ns(), Some(later.deadline_ns));
        assert_eq!(
            q.observe(&mut core, first.owner, due + 1, event(slot, 13, false)),
            Ok(Step::Ignored)
        );
        let next = q.next(&mut core, due + 2).unwrap().unwrap();
        assert_eq!(
            (next.owner(), next.object(), next.deadline()),
            (later.owner, later.id, later.deadline_ns)
        );
    }
}

#[test]
fn deadline_receipt_for_a_second_part_retains_the_fence_and_finishes_each_caller_once() {
    for (slot, other) in [(One, Two), (Two, One)] {
        let (mut core, mut q) = init();
        let id = draft(&mut core, slot, 161);
        let next = draft(&mut core, other, 1);
        let first = q.prepare(&mut core, binding(slot), 1, 1, id).unwrap();
        let later = q.prepare(&mut core, binding(other), 2, 2, next).unwrap();
        let ticket = lookup(&mut core, &mut q, 3);
        submit(&mut core, &mut q, ticket, 4, 11, 1);
        assert_eq!(
            q.observe(&mut core, first.owner, 5, event(slot, 12, false)),
            Ok(Step::Ready)
        );
        submit(&mut core, &mut q, ticket, first.deadline_ns - 1, 12, 2);
        assert_eq!(
            q.observe(
                &mut core,
                first.owner,
                first.deadline_ns,
                event(slot, 13, false)
            ),
            Ok(Step::Timeout)
        );
        for job in [first, later] {
            let c = q.pop_completion().unwrap();
            assert_eq!(
                (c.intent, c.result, c.uncertain),
                (job, Err(Error::Timeout), job == first)
            );
            assert_eq!(core.object(job.id).unwrap().sms_reference, None);
        }
        assert_eq!(
            q.observe(
                &mut core,
                first.owner,
                later.deadline_ns,
                event(slot, 14, false)
            ),
            Ok(Step::Ignored)
        );
        assert_eq!(q.require_resolved(), Err(Error::WrongState));
        assert_eq!(q.uncertain_ticket(slot), Some(ticket));
        assert_eq!(core.unresolved(), Some(ticket));
        assert!(q.deadline_ns().is_none() && q.pop_completion().is_none());
    }
}

#[test]
fn invalid_queued_encoding_is_rejected_before_receiving_an_invocation() {
    let (mut core, mut q) = init();
    let a = draft(&mut core, One, 1);
    q.prepare(&mut core, binding(One), 1, 0, a).unwrap();
    let b = core
        .create_sms_with(
            Explicit(Two),
            "000".into(),
            "€".repeat(20000),
            SmsOptions::new(Some(450), true).unwrap(),
        )
        .unwrap();
    assert_eq!(
        q.prepare(&mut core, binding(Two), 2, 0, b),
        Err(Error::InvalidArgs)
    );
    assert_eq!(q.state(&core, b), Ok(SmsState::Draft));
    let c = core
        .incoming(binding(Two), 1, "".into(), Some("a".into()))
        .unwrap();
    assert_eq!(
        q.prepare(&mut core, binding(Two), 2, 0, c),
        Err(Error::WrongState)
    );
    assert_eq!(
        q.prepare(&mut core, binding(Two), 2, 0, a),
        Err(Error::Stale)
    );
    assert!(q.pop_completion().is_none());
}

#[test]
fn callback_backpressure_is_bounded_even_when_old_objects_are_deleted() {
    let (mut core, mut q) = init();
    for serial in 1..=MAX_OBJECTS as u64 {
        let id = draft(&mut core, One, 1);
        q.prepare(&mut core, binding(One), serial, serial, id)
            .unwrap();
        q.interrupt(&mut core, binding(One), serial).unwrap();
        q.delete(&mut core, binding(One), id).unwrap();
        core.drain().for_each(drop);
    }
    let id = draft(&mut core, One, 1);
    let serial = MAX_OBJECTS as u64 + 1;
    assert_eq!(
        q.prepare(&mut core, binding(One), serial, serial, id),
        Err(Error::TooMany)
    );
    assert_eq!(q.pop_completion().unwrap().intent.serial, 1);
    q.prepare(&mut core, binding(One), serial, serial, id)
        .unwrap();
    for prior in 2..serial {
        assert_eq!(q.pop_completion().unwrap().intent.serial, prior);
    }
    assert!(q.pop_completion().is_none());
}

#[test]
fn refusal_before_dispatch_and_interrupted_drain_preserve_other_invocations() {
    let (mut core, mut q) = init();
    let a = draft(&mut core, One, 1);
    let b = draft(&mut core, Two, 1);
    q.prepare(&mut core, binding(One), 1, 0, a).unwrap();
    q.prepare(&mut core, binding(Two), 2, 0, b).unwrap();
    assert!(q.busy(One) && q.busy(Two));
    let t = q.next(&mut core, 0).unwrap().unwrap();
    assert_eq!(q.refuse(&mut core, t, 0), Ok(Step::Rejected));
    assert!(!q.busy(One) && q.busy(Two));
    assert!(!q.uncertain(One));
    assert_eq!(q.refuse(&mut core, t, 1), Err(Error::Stale));
    let t = lookup(&mut core, &mut q, 2);
    submit(&mut core, &mut q, t, 3, 11, 1);
    assert_eq!(q.refuse(&mut core, t, 4), Err(Error::InProgress));
    q.interrupt(&mut core, binding(Two), 5).unwrap();
    assert!(q.uncertain(Two));
    assert_eq!(q.drain().next().unwrap().intent.id, a);
    assert_eq!(q.drain().next().unwrap().intent.id, b);
    assert_eq!(q.drain().count(), 0);
}

#[test]
fn exact_reconciliation_of_an_unknown_prefix_does_not_issue_a_tail() {
    use a22x_telephony::backend::Outcome;
    let (mut core, mut q) = init();
    let a = draft(&mut core, One, 161);
    q.prepare(&mut core, binding(One), 1, 0, a).unwrap();
    let t = lookup(&mut core, &mut q, 1);
    submit(&mut core, &mut q, t, 2, 11, 1);
    q.interrupt(&mut core, binding(One), 3).unwrap();
    assert!(q.pop_completion().unwrap().uncertain);
    assert_eq!(
        q.reconcile(&mut core, t, 2, Outcome::Confirmed),
        Err(Error::Stale)
    );
    assert_eq!(
        q.reconcile(&mut core, t, 1, Outcome::Unknown),
        Err(Error::Timeout)
    );
    assert!(q.uncertain(One));
    assert_eq!(
        q.reconcile(&mut core, t, 1, Outcome::Confirmed),
        Err(Error::Rejected)
    );
    assert!(!q.uncertain(One));
    assert_eq!(q.next(&mut core, 4), Ok(None));
    assert_eq!(q.state(&core, a), Ok(SmsState::Failed));
    assert_eq!(q.drain().count(), 0);
    assert_eq!(
        q.prepare(&mut core, binding(One), 2, 5, a),
        Err(Error::WrongState)
    );
    let b = draft(&mut core, One, 1);
    q.prepare(&mut core, binding(One), 2, 6, b).unwrap();
}

#[test]
fn old_write_failures_cannot_abort_a_later_part_or_a_later_message() {
    let (mut core, mut q) = init();
    let a = draft(&mut core, One, 161);
    let b = draft(&mut core, One, 1);
    q.prepare(&mut core, binding(One), 1, 0, a).unwrap();
    q.prepare(&mut core, binding(One), 2, 0, b).unwrap();
    let t = q.next(&mut core, 0).unwrap().unwrap();
    assert!(matches!(
        q.request(&mut core, t, 10, 1),
        Ok(Request::Lookup { .. })
    ));
    let lookup = q.issued(&core).unwrap();
    q.observe(&mut core, binding(One), 2, event(One, 11, true))
        .unwrap();
    submit(&mut core, &mut q, t, 3, 11, 1);
    let first = q.issued(&core).unwrap();
    assert_eq!(q.write_failed(&mut core, lookup, 4), Err(Error::Stale));
    q.observe(&mut core, binding(One), 5, event(One, 12, false))
        .unwrap();
    submit(&mut core, &mut q, t, 6, 12, 2);
    let second = q.issued(&core).unwrap();
    assert_eq!(q.write_failed(&mut core, first, 7), Err(Error::Stale));
    q.observe(&mut core, binding(One), 8, event(One, 13, false))
        .unwrap();
    assert_eq!(q.pop_completion().unwrap().result, Ok(45));
    let t = q.next(&mut core, 9).unwrap().unwrap();
    submit(&mut core, &mut q, t, 10, 13, 1);
    let third = q.issued(&core).unwrap();
    assert_eq!(q.write_failed(&mut core, second, 11), Err(Error::Stale));
    assert_eq!(q.write_failed(&mut core, first, 12), Err(Error::Stale));
    assert_eq!(q.write_failed(&mut core, third, 13), Ok(Step::Aborted));
    assert_eq!(q.write_failed(&mut core, third, 14), Err(Error::Stale));
    let result = q.pop_completion().unwrap();
    assert!(result.uncertain);
    assert_eq!(result.intent.id, b);
    assert!(q.pop_completion().is_none());
}

#[test]
fn maximum_multipart_only_reports_the_last_modem_reference() {
    let (mut core, mut q) = init();
    let id = draft(&mut core, Two, 153 * 255);
    q.prepare(&mut core, binding(Two), 1, 0, id).unwrap();
    let t = lookup(&mut core, &mut q, 1);
    for part in 1..=255_u8 {
        let seq = 11 + u64::from(part);
        submit(&mut core, &mut q, t, seq, seq - 1, part);
        assert!(q.pop_completion().is_none());
        let reply = [0, 0, 0, part];
        let event = Event {
            data: &reply,
            ..event(Two, seq, false)
        };
        let step = q.observe(&mut core, binding(Two), seq, event).unwrap();
        if part < 255 {
            assert_eq!(step, Step::Ready);
            assert!(core.object(id).unwrap().sms_reference.is_none());
        } else {
            assert_eq!(step, Step::Confirmed { reference: 255 });
        }
    }
    assert_eq!(q.pop_completion().unwrap().result, Ok(255));
    assert!(q.pop_completion().is_none());
}

#[test]
fn only_an_exact_receipt_can_remove_the_shared_backend_fence() {
    use a22x_telephony::backend::Outcome;
    let (mut core, mut q) = init();
    let a = draft(&mut core, One, 1);
    let b = draft(&mut core, Two, 1);
    q.prepare(&mut core, binding(One), 1, 0, a).unwrap();
    let t = lookup(&mut core, &mut q, 1);
    submit(&mut core, &mut q, t, 2, 11, 1);
    let expired = q.observe(&mut core, binding(One), TIMEOUT_NS, event(One, 12, false));
    assert_eq!(expired, Ok(Step::Timeout));
    assert_eq!(q.require_resolved(), Err(Error::WrongState));
    assert_eq!(
        q.prepare(&mut core, binding(Two), 2, TIMEOUT_NS, b),
        Err(Error::InProgress)
    );
    assert_eq!(q.reconcile(&mut core, t, 1, Outcome::Confirmed), Ok(()));
    assert!(!q.uncertain(One));
    assert_eq!(q.require_resolved(), Ok(()));
    assert_eq!(q.state(&core, a), Ok(SmsState::Sent));
    assert_eq!(
        q.reconcile(&mut core, t, 1, Outcome::Confirmed),
        Err(Error::Stale)
    );
    assert_eq!(q.drain().count(), 1);
    q.prepare(&mut core, binding(Two), 2, TIMEOUT_NS, b)
        .unwrap();
}

#[test]
fn skipped_followers_consume_concat_references_including_wraparound() {
    use a22x_telephony::sms_submit;
    for skipped in [0_u64, 1, 127, 128, 255, 256, 257] {
        let (mut core, mut q) = init();
        let mut serial = 0;
        for _ in 0..skipped {
            for slot in Slot::ALL {
                serial += 1;
                let id = draft(&mut core, slot, 1);
                q.prepare(&mut core, binding(slot), serial, serial, id)
                    .unwrap();
            }
            q.interrupt(&mut core, binding(One), serial).unwrap();
            for _ in Slot::ALL {
                let intent = q.pop_completion().unwrap().intent;
                q.delete(&mut core, intent.owner, intent.id).unwrap();
            }
            core.drain().for_each(drop);
        }
        let options = SmsOptions::new(Some(10), true).unwrap();
        let text = "€".repeat(90);
        let id = core
            .create_sms_with(Explicit(One), "000".into(), text.clone(), options)
            .unwrap();
        serial += 1;
        q.prepare(&mut core, binding(One), serial, serial, id)
            .unwrap();
        let t = lookup(&mut core, &mut q, serial);
        let expected = sms_submit::encode("000", &text, serial as u8, options).unwrap();
        for (index, unit) in expected.units().iter().enumerate() {
            let floor = 11 + index as u64;
            let Request::Submit { part, .. } = q.request(&mut core, t, floor, serial).unwrap()
            else {
                panic!()
            };
            assert!(part.bytes == unit);
            q.observe(
                &mut core,
                binding(One),
                serial,
                event(One, floor + 1, false),
            )
            .unwrap();
        }
        assert_eq!(q.pop_completion().unwrap().result, Ok(45));
    }
}
