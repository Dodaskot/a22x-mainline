//! D18 SMS reply matching inside a single owner.
//! Input events and monotonic cursor boundaries come from that owner.
//! This module never opens an event queue or writes a modem command.
use crate::{
    backend::{Backend, Outcome, SmsPart, Ticket},
    subscription::{Binding, Slot},
    Error,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Centre,
    Submit,
}

impl Phase {
    fn request(self) -> u8 {
        match self {
            Phase::Centre => 10,
            Phase::Submit => 1,
        }
    }
}

/// A borrowed, single-use output for the caller's existing transport.
pub enum Request<'a> {
    Lookup {
        owner: Binding,
    },
    Submit {
        owner: Binding,
        centre: &'a [u8],
        part: SmsPart<'a>,
    },
}

/// One event in the owning lane. A missing sequence cannot prove a reply.
pub struct Event<'a> {
    pub slot: Slot,
    pub sequence: Option<u64>,
    pub command: u16,
    pub kind: u8,
    pub data: &'a [u8],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Foreign,
    Ignored,
    Ready,
    Confirmed { reference: u8 },
    Rejected,
    Aborted,
    Timeout,
}

#[derive(Clone, Copy)]
struct Pending {
    ticket: Ticket,
    phase: Phase,
    part: u8,
    floor: u64,
    issued_ns: u64,
}

struct Centre {
    owner: Binding,
    prefix: Vec<u8>,
}

/// Construct once per owner, without migration across owner changes.
#[derive(Default)]
pub struct Protocol {
    waiting: Option<Pending>,
    ready: Option<(Ticket, u64)>,
    centres: [Option<Centre>; 2],
    cursors: [Option<(Binding, u64)>; 2],
}

impl Protocol {
    pub fn phase(&self) -> Option<Phase> {
        self.waiting.map(|p| p.phase)
    }

    /// Require a fresh caller-provided boundary before each request. The
    /// previous corresponding event must already be behind this boundary.
    pub fn request<'a>(
        &'a mut self,
        core: &'a mut Backend,
        ticket: Ticket,
        floor: u64,
        now_ns: u64,
    ) -> Result<Request<'a>, Error> {
        if self.waiting.is_some() {
            return Err(Error::InProgress);
        }
        if let Some((expected, at)) = self.ready {
            if ticket != expected {
                return Err(Error::Stale);
            }
            if now_ns < at {
                return Err(Error::Protocol);
            }
        }
        core.check_sms_submission(ticket, now_ns)?;
        let owner = ticket.owner();
        let index = owner.slot as usize;
        if self.cursors[index].is_some_and(|(key, high)| owner == key && floor < high) {
            return Err(Error::Stale);
        }
        let (part, _) = core.sms_progress(ticket).ok_or(Error::Stale)?;
        let waiting = Pending {
            ticket,
            phase: Phase::Centre,
            part,
            floor,
            issued_ns: now_ns,
        };
        if self.centres[index]
            .as_ref()
            .is_some_and(|cache| cache.owner != owner)
        {
            self.centres[index] = None;
        }
        if let Some(cache) = &self.centres[index] {
            let part = core.take_sms_part(ticket, now_ns)?;
            self.ready = None;
            self.waiting = Some(Pending {
                phase: Phase::Submit,
                ..waiting
            });
            self.cursors[index] = Some((owner, floor));
            Ok(Request::Submit {
                owner,
                centre: &cache.prefix,
                part,
            })
        } else {
            if part != 1 {
                return Err(Error::Protocol);
            }
            self.waiting = Some(waiting);
            self.cursors[index] = Some((owner, floor));
            Ok(Request::Lookup { owner })
        }
    }

    /// A cursor read failed before a write. No part is outstanding here,
    /// even if a previous part of this message already succeeded.
    pub fn cursor_failed(&mut self, core: &mut Backend, ticket: Ticket) -> Result<Step, Error> {
        if self.waiting.is_some() {
            return Err(Error::InProgress);
        }
        if self.ready.is_some_and(|(expected, _)| ticket != expected) {
            return Err(Error::Stale);
        }
        core.abort_unissued(ticket)?;
        self.ready = None;
        Ok(Step::Aborted)
    }

    /// A failed or short write cannot establish that the modem rejected
    /// a part. The transaction remains fenced even when a new one is queued.
    pub fn write_failed(
        &mut self,
        core: &mut Backend,
        ticket: Ticket,
        now_ns: u64,
    ) -> Result<Step, Error> {
        let p = self
            .waiting
            .filter(|p| p.ticket == ticket)
            .ok_or(Error::Stale)?;
        self.abort(core, p, now_ns, Step::Aborted)
    }

    fn abort(
        &mut self,
        core: &mut Backend,
        p: Pending,
        now_ns: u64,
        reason: Step,
    ) -> Result<Step, Error> {
        if now_ns < p.issued_ns {
            return Err(Error::Protocol);
        }
        match p.phase {
            Phase::Centre => core.abort_unissued(p.ticket)?,
            Phase::Submit => {
                let failed = core.finish_sms_part(p.ticket, p.part, Outcome::Unknown, now_ns);
                match failed {
                    Err(Error::Timeout) => (),
                    // Generation withdrawal already fenced the ticket.
                    Err(Error::Stale) if core.unresolved() == Some(p.ticket) => (),
                    Err(e) => return Err(e),
                    Ok(_) => return Err(Error::Protocol),
                }
            }
        }
        self.waiting = None;
        Ok(reason)
    }

    /// Check independently of the arrival of any further modem events.
    pub fn expire(&mut self, core: &mut Backend, now_ns: u64) -> Result<Step, Error> {
        if let Some((ticket, at)) = self.ready {
            if now_ns < at {
                return Err(Error::Protocol);
            }
            let reason = match core.check_sms_submission(ticket, now_ns) {
                Ok(()) => return Ok(Step::Ignored),
                Err(Error::Timeout) => Step::Timeout,
                Err(Error::WrongState | Error::Stale) => Step::Aborted,
                Err(e) => return Err(e),
            };
            self.cursor_failed(core, ticket)?;
            return Ok(reason);
        }
        let Some(p) = self.waiting else {
            return Ok(Step::Ignored);
        };
        if now_ns < p.issued_ns {
            return Err(Error::Protocol);
        }
        match core.check_sms_submission(p.ticket, now_ns) {
            Ok(()) => Ok(Step::Ignored),
            Err(Error::Timeout) => self.abort(core, p, now_ns, Step::Timeout),
            Err(Error::WrongState | Error::Stale) => self.abort(core, p, now_ns, Step::Aborted),
            Err(e) => Err(e),
        }
    }

    fn reject(&mut self, core: &mut Backend, p: Pending, now_ns: u64) -> Result<Step, Error> {
        match p.phase {
            Phase::Centre => core.abort_unissued(p.ticket)?,
            Phase::Submit => {
                match core.finish_sms_part(p.ticket, p.part, Outcome::Rejected, now_ns) {
                    Err(Error::Rejected) => (),
                    Err(e) => return Err(e),
                    Ok(_) => return Err(Error::Protocol),
                }
            }
        }
        self.waiting = None;
        Ok(Step::Rejected)
    }

    pub fn observe(
        &mut self,
        core: &mut Backend,
        event: Event<'_>,
        now_ns: u64,
    ) -> Result<Step, Error> {
        let Event {
            slot,
            sequence,
            command,
            kind,
            data,
        } = event;
        let generic = command == 0x8001 && data.len() >= 5 && data[0] == 4;
        if !generic && !matches!(command, 0x040a | 0x0401) {
            return Ok(Step::Foreign);
        }
        let Some(p) = self.waiting else {
            return Ok(Step::Ignored);
        };
        let owner = p.ticket.owner();
        let Some(seq) = sequence.filter(|s| *s > p.floor && slot == owner.slot) else {
            return Ok(Step::Ignored);
        };
        let result = self.expire(core, now_ns)?;
        if result != Step::Ignored {
            return Ok(result);
        }
        self.cursors[slot as usize] = Some((owner, seq));
        // The owning reader never rolls its lane cursor backward.
        self.waiting.as_mut().ok_or(Error::Stale)?.floor = seq;
        if generic {
            if data[1] == p.phase.request() && u16::from_le_bytes([data[3], data[4]]) != 0x8000 {
                return self.reject(core, p, now_ns);
            }
            return Ok(Step::Ignored);
        }
        match (p.phase, command, kind) {
            (Phase::Centre, 0x040a, 2) => {
                if data.len() < 12 || !(1..=11).contains(&data[0]) {
                    return self.reject(core, p, now_ns);
                }
                self.centres[slot as usize] = Some(Centre {
                    owner,
                    prefix: data[..=data[0] as usize].to_vec(),
                });
                self.waiting = None;
                self.ready = Some((p.ticket, now_ns));
                Ok(Step::Ready)
            }
            (Phase::Submit, 0x0401, 3) if data.len() >= 4 => {
                if data[1] != 0 || data[2] != 0 {
                    return self.reject(core, p, now_ns);
                }
                let final_part =
                    core.finish_sms_part(p.ticket, p.part, Outcome::Confirmed, now_ns)?;
                self.waiting = None;
                Ok(if final_part {
                    core.set_sms_reference(p.ticket, data[3])?;
                    Step::Confirmed { reference: data[3] }
                } else {
                    self.ready = Some((p.ticket, now_ns));
                    Step::Ready
                })
            }
            _ => Ok(Step::Ignored),
        }
    }
}
