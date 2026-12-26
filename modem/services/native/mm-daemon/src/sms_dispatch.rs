//! Finish each admitted Send exactly once, including failures between a
//! durable reservation and the first write. The publisher sends State and
//! MessageReference before taking the original invocation by its serial.
use super::{
    boottime, ims_sms, sms, Attempt, Backend, Binding, Completion, Delivery, Error, Output,
    Response, Result, Transport, Work,
};
use a22x_ims_runtime::service::dispatch::sms::submit::Act;

// Only the scheduler can construct a live transport. Tests can exercise the
// same handoff in memory, including time spent waiting for journal sync.
trait Port {
    fn ready(&self) -> bool;
    fn reserve(&mut self, owner: Binding, serial: u64, part: u8) -> Result<Attempt>;
    fn settle(&mut self, attempt: Attempt) -> Result<()>;
    fn stop(&mut self);
    fn boundary(&self, owner: Binding, seen: u32) -> Result<u32>;
    fn now(&self) -> Result<u64>;
    fn write(&mut self, attempt: Attempt, output: Output<'_>, deadline: u64) -> Result<Delivery>;
}

impl Port for Transport {
    fn ready(&self) -> bool {
        Transport::ready(self).is_ok()
    }
    fn reserve(&mut self, owner: Binding, serial: u64, part: u8) -> Result<Attempt> {
        Transport::reserve_op(
            self,
            owner,
            serial,
            part,
            crate::transport::OpKind::SmsSubmit,
        )
    }
    fn settle(&mut self, attempt: Attempt) -> Result<()> {
        Transport::settle(self, attempt)
    }
    fn stop(&mut self) {
        self.unknown()
    }
    fn boundary(&self, owner: Binding, seen: u32) -> Result<u32> {
        Transport::boundary(self, owner, false, seen)
    }
    fn now(&self) -> Result<u64> {
        boottime()
    }
    fn write(&mut self, attempt: Attempt, output: Output<'_>, deadline: u64) -> Result<Delivery> {
        Transport::write(self, attempt, output, deadline)
    }
}

// Borrow the existing scheduler fields. No second queue or payload copy.
struct Batch<'a> {
    sms: &'a mut sms::State,
    cursors: &'a sms::Cursors,
    issued: &'a mut Option<(Attempt, sms::Issued)>,
    previous: &'a mut Option<(Attempt, u64)>,
    replies: &'a mut Vec<Completion>,
    changed: &'a mut bool,
    messages: &'a mut ims_sms::Messages,
}

impl Work {
    fn sms_batch(&mut self) -> (Batch<'_>, Option<&mut Transport>) {
        (
            Batch {
                sms: &mut self.sms,
                cursors: &self.sms_floor,
                issued: &mut self.message,
                previous: &mut self.previous_part,
                replies: &mut self.completed,
                changed: &mut self.authority_changed,
                messages: &mut self.messages,
            },
            self.io.as_mut(),
        )
    }

    pub(super) fn sms_completed(&mut self) -> Result<()> {
        let (mut batch, io) = self.sms_batch();
        batch.complete(io)
    }

    pub(super) fn next_sms(&mut self, backend: &mut Backend) -> Result<()> {
        self.release_uncertain_sms(backend, boottime()?)?;
        let (mut batch, io) = self.sms_batch();
        batch.advance(backend, io.ok_or(Error::Unsupported)?, boottime()?)?;
        self.release_uncertain_sms(backend, boottime()?)
    }

    /// Never on a stopped transport: there the old fence still holds.
    fn release_uncertain_sms(&mut self, backend: &mut Backend, now: u64) -> Result<()> {
        if self.io.as_ref().is_some_and(|io| io.ready().is_ok()) {
            self.sms.release_uncertain(backend, now)?;
        }
        Ok(())
    }
}

impl Batch<'_> {
    fn complete(&mut self, mut io: Option<&mut impl Port>) -> Result<()> {
        while let Some(c) = self.sms.pop_completion() {
            let job = c.intent;
            let issued = self.issued.filter(|(_, i)| i.serial == job.serial);
            let previous = self.previous.filter(|(_, s)| *s == job.serial);
            let marker = match (issued, previous) {
                (Some((a, i)), None)
                    if a.owner == job.owner
                        && i.ticket.owner() == job.owner
                        && i.ticket.object() == job.id =>
                {
                    *self.issued = None;
                    // Expired or withdrawn while the network had it: the
                    // modem never did, whatever still comes from there.
                    if self
                        .messages
                        .part
                        .take_if(|p| p.serial == i.serial)
                        .is_some()
                    {
                        self.sms.no_late_reply(job.owner.slot);
                    }
                    Some(a)
                }
                (None, Some((a, _))) if a.owner == job.owner => {
                    *self.previous = None;
                    Some(a)
                }
                (None, None) if !c.uncertain => None,
                _ => {
                    if let Some(io) = io.as_deref_mut() {
                        io.stop();
                    }
                    return Err(Error::Protocol);
                }
            };
            if let Some(a) = marker {
                let io = io.as_deref_mut().ok_or(Error::Protocol)?;
                // A failed settlement fences the shared transport. It cannot
                // revoke an attributable modem receipt or eat its callback.
                // An unknown result belongs to its request and lane (see
                // release_uncertain); only a journal which cannot be
                // settled makes the channel itself unusable.
                if !io.ready() || io.settle(a).is_err() {
                    io.stop();
                }
            }
            self.replies.push(Completion {
                owner: job.owner,
                serial: job.serial,
                result: c.result.map(|reference| Response::SmsSent {
                    id: job.id,
                    reference,
                }),
            });
            *self.changed = true;
        }
        Ok(())
    }

    // This dispatcher knows when a marker precedes its write or belongs
    // to a previous part with a matching receipt. Finish overdue invocations
    // before considering the next queue head.
    fn expire_unissued(&mut self, b: &mut Backend, io: &mut impl Port, now: u64) -> Result<bool> {
        if self.issued.is_some()
            || !io.ready()
            || self.sms.deadline_ns().is_none_or(|deadline| now < deadline)
        {
            return Ok(false);
        }
        let marker = self.previous.map(|(a, serial)| (a.owner, serial));
        if self.previous.is_some_and(|(a, _)| a.tag == 0) {
            io.stop();
            return Err(Error::Protocol);
        }
        self.sms
            .expire_unissued(b, now, marker)
            .inspect_err(|_| io.stop())?;
        self.complete(Some(io))?;
        if !io.ready() {
            self.abort_followers(b, io, now)?;
        }
        Ok(true)
    }

    fn advance(&mut self, b: &mut Backend, io: &mut impl Port, now: u64) -> Result<()> {
        if self.expire_unissued(b, io, now)? {
            return Ok(());
        }
        self.sms.expire(b, now)?;
        self.complete(Some(io))?;
        if self.issued.is_some() {
            return self.over_ims(b, io, now);
        }
        if !io.ready() {
            return self.abort_followers(b, io, now);
        }
        // The publisher drains replies after State, MessageReference and
        // Authority1 are coherent. With a cached centre a following Send
        // could otherwise set SMS_UNCERTAIN on the same turn as State=5.
        // Keep the original deadline and do not reserve the next marker.
        if self.replies.iter().any(|c| {
            matches!(c.result, Ok(Response::SmsSent { .. }))
                && b.line(c.owner.slot).owner == c.owner
                && self.sms.busy(c.owner.slot)
        }) {
            return Ok(());
        }
        let ticket = self.sms.next(b, now)?;
        self.complete(Some(io))?;
        let Some(ticket) = ticket else { return Ok(()) };
        let owner = ticket.owner();
        let serial = self.sms.head().ok_or(Error::Protocol)?.serial;
        let (part, _) = b.sms_progress(ticket).ok_or(Error::Protocol)?;
        let a = match io.reserve(owner, serial, part) {
            Ok(a) => a,
            Err(_) => {
                self.sms.refuse(b, ticket, now)?;
                return self.complete(Some(io));
            }
        };
        // The new durable marker must overlap the previous confirmed part.
        // On failed retirement keep both markers and forbid either write.
        if let Some((old, previous_serial)) = self.previous.take() {
            if old.owner != owner || previous_serial != serial {
                io.stop();
                return Err(Error::Protocol);
            }
            if io.settle(old).is_err() {
                io.stop();
                self.sms.interrupt(b, owner, now)?;
                return self.complete(Some(io));
            }
        }
        // Until request() succeeds the current reservation is unissued.
        // Every terminal path below owns this same marker exactly once.
        *self.previous = Some((a, serial));
        let floor = sms::sms_floor(self.cursors.cursor(owner), |seen| io.boundary(owner, seen));
        let fresh = io.now();
        let (Ok(floor), Ok(fresh)) = (floor, fresh) else {
            self.sms.interrupt(b, owner, now)?;
            return self.complete(Some(io));
        };
        if fresh < now {
            io.stop();
            self.sms.interrupt(b, owner, now)?;
            return self.complete(Some(io));
        }
        let now = fresh;
        if self.expire_unissued(b, io, now)? {
            return Ok(());
        }
        // A message for help keeps the way which it always had.
        let path = self.messages.ready(owner).filter(|_| {
            b.object(ticket.object())
                .is_ok_and(|o| !help(&o.number, b, owner))
        });
        let request = match self.sms.request(b, ticket, u64::from(floor), now) {
            Ok(request) => request,
            // request() revalidates after sync and has already queued the
            // terminal reply. Never restart this Send on the next poll.
            Err(Error::Timeout | Error::Aborted | Error::Rejected) => {
                if self.sms.head().is_some_and(|job| job.serial == serial) {
                    io.stop();
                    return Err(Error::Protocol);
                }
                return self.complete(Some(io));
            }
            Err(error) => return Err(error),
        };
        let output = match request {
            sms::Request::Lookup { .. } => Output::Lookup,
            sms::Request::Submit { centre, part, .. } if path.is_some() => {
                let scope = path.ok_or(Error::Protocol)?;
                let place = (part.number, part.total);
                let until = ticket.deadline();
                self.messages
                    .hand_over(scope, a, serial, centre, part.bytes, place, until);
                let issued = self.sms.issued(b).ok_or(Error::Protocol)?;
                *self.previous = None;
                *self.issued = Some((a, issued));
                return Ok(());
            }
            sms::Request::Submit { centre, part, .. } => Output::Submit {
                centre,
                tpdu: part.bytes,
                number: part.number,
                total: part.total,
            },
        };
        let sent = io.write(a, output, ticket.deadline());
        let issued = self.sms.issued(b).ok_or(Error::Protocol)?;
        *self.previous = None;
        *self.issued = Some((a, issued));
        self.written(b, io, now, sent)
    }

    /// After the only write of an issued request to the modem.
    fn written(
        &mut self,
        b: &mut Backend,
        io: &mut impl Port,
        now: u64,
        sent: Result<Delivery>,
    ) -> Result<()> {
        let (_, issued) = (*self.issued).ok_or(Error::Protocol)?;
        if matches!(sent, Ok(Delivery::Written)) {
            // BOOTTIME includes suspension inside write(). Even if the
            // request did leave, no late receipt may confirm this part.
            match io.now() {
                Ok(after) if after >= now => {
                    self.sms.expire(b, after)?;
                    return self.complete(Some(io));
                }
                _ => io.stop(),
            }
        }
        self.sms.write_failed(b, issued, now)?;
        self.complete(Some(io))
    }

    /// The end of a part which was given to the registration of its line.
    fn over_ims(&mut self, b: &mut Backend, io: &mut impl Port, now: u64) -> Result<()> {
        let Some((part, act, reference)) = self.messages.ended() else {
            return Ok(());
        };
        let Some((attempt, issued)) = *self.issued else {
            return Err(Error::Protocol);
        };
        if part.attempt != attempt || part.serial != issued.serial {
            return Err(Error::Protocol);
        }
        match act {
            Act::Wait => return Err(Error::Protocol),
            Act::Done => {
                let step = self.sms.settle(b, issued, Some(reference), now)?;
                if step == sms::Step::Ready {
                    // The next part has its own marker, as with the modem.
                    *self.previous = self.issued.take().map(|(a, i)| (a, i.serial));
                }
            }
            Act::Fail => {
                self.sms.settle(b, issued, None, now)?;
            }
            Act::Unknown => {
                self.sms.write_failed(b, issued, now)?;
                self.complete(Some(io))?;
                self.sms.no_late_reply(part.scope.owner.slot);
                return Ok(());
            }
            Act::FallbackNas => {
                // Proven: it has not left, or the network has refused it. The
                // modem gets the same part once, under the same marker.
                if !io.ready() {
                    self.sms.settle(b, issued, None, now)?;
                    return self.complete(Some(io));
                }
                let output = Output::Submit {
                    centre: &part.centre,
                    tpdu: &part.tpdu,
                    number: part.number,
                    total: part.total,
                };
                let sent = io.write(attempt, output, part.deadline);
                return self.written(b, io, now, sent);
            }
        }
        // Too late for its own deadline: unknown, but not to the modem.
        self.sms.no_late_reply(part.scope.owner.slot);
        self.complete(Some(io))
    }

    fn abort_followers(&mut self, b: &mut Backend, io: &mut impl Port, now: u64) -> Result<()> {
        // A failed settlement keeps its journal barrier. No follower can
        // reuse either lane, even if its own deadline is later.
        if let Some(job) = self.sms.head() {
            self.sms.interrupt(b, job.owner, now)?;
            self.complete(Some(io))?;
        }
        Ok(())
    }
}

/// The list of the voice service, with the numbers of this card.
fn help(number: &str, b: &Backend, owner: Binding) -> bool {
    a22x_voice_service::cs::wire::emergency(number, a22x_voice_service::card(b, owner))
}

#[cfg(test)]
#[path = "sms_ims_cases.rs"]
mod ims_tests;
#[cfg(test)]
#[path = "sms_dispatch_cases.rs"]
mod tests;
