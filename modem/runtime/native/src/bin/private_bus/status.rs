//! Named synthetic D18 status fixtures. Clients cannot supply a raw packet.
//! The existing one-owner ticket and receipt cover lookup and all parts.
use super::{bus::*, Adapter};
use a22x_telephony::{
    backend::Ticket,
    sms_status::{Event, Phase, Protocol, Request, Step},
    subscription::Slot,
    Error,
};
use dbus::Message;

#[derive(Default)]
pub(super) struct Evidence {
    protocol: Protocol,
    floor: [u64; 2],
    lookups: u64,
}

impl Adapter {
    fn issue_status(&mut self, ticket: Ticket, now: u64) -> Result<(), Error> {
        let floor = self.status.floor[ticket.owner().slot as usize];
        match self
            .status
            .protocol
            .request(&mut self.engine, ticket, floor, now)?
        {
            Request::Lookup { .. } => self.status.lookups = self.status.lookups.saturating_add(1),
            Request::Submit { part, .. } => {
                if part.number == 1 {
                    self.submissions = self.submissions.saturating_add(1);
                }
                self.sms_parts = self.sms_parts.saturating_add(1);
            }
        }
        Ok(())
    }

    pub(super) fn begin_status(&mut self, ticket: Ticket) -> Result<(), Error> {
        if let Err(e) = self.issue_status(ticket, self.now()) {
            self.status
                .protocol
                .cursor_failed(&mut self.engine, ticket)?;
            self.journal.settle(ticket.into())?;
            return Err(e);
        }
        Ok(())
    }

    fn status_ticket(&self) -> Option<Ticket> {
        self.pending.as_ref().filter(|p| p.events).map(|p| p.ticket)
    }

    pub(super) fn expire_status(&mut self) -> Result<(), Error> {
        let Some(ticket) = self.status_ticket() else {
            return Ok(());
        };
        let now = self.now();
        let step = self.status.protocol.expire(&mut self.engine, now)?;
        self.advance_status(ticket, step, now)
    }

    fn advance_status(&mut self, ticket: Ticket, step: Step, now: u64) -> Result<(), Error> {
        let result = match step {
            Step::Foreign | Step::Ignored => return Ok(()),
            Step::Ready => match self.issue_status(ticket, now) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    self.status
                        .protocol
                        .cursor_failed(&mut self.engine, ticket)?;
                    Err(e)
                }
            },
            Step::Confirmed { .. } => Ok(()),
            Step::Aborted => Err(Error::Aborted),
            Step::Timeout => Err(Error::Timeout),
            Step::Rejected => Err(Error::Rejected),
        };
        if self.engine.unresolved().is_none() {
            if let Err(e) = self.journal.settle(ticket.into()) {
                self.respond(ticket, Err(e));
                return Err(e);
            }
        }
        self.respond(ticket, result);
        Ok(())
    }

    pub(super) fn status_control(&mut self, req: &Message, method: &str) -> Reply {
        let err = |e| failure(REPLAY, e);
        let reply = req.method_return();
        if method == "SmsPhase" {
            let code: u8 = match self.status.protocol.phase() {
                Some(Phase::Centre) => 10,
                Some(Phase::Submit) => 1,
                None => 0,
            };
            return Ok(reply.append2(self.status.lookups, code));
        }
        let ticket = self.status_ticket().ok_or_else(|| err(Error::Stale))?;
        let serial = req.read1::<u64>().map_err(|_| invalid())?;
        if ticket.serial() != serial || self.journal.outstanding() != Some(ticket.into()) {
            return Err(err(Error::Stale));
        }
        let now = self.now();
        let step = if method == "SmsWriteFailed" {
            self.status
                .protocol
                .write_failed(&mut self.engine, ticket, now)
        } else {
            let (_, number, generation, seq, status, reference): (u64, u8, u64, u64, String, u8) =
                req.read_all().map_err(|_| invalid())?;
            let slot = Slot::try_from(number).map_err(err)?;
            if self.engine.line(slot).owner.generation != generation {
                return Err(err(Error::Stale));
            }
            let accepted = [0, 0, 0, reference];
            if status != "accepted" && reference != 0 {
                return Err(invalid());
            }
            let (command, kind, data): (u16, u8, &[u8]) = match status.as_str() {
                "centre" => (0x040a, 2, &[3, 0x91, 0x21, 0xf3, 0, 0, 0, 0, 0, 0, 0, 0]),
                "invalid-centre" => (0x040a, 2, &[0; 12]),
                "accepted" => (0x0401, 3, &accepted),
                "negative" => (0x0401, 3, &[0, 1, 0, 0]),
                "incomplete" => (0x0401, 3, &[0; 3]),
                "generic-lookup-failure" => (0x8001, 3, &[4, 10, 0, 1, 0]),
                "generic-submit-failure" => (0x8001, 3, &[4, 1, 0, 1, 0]),
                "generic-submit-ok" => (0x8001, 3, &[4, 1, 0, 0, 0x80]),
                _ => return Err(invalid()),
            };
            let floor = &mut self.status.floor[slot as usize];
            *floor = (*floor).max(seq);
            self.status.protocol.observe(
                &mut self.engine,
                Event {
                    slot,
                    sequence: Some(seq),
                    command,
                    kind,
                    data,
                },
                now,
            )
        }
        .map_err(err)?;
        self.advance_status(ticket, step, now).map_err(err)?;
        Ok(reply)
    }
}
