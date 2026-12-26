//! In-memory BOOTTIME jumps at the MM journal and write boundaries.
use super::*;

fn prefix(slot: Slot) -> (Work, Backend, Memory, [sms::Intent; 2]) {
    let other = Slot::ALL[1 - slot as usize];
    let (mut w, mut b, mut io, jobs) = setup_jobs([(slot, 1, 161), (other, 2, 1)], false);
    let owner = jobs[0].owner;
    centre(&mut w, &mut b, &mut io, owner);
    advance(&mut w, &mut b, &mut io, 5);
    assert!(w.sms_floor.advance(owner, 2));
    let event = sms::Event {
        slot,
        sequence: Some(2),
        command: 0x0401,
        kind: 3,
        data: &[0, 0, 0, 15],
    };
    assert_eq!(w.sms.observe(&mut b, owner, 7, event), Ok(sms::Step::Ready));
    let (a, issued) = w.message.take().unwrap();
    assert_eq!(
        (issued.part, b.sms_progress(issued.ticket)),
        (1, Some((2, 2)))
    );
    w.previous_part = Some((a, issued.serial));
    assert!(w.completed.is_empty() && w.sms.phase().is_none());
    assert_eq!(w.operation_deadline(), Some(jobs[0].deadline_ns));
    assert_eq!(io.deadlines, [jobs[0].deadline_ns; 2]);
    assert_eq!(io.settled, [1]);
    (w, b, io, jobs)
}

#[test]
fn suspend_before_or_during_sync_retires_the_prefix_but_keeps_the_later_deadline() {
    for slot in Slot::ALL {
        for during_sync in [false, true] {
            let (mut w, mut b, mut io, [first, later]) = prefix(slot);
            let due = first.deadline_ns;
            io.fresh = due;
            advance(&mut w, &mut b, &mut io, due - u64::from(during_sync));
            assert_eq!(w.operation_deadline(), Some(later.deadline_ns));
            assert_eq!(w.sms.head(), Some(later));
            assert_eq!(w.completed.len(), 1);
            assert_eq!(w.completed[0].serial, first.serial);
            assert!(matches!(w.completed[0].result, Err(Error::Timeout)));
            assert_eq!(w.sms.state(&b, first.id), Ok(SmsState::Failed));
            assert!(!w.sms.uncertain(slot) && b.unresolved().is_none());
            assert!(w.message.is_none() && w.previous_part.is_none());
            assert_eq!(io.reserved, 2 + u64::from(during_sync));
            assert_eq!(io.settled, (1..=io.reserved).collect::<Vec<_>>());
            assert_eq!(io.writes.len(), 2);
            assert!(!io.stopped);
            // The later invocation has one nanosecond left. It alone may
            // start on the next turn, still using its admission deadline.
            advance(&mut w, &mut b, &mut io, due);
            assert_eq!(io.writes[2], (later.owner, io.reserved, false));
            assert_eq!(io.deadlines, [due, due, later.deadline_ns]);
            assert_eq!(w.operation_deadline(), Some(later.deadline_ns));
            advance(&mut w, &mut b, &mut io, later.deadline_ns);
            assert_eq!(w.operation_deadline(), None);
            assert_eq!(w.completed.len(), 2);
            assert_eq!(w.completed[1].serial, later.serial);
            assert!(matches!(w.completed[1].result, Err(Error::Timeout)));
            assert_eq!(io.writes.len(), 3);
            assert!(b.unresolved().is_none() && !io.stopped);
        }
    }
}

#[test]
fn suspension_inside_the_second_write_aborts_the_whole_queue_without_stopping() {
    for slot in Slot::ALL {
        for delay in [0, 8_000_000_000] {
            let (mut w, mut b, mut io, jobs) = prefix(slot);
            let due = jobs[0].deadline_ns;
            io.fresh = due - 1;
            io.after_write = Some(due + delay);
            advance(&mut w, &mut b, &mut io, due - 1);
            assert_eq!(io.deadlines, [due; 3]);
            // The write went out, so the result is unknown, but the channel
            // itself is sound: the marker is settled and nothing is stopped.
            assert_eq!(io.settled, [1, 2, 3]);
            assert!(!io.stopped && w.sms.uncertain(slot));
            assert_eq!(w.sms.uncertain_ticket(slot), b.unresolved());
            assert_eq!(w.operation_deadline(), None);
            assert_eq!(w.completed.len(), 2);
            for (reply, job) in w.completed.iter().zip(jobs) {
                assert_eq!((reply.owner, reply.serial), (job.owner, job.serial));
                assert!(matches!(reply.result, Err(Error::Timeout)));
                assert_eq!(b.object(job.id).unwrap().sms_reference, None);
            }
            advance(&mut w, &mut b, &mut io, due + delay + 1);
            assert_eq!((io.reserved, io.writes.len(), w.completed.len()), (3, 3, 2));
            assert_eq!(w.sms.require_resolved(), Err(Error::WrongState));
        }
    }
}

#[test]
fn a_failed_settlement_or_wrong_marker_never_grants_the_other_line() {
    for slot in Slot::ALL {
        for wrong in [false, true] {
            let (mut w, mut b, mut io, [first, later]) = prefix(slot);
            io.fail_settle = !wrong;
            if wrong {
                w.previous_part.as_mut().unwrap().1 = later.serial;
                assert_eq!(
                    w.sms_batch().0.advance(&mut b, &mut io, first.deadline_ns),
                    Err(Error::Stale)
                );
                assert_eq!(io.settled, [1]);
                assert_eq!(w.sms.head(), Some(first));
                assert!(w.previous_part.is_some() && w.completed.is_empty());
            } else {
                advance(&mut w, &mut b, &mut io, first.deadline_ns);
                assert_eq!(io.settled, [1, 2]);
                assert_eq!(w.completed.len(), 2);
                assert!(matches!(w.completed[0].result, Err(Error::Timeout)));
                assert!(matches!(w.completed[1].result, Err(Error::Aborted)));
                assert_eq!(w.operation_deadline(), None);
            }
            assert!(io.stopped);
            assert_eq!((io.reserved, io.writes.len()), (2, 2));
        }
    }
}

#[test]
fn a_backward_clock_fences_an_issued_part_but_does_not_invent_an_earlier_write() {
    for slot in Slot::ALL {
        for issued in [false, true] {
            let (mut w, mut b, mut io, _) = prefix(slot);
            io.fresh = if issued { 9 } else { 7 };
            io.after_write = issued.then_some(8);
            advance(&mut w, &mut b, &mut io, 8);
            assert_eq!(io.writes.len(), 2 + usize::from(issued));
            assert_eq!(io.settled, [1, 2]);
            assert_eq!(w.sms.uncertain(slot), issued);
            assert_eq!(b.unresolved().is_some(), issued);
            assert!(io.stopped && w.operation_deadline().is_none());
            assert_eq!(w.completed.len(), 2);
            assert!(w
                .completed
                .iter()
                .all(|c| matches!(c.result, Err(Error::Aborted))));
        }
    }
}
