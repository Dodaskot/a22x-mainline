use super::{
    Backend, Binding, Completion, Context, Error, Event, Inbox, Intent, Issued, Request, Result,
    Scan, Service, Step,
};
use a22x_telephony::backend::{Outcome, Ticket};

/// Store the caller's durable attempt under this identity. Tags must increase
/// within one transport epoch, including across SIMs and multipart boundaries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Marker {
    pub owner: Binding,
    pub tag: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Reservation {
    pub intent: Intent,
    pub ticket: Ticket,
    pub part: u8,
    pub total: u8,
    // Lookup and first part can have the same ticket, part and serial.
    sequence: u64,
}

#[must_use]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Journal {
    Settle(Marker),
    /// Leave the durable marker in place and stop both lanes.
    Fence(Marker),
}

#[must_use]
#[derive(Debug)]
pub struct Update {
    pub step: Step,
    pub replies: Vec<Completion>,
    pub journal: Option<Journal>,
    pub next: Option<Reservation>,
}

#[must_use]
pub enum Dispatch<'a> {
    Issue(Request<'a>),
    Finished(Update),
}

#[derive(Default)]
pub(super) struct Flight {
    sequence: u64,
    high_tag: u64,
    proposal: Option<Reservation>,
    active: Option<(Reservation, Marker)>,
    // Keep the original invocation alongside the acknowledged marker.
    // The marker tag alone is a transport sequence, not a Send serial.
    previous: Option<(u64, Marker)>,
    boundary: [Option<(Binding, u64)>; 2],
}

impl Service {
    // The marker sequence and high tag are shared across both lanes and
    // must keep increasing. Only a reader's event floor is generation-local.
    fn retire_readers(&mut self, core: &Backend) {
        for cursor in &mut self.flight.boundary {
            if let Some((owner, _)) = cursor.filter(|(owner, _)| !super::current(core, *owner)) {
                self.queue.retire_reader(owner);
                *cursor = None;
            }
        }
    }

    fn collect(&mut self, step: Step) -> Update {
        let replies: Vec<_> = self.queue.drain().collect();
        let mut journal = None;
        if let Some(first) = replies.first() {
            self.flight.proposal = None;
            let previous = self.flight.previous.take().map(|(_, m)| m);
            let marker = self.flight.active.take().map(|(_, m)| m).or(previous);
            journal = marker.map(if first.uncertain {
                Journal::Fence
            } else {
                Journal::Settle
            });
        }
        Update {
            step,
            replies,
            journal,
            next: None,
        }
    }

    fn expire(&mut self, core: &mut Backend, ctx: Context) -> Result<Step> {
        self.retire_readers(core);
        if let Some(head) = self
            .queue
            .head()
            .filter(|h| !ctx.gate.open() || !self.source_current(core, h.id))
        {
            self.queue.interrupt(core, head.owner, ctx.now_ns)
        } else {
            self.queue.expire(core, ctx.now_ns)
        }
    }

    /// Resolve a withdrawn local head through the same gate as MM. An
    /// accepted handoff, even between parts, keeps the full interruption
    /// semantics and cannot advance to another request on this tick.
    fn next_lane(&mut self, core: &mut Backend, ctx: Context) -> Result<(Update, bool)> {
        self.retire_readers(core);
        self.aliases.retain(|id, _| core.object(*id).is_ok());
        let mut skipped = false;
        while let Some(head) = self
            .queue
            .head()
            .filter(|h| ctx.gate.open() && ctx.now_ns < h.deadline_ns)
        {
            let line = core.line(head.owner.slot);
            // A confirmed card searching after resume still owns a deferred
            // Send. State::next waits for registration before issuing it.
            if line.owner == head.owner
                && line.state.unlocked()
                && self.source_current(core, head.id)
            {
                break;
            }
            // Validate every skipped alias before the lower-level queue can
            // grant its next ticket. A reserved job cannot be skipped.
            let step = self.queue.withdraw(core, head.owner, ctx.now_ns)?;
            if step != Step::Rejected {
                return Ok((self.collect(step), false));
            }
            skipped = true;
        }
        if skipped {
            return Ok((self.collect(Step::Rejected), true));
        }
        let step = if !ctx.gate.open() {
            self.expire(core, ctx)?
        } else if self.flight.active.is_none()
            && self.flight.proposal.is_none()
            && self.queue.head().is_some_and(|head| {
                ctx.now_ns >= head.deadline_ns && self.source_current(core, head.id)
            })
        {
            // Like MM's dispatcher, a poll waking between acknowledged
            // parts can prove that no write is outstanding. Expire only
            // overdue invocations, and settle the exact previous marker.
            let marker = self.flight.previous.map(|(serial, m)| (m.owner, serial));
            self.queue.expire_unissued(core, ctx.now_ns, marker)?
        } else {
            self.queue.check_pending(core, ctx.now_ns)?
        };
        Ok((self.collect(step), false))
    }

    /// Drive even in the absence of modem events. Expiry always precedes the
    /// existing inbox writer / poll_with handoff. No second directory scan.
    pub fn poll(
        &mut self,
        core: &mut Backend,
        ctx: Context,
        inbox: Option<&Inbox>,
    ) -> Result<(Update, Scan)> {
        let (update, _) = self.next_lane(core, ctx)?;
        let scan = match inbox {
            None => Scan::Unavailable,
            Some(i) if i.writer_pending() => Scan::Writer,
            Some(_) => Scan::Poll,
        };
        Ok((update, scan))
    }

    /// One proposal per request. The caller synchronously reserves the marker
    /// or reports a definite failure through refuse before resuming the loop.
    pub fn send_next(&mut self, core: &mut Backend, ctx: Context) -> Result<Update> {
        let (mut update, skipped) = self.next_lane(core, ctx)?;
        if (!update.replies.is_empty() && !skipped)
            || self.flight.active.is_some()
            || self.flight.proposal.is_some()
        {
            return Ok(update);
        }
        // A deferred head may be waiting for voice. Still return completions
        // for older generations retired by next() before it hit that head.
        // No ticket was acquired and the original deadline remains in force.
        let ticket = self.queue.next(core, ctx.now_ns)?;
        update.replies.extend(self.queue.drain());
        if let Some(ticket) = ticket {
            let intent = self.queue.head().ok_or(Error::Protocol)?;
            let (part, total) = core.sms_progress(ticket).ok_or(Error::Stale)?;
            self.flight.sequence = self.flight.sequence.checked_add(1).ok_or(Error::TooMany)?;
            let proposal = Reservation {
                intent,
                ticket,
                part,
                total,
                sequence: self.flight.sequence,
            };
            self.flight.proposal = Some(proposal);
            update.next = Some(proposal);
        }
        Ok(update)
    }

    /// Only after the new marker is durable may the previous marker retire.
    pub fn reserve(&mut self, proposal: Reservation, marker: Marker) -> Result<Option<Journal>> {
        if self.flight.proposal != Some(proposal)
            || marker.owner != proposal.intent.owner
            || marker.tag <= self.flight.high_tag
        {
            return Err(Error::Stale);
        }
        self.flight.proposal = None;
        self.flight.high_tag = marker.tag;
        self.flight.active = Some((proposal, marker));
        Ok(self.flight.previous.take().map(|(_, m)| Journal::Settle(m)))
    }

    /// A definitive local refusal before borrowing any request. This is also
    /// the cleanup path if the caller could not settle the prior marker.
    pub fn refuse(
        &mut self,
        core: &mut Backend,
        proposal: Reservation,
        now_ns: u64,
    ) -> Result<Update> {
        if self.flight.proposal != Some(proposal)
            && self.flight.active.map(|(p, _)| p) != Some(proposal)
        {
            return Err(Error::Stale);
        }
        let step = self.queue.refuse(core, proposal.ticket, now_ns)?;
        Ok(self.collect(step))
    }

    fn active(&self, marker: Marker) -> Result<Reservation> {
        self.flight
            .active
            .filter(|(_, expected)| *expected == marker)
            .map(|(proposal, _)| proposal)
            .ok_or(Error::Stale)
    }

    /// Boundary from a shared voice/SMS reader. Keep the binding sampled with
    /// that cursor. A cursor from a different SIM or an earlier generation
    /// cannot authorize a request, even with an identical sequence number.
    pub fn request_from<'a>(
        &'a mut self,
        core: &'a mut Backend,
        ctx: Context,
        marker: Marker,
        boundary: Option<(Binding, u64)>,
    ) -> Result<Dispatch<'a>> {
        let floor = boundary.and_then(|(owner, seq)| (owner == marker.owner).then_some(seq));
        self.request(core, ctx, marker, floor)
    }

    /// For an already owner-checked cursor. A shared reader uses request_from.
    /// Re-read gate, generation, BOOTTIME and per-lane cursor after reservation.
    /// A missing/regressed boundary aborts the queue before any new issue.
    /// A Finished update includes the unused marker and original callbacks.
    pub fn request<'a>(
        &'a mut self,
        core: &'a mut Backend,
        ctx: Context,
        marker: Marker,
        floor: Option<u64>,
    ) -> Result<Dispatch<'a>> {
        let proposal = self.active(marker)?;
        if self.queue.phase().is_some() {
            return Err(Error::InProgress);
        }
        let step = self.expire(core, ctx)?;
        if step != Step::Ignored {
            return Ok(Dispatch::Finished(self.collect(step)));
        }
        let cursor = &mut self.flight.boundary[marker.owner.slot as usize];
        let Some(floor) = floor
            .filter(|f| !cursor.is_some_and(|(owner, high)| marker.owner == owner && *f < high))
        else {
            let step = self.queue.interrupt(core, marker.owner, ctx.now_ns)?;
            return Ok(Dispatch::Finished(self.collect(step)));
        };
        // A bad boundary interrupts the entire queue above. A confirmed local
        // refusal for a competing call only retires this unissued message.
        let step = self.queue.check_pending(core, ctx.now_ns)?;
        if step != Step::Ignored {
            return Ok(Dispatch::Finished(self.collect(step)));
        }
        let request = self
            .queue
            .request(core, proposal.ticket, floor, ctx.now_ns)?;
        *cursor = Some((marker.owner, floor));
        Ok(Dispatch::Issue(request))
    }

    /// Retain the current Marker and Issued together for asynchronous failures.
    pub fn issued(&self, core: &Backend) -> Option<(Marker, Issued)> {
        Some((self.flight.active?.1, self.queue.issued(core)?))
    }

    pub fn write_failed(
        &mut self,
        core: &mut Backend,
        now_ns: u64,
        marker: Marker,
        issued: Issued,
    ) -> Result<Update> {
        self.active(marker)?;
        self.retire_readers(core);
        let step = self.queue.write_failed(core, issued, now_ns)?;
        Ok(self.collect(step))
    }

    /// Keep the binding captured by the reader, even if the callback is
    /// deferred. Reconstructing it from the current slot can turn a late
    /// reply into a receipt for the replacement SIM.
    pub fn observe_from(
        &mut self,
        core: &mut Backend,
        ctx: Context,
        marker: Marker,
        source: Binding,
        event: Event<'_>,
    ) -> Result<Update> {
        if source != marker.owner {
            return Err(Error::Stale);
        }
        self.observe(core, ctx, marker, event)
    }

    /// For events already checked against the exact generation of the marker.
    pub fn observe(
        &mut self,
        core: &mut Backend,
        ctx: Context,
        marker: Marker,
        event: Event<'_>,
    ) -> Result<Update> {
        let proposal = self.active(marker)?;
        if self.queue.phase().is_none() || event.slot != marker.owner.slot {
            return Err(Error::Stale);
        }
        let step = self.expire(core, ctx)?;
        if step != Step::Ignored {
            return Ok(self.collect(step));
        }
        let seq = event.sequence;
        let step = self.queue.observe(core, marker.owner, ctx.now_ns, event)?;
        if let Some(seq) = seq.filter(|_| step != Step::Foreign) {
            if let Some((_, high)) = &mut self.flight.boundary[marker.owner.slot as usize] {
                *high = (*high).max(seq);
            }
        }
        if step == Step::Ready {
            self.flight.active = None;
            self.flight.previous = Some((proposal.intent.serial, marker));
        }
        Ok(self.collect(step))
    }

    /// Independently verified evidence only. Ordinary late events are stale.
    /// Resolving a fence never creates another request or another reply.
    pub fn reconcile(
        &mut self,
        core: &mut Backend,
        ticket: Ticket,
        part: u8,
        outcome: Outcome,
    ) -> Result<()> {
        self.queue.reconcile(core, ticket, part, outcome)
    }
}

#[test]
fn idle_withdrawal_erases_only_the_retired_reader_floor() {
    use a22x_telephony::subscription::{Line, LineState, Slot};
    use std::num::NonZeroU32;
    for removed in Slot::ALL {
        let mut b = Backend::new(NonZeroU32::MIN);
        let mut s = Service::default();
        let owners = Slot::ALL.map(|slot| Binding {
            slot,
            generation: 1,
        });
        for owner in owners {
            b.update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
            s.flight.boundary[owner.slot as usize] = Some((owner, 91));
        }
        s.flight.sequence = 7;
        s.flight.high_tag = 22;
        b.update_line(Line {
            owner: Binding {
                slot: removed,
                generation: 2,
            },
            state: LineState::Absent,
        })
        .unwrap();
        let (u, _) = s.poll(&mut b, Context::default(), None).unwrap();
        assert!(u.replies.is_empty() && u.journal.is_none() && u.next.is_none());
        for owner in owners {
            assert_eq!(
                s.flight.boundary[owner.slot as usize],
                (owner.slot != removed).then_some((owner, 91))
            );
        }
        assert_eq!((s.flight.sequence, s.flight.high_tag), (7, 22));
    }
}
