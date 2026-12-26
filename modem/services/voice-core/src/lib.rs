//! Single-owner circuit-switched voice. Borrow the shared native backend for
//! each operation. No transport, I/O, threads, clock reads, retries of writes
//! or access to a default slot. All times are CLOCK_BOOTTIME nanoseconds.
#![forbid(unsafe_code)]
mod actions;
mod events;
mod manage;
pub mod roster;
pub mod wire;

use a22x_telephony::{
    backend::{
        Action, Backend, CallState as Phase, CsIncoming, Direction, Id, Outcome,
        State as ObjectState, Ticket,
    },
    subscription::{Binding, Slot},
    Error,
};
pub use manage::{Change, Manage, Read};
use manage::{Live, Manager, Target};
use wire::Frame;

/// Supplied afresh by the owner before admission. Default denies physical
/// operations. The backend independently checks the current line generation.
#[derive(Clone, Copy, Default, Debug)]
pub struct Gate {
    pub owns_bus_name: bool,
    pub present: bool,
    pub blocked: bool,
    pub ims_owns_voice: bool,
    pub local_audio_ready: bool,
    pub tone_on: bool,
    /// Snapshot floor for the independent SEC 8001/2 management verdicts.
    pub sec_floor: Option<u64>,
    /// Flight mode has switched the radio off. A call for help ends it, so
    /// its draft does not need a network yet.
    pub flight: bool,
    /// The line had a network a moment ago and gets the next one now. A new
    /// call has its draft already, and its Start waits for that network.
    pub moving: bool,
    /// No card has a network, none is about to get one, and the radio is on.
    /// A call for help goes out all the same: the modem may use the cells of any network for it.
    pub limited: bool,
}

impl Gate {
    fn available(self) -> bool {
        self.owns_bus_name && self.present && !self.blocked && !self.ims_owns_voice
    }
}

/// For direct methods prefer Start/Answer/Hangup so the check precedes
/// Backend::begin. Submit accepts an existing, still-unissued native ticket.
#[derive(Clone, Copy)]
pub enum Request<'a> {
    Create(&'a str),
    Submit(Ticket),
    Start(Id),
    Answer(Id),
    Hangup(Id),
    Delete(Id),
    SetHeld(Id, bool),
    HoldAndAccept,
    HangupAndAccept,
    HangupAll,
    CallWaitingQuery,
}

/// A unique decision for one operation. Read is a read-only inventory probe.
/// The transport persists the ticket before submission and never replays it.
#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub enum Intent {
    Created(Id),
    Noop,
    Submit {
        binding: Binding,
        serial: u64,
        ticket: Ticket,
    },
    Manage(Change),
    Read(Read),
}

pub enum Event<'a> {
    /// Confirmed indicates one completed handoff. Answer also requires
    /// independently observed media activation for this exact call object.
    Receipt {
        ticket: Ticket,
        outcome: Outcome,
    },
    Frame(Frame<'a>),
    /// Correlated handoff or refusal of a management command.
    Management {
        serial: u64,
        outcome: Outcome,
    },
    /// Parsed IPC 8001/2 (0c0703) on the same binding's SEC stream.
    SecVerdict {
        sequence: u64,
        code: u16,
    },
    ReadFailed {
        token: u64,
    },
    Tick,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    pub binding: Binding,
    pub serial: u64,
    pub result: Result<(), Error>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transition {
    pub id: Id,
    pub before: Option<Phase>,
    pub after: Phase,
}

/// One complete CALL_LIST snapshot, immediately before management consumes
/// the changed roster. An empty set also requests audio reconciliation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CsAudio {
    pub binding: Binding,
    pub calls: [Option<(Id, Phase)>; 2],
    pub switching: bool,
    pub closing: bool,
}

/// Ordered, observational callbacks. Only Update::intent may be handed to
/// a transport. In particular Changed never authorizes a second write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RosterEvent {
    Audio(CsAudio),
    Changed {
        binding: Binding,
        switching: bool,
        closing: bool,
    },
}

#[derive(Default, Debug, PartialEq, Eq)]
#[must_use]
pub struct Update {
    pub intent: Option<Intent>,
    pub reply: Option<Reply>,
    /// Emit CallAdded once for these incoming objects. Backend::drain still
    /// drives property/object changes, including the late caller ID.
    pub announce: [Option<Id>; 2],
    pub transitions: [Option<Transition>; 2],
    pub tone_refused: bool,
    /// Validated and applied, including a table with no state transitions.
    pub roster_applied: bool,
}

impl Update {
    fn announce(&mut self, id: Id) {
        if let Some(slot) = self.announce.iter_mut().find(|p| p.is_none()) {
            *slot = Some(id);
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Cursor {
    generation: u64,
    sequence: u64,
    retired: bool,
}

#[derive(Clone, Copy, Default)]
struct Registration {
    generation: u64,
    cs: bool,
    ims: bool,
}

#[derive(Clone, Copy)]
struct Attempt {
    action: Action,
    deadline: u64,
}

#[derive(Clone, Copy)]
struct Leg {
    id: Id,
    direction: Direction,
    phase: Phase,
    ident: Option<u8>,
    announce: Option<u64>,
    attempt: Option<Attempt>,
    origin: Option<CsIncoming>,
    ringing: Option<Ringing>,
}

#[derive(Clone, Copy)]
struct Ringing {
    sequence: u64,
    observed_ns: u64,
}

impl Leg {
    fn target(self) -> Target {
        Target {
            id: self.id,
            phase: self.phase,
            ident: self.ident,
        }
    }
}

#[derive(Clone, Copy)]
struct Pending {
    ticket: Ticket,
    serial: u64,
    delete: bool,
    uncertain: bool,
    answered: bool,
    replied: bool,
}

/// One shared DSDS call resource with independent event cursors per SIM.
/// The backend owns all numbers and retained call objects.
#[derive(Default)]
pub struct State {
    multi: bool,
    gate: Gate,
    cursors: [Cursor; 2],
    services: [Registration; 2],
    binding: Option<Binding>,
    legs: [Option<Leg>; 2],
    manager: Manager,
    flight: Option<Pending>,
    serial: u64,
    now: u64,
}

impl State {
    pub fn new(multi: bool) -> Self {
        Self {
            multi,
            ..Self::default()
        }
    }

    pub fn set_gate(&mut self, gate: Gate) {
        self.gate = gate;
    }

    /// Refresh the voice domains before admission. On the secondary slot,
    /// packet registration alone is insufficient. A current IMS registration
    /// allows creation of an IMS-bound draft and never implies a CS route.
    pub fn registration(
        &mut self,
        binding: Binding,
        cs_registered: bool,
        ims_registered: bool,
    ) -> Result<(), Error> {
        let c = self.cursors[binding.slot as usize];
        let status = &mut self.services[binding.slot as usize];
        if binding.generation == 0
            || binding.generation < c.generation
            || binding.generation < status.generation
            || c.generation == binding.generation && c.retired
        {
            return Err(Error::Stale);
        }
        *status = Registration {
            generation: binding.generation,
            cs: cs_registered,
            ims: ims_registered,
        };
        Ok(())
    }

    fn route(&self, binding: Binding, number: &str, allow_ims: bool) -> bool {
        let status = self.services[binding.slot as usize];
        binding.slot == Slot::One
            || wire::emergency(number, true)
            || (status.generation == binding.generation && (status.cs || allow_ims && status.ims))
    }

    /// Set the first snapshot's sequence without replaying pre-existing events.
    pub fn seed(&mut self, binding: Binding, sequence: u64) -> Result<(), Error> {
        let c = &mut self.cursors[binding.slot as usize];
        if binding.generation == 0 || binding.generation <= c.generation {
            return Err(Error::Stale);
        }
        *c = Cursor {
            generation: binding.generation,
            sequence,
            retired: false,
        };
        Ok(())
    }

    pub fn active(&self) -> Option<(Binding, Id)> {
        Some((self.binding?, self.live().get(Phase::Active)?.id))
    }

    /// A modem call number is not an object ID or a caller number. Only an
    /// applied inventory can bind it to a live leg on this exact generation.
    pub fn modem_id(&self, owner: Binding, id: Id) -> Option<u8> {
        let leg = self.leg(id)?;
        (self.binding == Some(owner) && roster::is_live(leg.phase))
            .then_some(leg.ident)
            .flatten()
    }

    /// A completed timer can trigger one hold/audio refresh. It cannot
    /// authorize another operation on an unresolved pair of calls.
    pub fn expired_change(&self) -> Option<(Binding, u64)> {
        Some((self.binding?, self.manager.expired_change()?))
    }

    /// An owner may queue the read until the end of the current event batch.
    /// A new call on the same SIM must not inherit that old inventory probe.
    pub fn read_deadline(&self, read: &Read) -> Option<u64> {
        if self.binding != Some(read.binding) {
            return None;
        }
        self.manager.read_deadline(read, self.live())
    }

    pub fn check_read(&self, b: &Backend, now_ns: u64, read: &Read) -> Result<(), Error> {
        if now_ns < self.now {
            return Err(Error::Protocol);
        }
        let deadline = self.read_deadline(read).ok_or(Error::Stale)?;
        let current = b.objects().filter_map(|o| match o.state {
            ObjectState::Call(phase, _) if roster::is_live(phase) => Some((o.owner, o.id)),
            _ => None,
        });
        if b.line(read.binding.slot).owner != read.binding
            || !self
                .live()
                .0
                .into_iter()
                .flatten()
                .map(|t| (read.binding, t.id))
                .eq(current)
        {
            return Err(Error::Stale);
        }
        if now_ns >= deadline {
            return Err(Error::Timeout);
        }
        Ok(())
    }

    pub fn switching(&self) -> bool {
        self.manager.switching()
    }

    pub fn closing(&self) -> bool {
        self.manager.closing()
            || self
                .flight
                .is_some_and(|p| p.ticket.action() == Action::Hangup)
    }

    pub fn can_hold(&self) -> bool {
        self.multi
            && self.gate.available()
            && !self.manager.busy()
            && self.flight.is_none()
            && self.live().can_hold()
    }

    /// A one-shot action has already been attempted on this call. Retain
    /// that history for duplicate prevention even after a confirmed Active.
    pub fn pending(&self, id: Id) -> bool {
        self.leg(id).is_some_and(|l| l.attempt.is_some())
    }

    /// Read-only publication of an unfinished action for this exact call.
    /// A ticket includes uncertain delivery and Answer awaiting activation.
    /// Dialing and Alerting are still setting up even after Start was written.
    /// Management affects both live calls, including a HangupAll survivor.
    /// An inventory read alone has no side effect. A false result grants no
    /// permission to submit or repeat an action.
    pub fn action_pending(&self, id: Id) -> bool {
        self.flight.is_some_and(|p| p.ticket.object() == id)
            || self.leg(id).is_some_and(|leg| {
                self.manager.switching()
                    || self.manager.closing()
                    || matches!(leg.phase, Phase::Dialing | Phase::Alerting)
            })
    }

    pub fn uncertain(&self) -> Option<Ticket> {
        self.flight.filter(|p| p.uncertain).map(|p| p.ticket)
    }

    /// Earliest BOOTTIME and its owner. Only announcements and management
    /// use the current roster. A submitted operation owns its own ticket.
    pub fn deadline(&self) -> Option<(u64, Binding)> {
        let roster = self
            .legs
            .iter()
            .flatten()
            .filter_map(|l| l.announce)
            .chain(self.manager.deadline())
            .min()
            .zip(self.binding);
        self.flight
            .filter(|p| !p.uncertain)
            .map(|p| (p.ticket.deadline(), p.ticket.owner()))
            .into_iter()
            .chain(roster)
            .min_by_key(|&(at, _)| at)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.deadline().map(|(at, _)| at)
    }

    /// Revoke this exact generation. The owner must also call update_line on
    /// the backend. Its unresolved ticket survives withdrawal until the exact
    /// late receipt is reconciled. The same generation cannot be reopened.
    pub fn interrupt(&mut self, binding: Binding) -> Option<Reply> {
        let c = &mut self.cursors[binding.slot as usize];
        if c.generation <= binding.generation {
            c.generation = binding.generation;
            c.retired = true;
        }
        let status = &mut self.services[binding.slot as usize];
        if status.generation == binding.generation {
            *status = Registration::default();
        }
        if self.binding == Some(binding) {
            self.legs = [None; 2];
            self.binding = None;
            let pending = self.manager.unanswered();
            self.manager.reset();
            if let Some(serial) = pending {
                return Some(Reply {
                    binding,
                    serial,
                    result: Err(Error::Aborted),
                });
            }
        }
        let p = self
            .flight
            .as_mut()
            .filter(|p| p.ticket.owner() == binding)?;
        p.uncertain = true;
        if std::mem::replace(&mut p.replied, true) {
            return None;
        }
        Some(Reply {
            binding,
            serial: p.serial,
            result: Err(Error::Aborted),
        })
    }

    fn time(&mut self, now: u64) -> Result<(), Error> {
        if now < self.now {
            return Err(Error::Protocol);
        }
        self.now = now;
        Ok(())
    }

    fn check(&mut self, backend: &Backend, binding: Binding) -> Result<(), Error> {
        let c = &mut self.cursors[binding.slot as usize];
        if binding.generation == 0
            || backend.line(binding.slot).owner != binding
            || c.generation > binding.generation
            || c.generation == binding.generation && c.retired
        {
            return Err(Error::Stale);
        }
        if c.generation < binding.generation {
            *c = Cursor {
                generation: binding.generation,
                ..Cursor::default()
            };
        }
        Ok(())
    }

    fn leg(&self, id: Id) -> Option<&Leg> {
        self.legs.iter().flatten().find(|l| l.id == id)
    }

    fn leg_mut(&mut self, id: Id) -> Option<&mut Leg> {
        self.legs.iter_mut().flatten().find(|l| l.id == id)
    }

    fn live(&self) -> Live {
        let mut live = Live::default();
        for (i, l) in self
            .legs
            .iter()
            .flatten()
            .filter(|l| roster::is_live(l.phase))
            .enumerate()
        {
            live.0[i] = Some(l.target());
        }
        live
    }

    /// Take back a Start of which its owner has written nothing. The leg is
    /// an unattempted draft again. A receipt, a doubt or a reply forbids it.
    pub fn withdraw_start(&mut self, backend: &mut Backend, ticket: Ticket) -> Result<(), Error> {
        let ours = self.flight.is_some_and(|p| {
            p.ticket == ticket && !p.uncertain && !p.answered && !p.replied && !p.delete
        });
        if !ours || ticket.action() != Action::Start {
            return Err(Error::Stale);
        }
        backend.withdraw_start(ticket)?;
        self.flight = None;
        if let Some(leg) = self.leg_mut(ticket.object()) {
            leg.attempt = None;
        }
        Ok(())
    }

    /// Include objects created by either native frontend. A held or waiting
    /// object must belong to the same generation as the primary.
    fn sync(&mut self, backend: &Backend) -> Result<(), Error> {
        let mut legs = [None; 2];
        let mut owner = None;
        let mut n = 0;
        for o in backend.objects() {
            let ObjectState::Call(phase, _) = o.state else {
                continue;
            };
            if phase == Phase::Ended {
                continue;
            }
            if owner.is_some_and(|b| b != o.owner) || n == 2 {
                return Err(Error::InProgress);
            }
            owner = Some(o.owner);
            let mut leg = self.leg(o.id).copied().unwrap_or(Leg {
                id: o.id,
                direction: o.direction,
                phase,
                ident: None,
                announce: None,
                attempt: None,
                origin: None,
                ringing: None,
            });
            leg.phase = phase;
            legs[n] = Some(leg);
            n += 1;
        }
        if self.binding != owner || !legs.iter().flatten().any(|l| self.leg(l.id).is_some()) {
            self.manager.reset();
        }
        self.binding = owner;
        self.legs = legs;
        Ok(())
    }
}
