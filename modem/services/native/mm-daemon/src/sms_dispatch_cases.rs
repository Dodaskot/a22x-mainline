//! Synthetic journal and clock. No transport connection or filesystem.
use super::*;
use a22x_telephony::{
    backend::SmsState,
    subscription::{Line, LineState, Slot},
};
use std::num::NonZeroU32;

#[derive(Default)]
pub(super) struct Memory {
    pub(super) stopped: bool,
    fail_settle: bool,
    fail_boundary: bool,
    fail_reserve: bool,
    fail_write: bool,
    pub(super) fresh: u64,
    after_write: Option<u64>,
    reserved: u64,
    pub(super) settled: Vec<u64>,
    pub(super) writes: Vec<(Binding, u64, bool)>,
    deadlines: Vec<u64>,
}
impl Port for Memory {
    fn ready(&self) -> bool {
        !self.stopped
    }
    fn reserve(&mut self, owner: Binding, serial: u64, part: u8) -> Result<Attempt> {
        assert!(self.ready());
        if self.fail_reserve {
            return Err(Error::Rejected);
        }
        self.reserved += 1;
        Ok(Attempt::fixture(self.reserved, owner, serial, part))
    }
    fn settle(&mut self, a: Attempt) -> Result<()> {
        assert!(self.ready() && !self.settled.contains(&a.tag));
        self.settled.push(a.tag);
        if self.fail_settle {
            Err(Error::Stale)
        } else {
            Ok(())
        }
    }
    fn stop(&mut self) {
        self.stopped = true;
    }
    fn boundary(&self, _: Binding, seen: u32) -> Result<u32> {
        if self.fail_boundary {
            Err(Error::Stale)
        } else {
            Ok(seen)
        }
    }
    fn now(&self) -> Result<u64> {
        Ok(self.fresh)
    }
    fn write(&mut self, a: Attempt, output: Output<'_>, deadline: u64) -> Result<Delivery> {
        assert!(self.ready() && !self.settled.contains(&a.tag));
        assert!(matches!(output, Output::Lookup | Output::Submit { .. }));
        self.deadlines.push(deadline);
        if let Some(after) = self.after_write.take() {
            self.fresh = after;
        }
        self.writes
            .push((a.owner, a.tag, matches!(output, Output::Submit { .. })));
        if self.fail_write {
            // Transport::write leaves a failed channel stopped.
            self.stopped = true;
            Err(Error::Aborted)
        } else {
            Ok(Delivery::Written)
        }
    }
}

pub(super) fn setup(slot: Slot) -> (Work, Backend, Memory, [sms::Intent; 2]) {
    setup_pair([slot, Slot::ALL[1 - slot as usize]], false)
}

fn setup_pair(slots: [Slot; 2], report: bool) -> (Work, Backend, Memory, [sms::Intent; 2]) {
    setup_jobs(slots.map(|slot| (slot, 1, 1)), report)
}

pub(super) fn setup_jobs(
    entries: [(Slot, u64, usize); 2],
    report: bool,
) -> (Work, Backend, Memory, [sms::Intent; 2]) {
    let mut w = Work::new(None);
    let mut b = Backend::new(NonZeroU32::MIN);
    let jobs = entries.map(|(slot, at, length)| {
        let owner = Binding {
            slot,
            generation: u64::from(slot.number()) + 8,
        };
        b.update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
        w.sms_floor.bind(owner, 0);
        let options = a22x_telephony::backend::SmsOptions::new(None, report).unwrap();
        let id = b
            .draft_sms(owner, "00".into(), "x".repeat(length), options)
            .unwrap();
        let serial = w.next_serial().unwrap();
        w.sms.prepare(&mut b, owner, serial, at, id).unwrap()
    });
    let io = Memory {
        fresh: 3,
        ..Default::default()
    };
    (w, b, io, jobs)
}

pub(super) fn advance(w: &mut Work, b: &mut Backend, io: &mut Memory, now: u64) {
    w.sms_batch().0.advance(b, io, now).unwrap();
}

#[test]
fn queue_wakes_at_the_first_sms_deadline_without_a_transport_event() {
    for slot in Slot::ALL {
        let (mut work, mut core, io, jobs) = setup(slot);
        let until = jobs[0].deadline_ns;
        assert_eq!(work.operation_deadline(), Some(until));
        assert_eq!(
            work.sms.expire(&mut core, until - 1),
            Ok(sms::Step::Ignored)
        );
        assert_eq!(work.operation_deadline(), Some(until));
        assert_eq!(work.sms.expire(&mut core, until), Ok(sms::Step::Timeout));
        work.sms_completed().unwrap();
        assert_eq!(work.operation_deadline(), None);
        assert_eq!(work.completed.len(), jobs.len());
        for (reply, job) in work.completed.iter().zip(jobs) {
            assert_eq!(reply.owner, job.owner);
            assert_eq!(reply.serial, job.serial);
            assert!(matches!(reply.result, Err(Error::Timeout)));
            assert!(!work.sms.uncertain(job.owner.slot));
        }
        assert!(io.writes.is_empty());
        assert_eq!(
            work.sms.expire(&mut core, until + 1),
            Ok(sms::Step::Ignored)
        );
        assert!(work.sms.pop_completion().is_none());
    }
}

pub(super) fn centre(w: &mut Work, b: &mut Backend, io: &mut Memory, owner: Binding) {
    advance(w, b, io, 2);
    assert_eq!(io.writes, [(owner, 1, false)]);
    assert_eq!(
        w.sms.observe(
            b,
            owner,
            4,
            sms::Event {
                slot: owner.slot,
                sequence: Some(1),
                command: 0x040a,
                kind: 2,
                data: &[1, 0x91, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            }
        ),
        Ok(sms::Step::Ready)
    );
    let (a, issued) = w.message.take().unwrap();
    w.previous_part = Some((a, issued.serial));
    assert!(w.sms_floor.advance(owner, 1));
    io.fresh = 6;
}

fn finished(
    w: &mut Work,
    b: &mut Backend,
    io: &mut Memory,
    jobs: [sms::Intent; 2],
    results: [Result<()>; 2],
) {
    assert!(w.authority_changed);
    assert!(w.sms.head().is_none() && w.message.is_none() && w.previous_part.is_none());
    assert_eq!(w.completed.len(), 2);
    for ((c, job), expected) in w.completed.iter().zip(jobs).zip(results) {
        assert_eq!((c.owner, c.serial), (job.owner, job.serial));
        assert_eq!(c.result.as_ref().map(|_| ()).map_err(|e| *e), expected);
        let state = w.sms.state(b, job.id).unwrap();
        assert_eq!(state.mm(), if expected.is_ok() { 5 } else { 0 });
        assert_ne!(state, SmsState::Draft);
    }
    w.authority_changed = false;
    let before = (io.writes.len(), io.reserved, io.settled.len());
    let later = jobs[0].deadline_ns + 1;
    advance(w, b, io, later);
    assert_eq!(before, (io.writes.len(), io.reserved, io.settled.len()));
    assert_eq!(w.completed.len(), 2);
    assert!(!w.authority_changed && w.sms.pop_completion().is_none());
    for job in jobs {
        assert_eq!(
            w.sms.prepare(b, job.owner, 99, later, job.id),
            Err(Error::WrongState)
        );
    }
}

#[test]
fn overdue_reservation_or_missing_lane_finishes_both_invocations_before_any_write() {
    for slot in Slot::ALL {
        for late in [true, false] {
            let (mut w, mut b, mut io, jobs) = setup(slot);
            let error = if late {
                io.fresh = jobs[0].deadline_ns;
                Error::Timeout
            } else {
                io.fail_boundary = true;
                Error::Aborted
            };
            advance(&mut w, &mut b, &mut io, 2);
            assert!(io.writes.is_empty() && !io.stopped && b.unresolved().is_none());
            assert_eq!(io.settled, [1]);
            finished(&mut w, &mut b, &mut io, jobs, [Err(error); 2]);
        }
    }
}

#[test]
fn definite_reservation_refusal_retires_each_draft_once() {
    for slot in Slot::ALL {
        let (mut w, mut b, mut io, jobs) = setup(slot);
        io.fail_reserve = true;
        advance(&mut w, &mut b, &mut io, 2);
        assert_eq!(w.completed.len(), 1);
        assert_eq!(w.sms.state(&b, jobs[1].id), Ok(SmsState::Sending));
        advance(&mut w, &mut b, &mut io, 3);
        assert!(io.writes.is_empty() && !io.stopped && io.settled.is_empty());
        finished(&mut w, &mut b, &mut io, jobs, [Err(Error::Rejected); 2]);
    }
}

#[test]
fn failed_marker_handoff_and_missing_submit_receipt_never_restart_the_other_sim() {
    for slot in Slot::ALL {
        for after_write in [true, false] {
            let (mut w, mut b, mut io, jobs) = setup(slot);
            centre(&mut w, &mut b, &mut io, jobs[0].owner);
            io.fail_write = after_write;
            io.fail_settle = !after_write;
            advance(&mut w, &mut b, &mut io, 5);
            assert_eq!(io.writes.len(), 1 + usize::from(after_write));
            assert_eq!(io.settled, [1]);
            assert!(io.stopped);
            assert_eq!(w.sms.uncertain(slot), after_write);
            assert_eq!(
                w.sms.require_resolved(),
                if after_write {
                    Err(Error::WrongState)
                } else {
                    Ok(())
                }
            );
            assert_eq!(b.unresolved(), w.sms.uncertain_ticket(slot));
            finished(&mut w, &mut b, &mut io, jobs, [Err(Error::Aborted); 2]);
        }
    }
}

#[test]
fn perform_rejects_both_sim_drafts_before_allocating_another_serial() {
    use crate::api::{Action, Command};
    for slot in Slot::ALL {
        let (mut w, mut b, mut io, jobs) = setup(slot);
        centre(&mut w, &mut b, &mut io, jobs[0].owner);
        io.fail_write = true;
        advance(&mut w, &mut b, &mut io, 5);
        let ticket = w.sms.uncertain_ticket(slot).unwrap();
        finished(&mut w, &mut b, &mut io, jobs, [Err(Error::Aborted); 2]);
        let serial = w.serial;
        for job in jobs {
            let id = b
                .draft_sms(job.owner, "00".into(), "x".into(), Default::default())
                .unwrap();
            for wrapped in [false, true] {
                for stale in [false, true] {
                    let mut owner = job.owner;
                    if stale {
                        owner.generation += 1;
                    }
                    let cmd = Command {
                        owner,
                        action: Action::Send(id),
                    };
                    assert_eq!(
                        w.perform(&mut b, cmd, wrapped, false).err(),
                        Some(if stale {
                            Error::Stale
                        } else {
                            Error::WrongState
                        })
                    );
                    assert_eq!(w.serial, serial);
                    assert_eq!(w.sms.state(&b, id), Ok(SmsState::Draft));
                    assert_eq!(b.unresolved(), Some(ticket));
                    assert_eq!(w.sms.uncertain_ticket(slot), Some(ticket));
                    assert!(w.sms.head().is_none() && !w.authority_changed);
                    assert_eq!(w.completed.len(), 2);
                }
            }
        }
    }
}

#[test]
fn journal_failure_preserves_the_attributable_receipt_and_fences_the_follower() {
    for slot in Slot::ALL {
        for accepted in [false, true] {
            let (mut w, mut b, mut io, jobs) = setup(slot);
            let owner = jobs[0].owner;
            centre(&mut w, &mut b, &mut io, owner);
            advance(&mut w, &mut b, &mut io, 5);
            assert_eq!(io.writes, [(owner, 1, false), (owner, 2, true)]);
            let step = w
                .sms
                .observe(
                    &mut b,
                    owner,
                    7,
                    sms::Event {
                        slot,
                        sequence: Some(2),
                        command: 0x0401,
                        kind: 3,
                        data: &[0, u8::from(!accepted), 0, 17],
                    },
                )
                .unwrap();
            assert_eq!(
                step,
                if accepted {
                    sms::Step::Confirmed { reference: 17 }
                } else {
                    sms::Step::Rejected
                }
            );
            io.fail_settle = true;
            w.sms_batch().0.complete(Some(&mut io)).unwrap();
            assert!(io.stopped && w.authority_changed);
            assert_eq!(w.completed.len(), 1);
            assert_eq!(
                b.object(jobs[0].id).unwrap().sms_reference,
                accepted.then_some(17)
            );
            advance(&mut w, &mut b, &mut io, 8);
            assert_eq!(io.settled, [1, 2]);
            assert!(b.unresolved().is_none());
            let first = if accepted {
                Ok(())
            } else {
                Err(Error::Rejected)
            };
            finished(&mut w, &mut b, &mut io, jobs, [first, Err(Error::Aborted)]);
        }
    }
}

fn accepted_pair(slots: [Slot; 2], reference: u8) -> (Work, Backend, Memory, [sms::Intent; 2]) {
    let (mut w, mut b, mut io, jobs) = setup_pair(slots, true);
    let first = jobs[0];
    let owner = first.owner;
    centre(&mut w, &mut b, &mut io, owner);
    advance(&mut w, &mut b, &mut io, 5);
    fn event(slot: Slot, sequence: u64, command: u16, kind: u8, data: &[u8]) -> sms::Event<'_> {
        sms::Event {
            slot,
            sequence: Some(sequence),
            command,
            kind,
            data,
        }
    }
    // A generic positive acknowledgement and an unrelated notification
    // cannot complete the delayed Submit, even with a delivery report requested.
    for (response, expected) in [
        (
            event(owner.slot, 2, 0x8001, 2, &[4, 1, 0, 0, 0x80]),
            sms::Step::Ignored,
        ),
        (
            event(owner.slot, 3, 0x0402, 3, &[0, 0, 0, 7]),
            sms::Step::Foreign,
        ),
    ] {
        assert!(w
            .sms_floor
            .advance(owner, response.sequence.unwrap() as u32));
        assert_eq!(w.sms.observe(&mut b, owner, 7, response), Ok(expected));
        w.sms_batch().0.complete(Some(&mut io)).unwrap();
        assert_eq!(w.sms.state(&b, first.id), Ok(SmsState::Sending));
        assert!(w.completed.is_empty() && w.sms.pending(first.id));
    }
    let body = [0, 0, 0, reference];
    assert!(w.sms_floor.advance(owner, 4));
    assert_eq!(
        w.sms
            .observe(&mut b, owner, 8, event(owner.slot, 4, 0x0401, 3, &body)),
        Ok(sms::Step::Confirmed { reference })
    );
    w.sms_batch().0.complete(Some(&mut io)).unwrap();
    assert_eq!(w.completed.len(), 1);
    assert_eq!(
        (w.completed[0].owner, w.completed[0].serial),
        (owner, first.serial)
    );
    assert!(matches!(
        w.completed[0].result,
        Ok(Response::SmsSent { id, reference: actual }) if id == first.id && actual == reference
    ));
    assert_eq!(w.sms.head(), Some(jobs[1]));
    assert_eq!(io.settled, [1, 2]);
    assert!(b.unresolved().is_none());
    io.fresh = 12;
    (w, b, io, jobs)
}

#[test]
fn sent_is_visible_before_an_unknown_second_submit_on_the_same_sim() {
    for slot in Slot::ALL {
        for reference in [0, 61] {
            let (mut w, mut b, mut io, [first, second]) = accepted_pair([slot; 2], reference);
            io.fail_write = true;
            // Work::advance runs after receiving the event and before publication.
            advance(&mut w, &mut b, &mut io, 9);
            assert_eq!(io.reserved, 2);
            assert_eq!(io.writes.len(), 2);
            assert_eq!(w.completed.len(), 1);
            assert_eq!(w.sms.head(), Some(second));
            assert!(!w.sms.uncertain(slot) && !w.sms.pending(first.id));
            let object = b.object(first.id).unwrap();
            let (_, fields) = crate::bus::mm_child(object);
            assert_eq!(fields["State"].0.as_u64(), Some(5));
            assert_eq!(
                fields["MessageReference"].0.as_u64(),
                Some(reference.into())
            );
            assert_eq!(fields["DeliveryState"].0.as_u64(), Some(0x100));
            assert!(object.sms_options.delivery_report_request);
            // Publishing consumes this one response. Only the next turn
            // can reuse its cached centre for the following draft.
            let delivered = std::mem::take(&mut w.completed);
            assert!(matches!(
                delivered[0].result,
                Ok(Response::SmsSent { id, reference: actual }) if id == first.id && actual == reference
            ));
            advance(&mut w, &mut b, &mut io, 11);
            assert_eq!(io.writes[2], (second.owner, 3, true));
            assert!(io.stopped && w.sms.uncertain(slot));
            assert_eq!(w.completed.len(), 1);
            assert_eq!(w.completed[0].serial, second.serial);
            assert!(matches!(w.completed[0].result, Err(Error::Aborted)));
            assert_eq!(w.sms.state(&b, first.id), Ok(SmsState::Sent));
            assert_eq!(w.sms.state(&b, second.id), Ok(SmsState::Uncertain));
            assert_eq!(io.settled, [1, 2]);
            advance(&mut w, &mut b, &mut io, second.deadline_ns);
            assert_eq!(io.writes.len(), 3);
            assert_eq!(w.completed.len(), 1);
            assert_eq!(w.sms.require_resolved(), Err(Error::WrongState));
        }
    }
}

#[test]
fn replacement_before_publication_cannot_submit_the_waiting_draft() {
    for slot in Slot::ALL {
        let (mut w, mut b, mut io, [first, second]) = accepted_pair([slot; 2], 17);
        advance(&mut w, &mut b, &mut io, 9);
        let old = first.owner;
        w.interrupt(&mut b, old).unwrap();
        w.withdraw_sms(&mut b, old, 10, true).unwrap();
        let new = Binding {
            generation: old.generation + 1,
            ..old
        };
        b.update_line(Line {
            owner: new,
            state: LineState::Home,
        })
        .unwrap();
        w.sms_floor.bind(new, 50);
        advance(&mut w, &mut b, &mut io, 11);
        assert_eq!(io.reserved, 2);
        assert_eq!(io.writes.len(), 2);
        assert_eq!(w.completed.len(), 2);
        assert_eq!(
            (w.completed[0].owner, w.completed[0].serial),
            (old, first.serial)
        );
        assert!(matches!(
            w.completed[0].result,
            Ok(Response::SmsSent { id, reference: 17 }) if id == first.id
        ));
        assert_eq!(
            (w.completed[1].owner, w.completed[1].serial),
            (old, second.serial)
        );
        assert!(matches!(w.completed[1].result, Err(Error::WrongState)));
        assert!(b.object(first.id).is_err() && b.object(second.id).is_err());
        assert!(w.sms.head().is_none() && !w.sms.uncertain(slot));
        assert!(!w.sms_floor.advance(old, 51));
        assert_eq!(w.sms_floor.cursor(new), Some(50));
    }
}

#[test]
fn confirmed_send_does_not_defer_an_independent_line() {
    for slot in Slot::ALL {
        let other = Slot::ALL[1 - slot as usize];
        let (mut w, mut b, mut io, [first, second]) = accepted_pair([slot, other], 4);
        advance(&mut w, &mut b, &mut io, 9);
        assert_eq!(io.writes[2], (second.owner, 3, false));
        assert!(!w.sms.pending(first.id) && w.sms.pending(second.id));
        assert!(!w.sms.uncertain(slot));
        assert_eq!(w.completed.len(), 1);
    }
}

#[path = "sms_deadline_cases.rs"]
mod deadlines;

#[test]
fn a_lost_reply_fences_only_its_lane_and_never_the_transport() {
    for slot in Slot::ALL {
        let (mut w, mut b, mut io, jobs) = setup(slot);
        centre(&mut w, &mut b, &mut io, jobs[0].owner);
        advance(&mut w, &mut b, &mut io, 5);
        assert_eq!(io.writes.len(), 2);
        let due = jobs[0].deadline_ns;
        io.fresh = due;
        advance(&mut w, &mut b, &mut io, due);
        assert!(!io.stopped);
        assert_eq!(w.sms.state(&b, jobs[0].id), Ok(SmsState::Uncertain));
        w.sms.release_uncertain(&mut b, due).unwrap();
        assert!(b.unresolved().is_none());
        let other = jobs[1].owner.slot;
        assert_eq!(w.sms.require_lane(slot), Err(Error::WrongState));
        assert_eq!(w.sms.require_lane(other), Ok(()));
        // The other card sends at once; its reply cannot be the lost one.
        let owner = jobs[1].owner;
        let id = b
            .draft_sms(owner, "00".into(), "y".into(), Default::default())
            .unwrap();
        let serial = w.next_serial().unwrap();
        w.sms.prepare(&mut b, owner, serial, due, id).unwrap();
        let before = io.writes.len();
        io.fresh = due + 1;
        advance(&mut w, &mut b, &mut io, due + 1);
        assert_eq!(io.writes.len(), before + 1);
        assert_eq!(io.writes[before].0, owner);
        assert!(!io.stopped);
        // The same lane opens only after the quarantine.
        let q = a22x_sms_core::QUARANTINE_NS;
        w.sms.release_uncertain(&mut b, due + q - 1).unwrap();
        assert!(w.sms.uncertain(slot));
        w.sms.release_uncertain(&mut b, due + q).unwrap();
        assert!(!w.sms.uncertain(slot));
        assert_eq!(w.sms.require_lane(slot), Ok(()));
    }
}
