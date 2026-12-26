//! Management changes are one-shot. Only inventory reads can be repeated.
use crate::roster::Phase;
use a22x_telephony::{
    backend::{Id, Outcome},
    subscription::Binding,
    Error,
};

const MS: u64 = 1_000_000;
pub(super) const ANNOUNCE: u64 = 700 * MS;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Manage {
    DropWaiting,
    ReleaseAndAccept,
    Release(u8),
    HoldAndAccept,
}

impl Manage {
    /// IPC_SS_MANAGE_CALL SET body. The caller chooses the port from binding.
    pub fn body(self) -> [u8; 85] {
        let mut bytes = [0; 85];
        bytes[0] = match self {
            Self::DropWaiting => 1,
            Self::ReleaseAndAccept => 2,
            Self::Release(_) => 3,
            Self::HoldAndAccept => 4,
        };
        bytes[1] = if let Self::Release(n) = self { n } else { 0xff };
        bytes
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Target {
    pub id: Id,
    pub phase: Phase,
    pub ident: Option<u8>,
}

/// Ordered IDs for reads and a stronger ID + state + modem ID witness for releases.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Live(pub [Option<Target>; 2]);

impl Live {
    pub fn first(self) -> Option<Target> {
        self.0[0]
    }

    pub fn lone(self) -> Option<Target> {
        self.first().filter(|_| self.0[1].is_none())
    }

    fn ids(self) -> [Option<Id>; 2] {
        self.0.map(|t| t.map(|c| c.id))
    }

    fn overlaps(self, other: Self) -> bool {
        self.ids()
            .into_iter()
            .flatten()
            .any(|id| other.ids().contains(&Some(id)))
    }

    pub fn get(self, phase: Phase) -> Option<Target> {
        self.0.into_iter().flatten().find(|t| t.phase == phase)
    }

    pub fn can_hold(self) -> bool {
        use Phase::*;
        matches!(self.lone().map(|t| t.phase), Some(Active | Held))
            || self.get(Active).is_some() && self.get(Held).is_some()
    }

    fn admits(self, op: Manage, local_audio_ready: bool) -> bool {
        use Phase::*;
        let pair =
            self.get(Active).is_some() && (self.get(Held).is_some() || self.get(Waiting).is_some());
        match op {
            Manage::DropWaiting => pair && self.get(Waiting).is_some(),
            Manage::ReleaseAndAccept => pair && local_audio_ready,
            Manage::Release(ident) => {
                pair && ident != 255 && self.0.into_iter().flatten().any(|t| t.ident == Some(ident))
            }
            Manage::HoldAndAccept => {
                (pair || self.can_hold())
                    && (local_audio_ready || self.lone().is_some_and(|t| t.phase == Active))
            }
        }
    }
}

impl super::State {
    /// A hold toggle may resume the other leg. Evaluate the live route as
    /// Manager::begin does, leaving the structural can_hold query intact.
    pub fn can_change_hold(&self, id: Id, local_audio_ready: bool, tone_on: bool) -> bool {
        !tone_on
            && self.leg(id).is_some()
            && self.can_hold()
            && self.live().admits(Manage::HoldAndAccept, local_audio_ready)
    }
}

#[derive(Clone, Copy)]
struct Operation {
    before: Live,
    operation: Manage,
    serial: u64,
    handoff: Option<Outcome>,
    floor: Option<u64>,
    probe: Option<u64>,
    expires: Option<u64>,
}

#[derive(Clone, Copy)]
struct Query {
    before: Live,
    token: u64,
    serial: Option<u64>,
    expires: u64,
    retry: bool,
    delayed: bool,
}

// HangupAll drops Waiting or Held first. Only the *other* physical leg
// may receive a direct Hangup, within the original operation's deadline.
#[derive(Clone, Copy)]
struct Closing {
    survivor: Target,
    serial: u64,
    // None keeps only the outstanding inventory visible. It grants no write.
    expires: Option<u64>,
}

#[derive(Default)]
pub(super) struct Manager {
    action: Option<Operation>,
    query: Option<Query>,
    recheck: bool,
    closing: Option<Closing>,
    next_token: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Read {
    pub binding: Binding,
    pub token: u64,
    pub serial: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    pub binding: Binding,
    pub serial: u64,
    pub operation: Manage,
}

impl Manager {
    pub fn reset(&mut self) {
        *self = Self {
            next_token: self.next_token,
            ..Self::default()
        };
    }

    pub fn switching(&self) -> bool {
        self.action.is_some()
    }

    // Keep an expired action fenced until a change or an exact refusal.
    // Its timer is spent even if the operation is still uncertain.
    pub fn expired_change(&self) -> Option<u64> {
        self.action
            .filter(|a| a.expires.is_none())
            .map(|a| a.serial)
    }

    pub fn read_deadline(&self, read: &Read, live: Live) -> Option<u64> {
        self.query
            .filter(|q| {
                !q.delayed
                    && q.token == read.token
                    && q.serial == read.serial
                    && q.before.ids() == live.ids()
            })
            .map(|q| q.expires)
    }
    pub fn closing(&self) -> bool {
        self.closing.is_some()
    }
    pub fn busy(&self) -> bool {
        self.switching() || self.closing() || self.query.is_some()
    }

    pub fn deadline(&self) -> Option<u64> {
        [
            self.query.map(|q| q.expires),
            self.closing.and_then(|c| c.expires),
            self.action.and_then(|a| a.probe),
            self.action.and_then(|a| a.expires),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub fn begin(
        &mut self,
        live: Live,
        change: &Change,
        now: u64,
        gate: super::Gate,
        all: bool,
    ) -> Result<(), Error> {
        if self.busy() || gate.tone_on {
            return Err(Error::InProgress);
        }
        if !live.admits(change.operation, gate.local_audio_ready)
            || all && live.0.into_iter().flatten().any(|t| t.ident.is_none())
        {
            return Err(Error::WrongState);
        }
        let expires = now.checked_add(3000 * MS).ok_or(Error::Protocol)?;
        let closing = if all {
            let survivor = live.get(Phase::Active).ok_or(Error::WrongState)?;
            match change.operation {
                Manage::DropWaiting => (),
                Manage::Release(id) if survivor.ident != Some(id) => (),
                _ => return Err(Error::WrongState),
            }
            Some(Closing {
                survivor,
                serial: change.serial,
                expires: Some(expires),
            })
        } else {
            None
        };
        self.action = Some(Operation {
            before: live,
            operation: change.operation,
            serial: change.serial,
            handoff: None,
            floor: gate.sec_floor,
            probe: Some(now + 800 * MS),
            expires: Some(expires),
        });
        self.closing = closing;
        Ok(())
    }

    pub fn check_change(
        &self,
        live: Live,
        change: &Change,
        now: u64,
        gate: super::Gate,
    ) -> Result<(), Error> {
        let a = self.action.ok_or(Error::Stale)?;
        if a.handoff.is_some()
            || a.serial != change.serial
            || a.operation != change.operation
            || a.before != live
        {
            return Err(Error::Stale);
        }
        if a.expires.is_none_or(|expires| now >= expires) {
            return Err(Error::Timeout);
        }
        if gate.tone_on {
            return Err(Error::InProgress);
        }
        if !live.admits(change.operation, gate.local_audio_ready) {
            return Err(Error::WrongState);
        }
        Ok(())
    }

    pub fn ask(&mut self, binding: Binding, live: Live, now: u64, retry: bool) -> Option<Read> {
        if self.query.is_some() || live.first().is_none() {
            return None;
        }
        self.next_token = self.next_token.checked_add(1)?;
        let serial = self
            .action
            .map(|a| a.serial)
            .or_else(|| self.closing.map(|c| c.serial));
        self.query = Some(Query {
            before: live,
            token: self.next_token,
            serial,
            expires: now.saturating_add(a22x_telephony::backend::CS_LIST_NS),
            retry,
            delayed: false,
        });
        Some(Read {
            binding,
            token: self.next_token,
            serial,
        })
    }

    pub fn incoming(&mut self) {
        if self.query.is_some() {
            self.recheck = true;
        }
    }

    pub fn read_failed(&mut self, token: u64, now: u64) -> Result<(), Error> {
        let q = self
            .query
            .as_mut()
            .filter(|q| !q.delayed && q.token == token)
            .ok_or(Error::Stale)?;
        if q.retry {
            q.delayed = true;
            q.expires = now.saturating_add(400 * MS);
        } else {
            self.query = None;
            self.closing = None;
            self.recheck = false;
        }
        Ok(())
    }

    pub fn tick(&mut self, binding: Binding, live: Live, now: u64) -> Option<Read> {
        let mut ask = false;
        let mut retry = true;
        if let Some(c) = self.closing.filter(|c| c.expires.is_some_and(|t| now >= t)) {
            // A release indication can retire the action before its probe
            // completes. The matching read still owns its own timeout.
            self.closing = self
                .query
                .filter(|q| q.serial == Some(c.serial))
                .map(|_| Closing { expires: None, ..c });
        }
        if let Some(q) = self.query.filter(|q| now >= q.expires) {
            self.query = None;
            self.recheck = false;
            if q.retry && (live.ids() == q.before.ids() || (!q.delayed && live.overlaps(q.before)))
            {
                ask = true;
                retry = false;
            } else {
                self.closing = None;
            }
        }
        if let Some(a) = self.action.as_mut() {
            if a.expires.is_some_and(|t| now >= t) {
                // A missing verdict never authorizes a second swap. Leave the
                // action fenced until a state change or a definite refusal.
                a.expires = None;
                a.probe = None;
                self.closing = None;
                ask = true;
            } else if a.probe.is_some_and(|t| now >= t) {
                a.probe = None;
                ask = true;
            }
        }
        if ask {
            self.ask(binding, live, now, retry)
        } else {
            None
        }
    }

    pub fn unanswered(&self) -> Option<u64> {
        self.action
            .filter(|a| a.handoff.is_none())
            .map(|a| a.serial)
    }

    pub fn expired(&mut self, now: u64) -> Option<u64> {
        let a = self
            .action
            .as_mut()
            .filter(|a| a.handoff.is_none() && a.expires.is_some_and(|t| now >= t))?;
        a.handoff = Some(Outcome::Unknown);
        Some(a.serial)
    }

    /// The caller receives a single reply, even if a timeout is followed
    /// by an independently correlated terminal handoff result.
    pub fn handoff(&mut self, serial: u64, outcome: Outcome) -> Result<bool, Error> {
        let a = self
            .action
            .as_mut()
            .filter(|a| a.serial == serial)
            .ok_or(Error::Stale)?;
        if a.handoff
            .is_some_and(|prior| prior != Outcome::Unknown || outcome == Outcome::Unknown)
        {
            return Err(Error::Stale);
        }
        let first = a.handoff.replace(outcome).is_none();
        if outcome != Outcome::Confirmed {
            // Reconciliation can still resolve the first action. It cannot
            // grant a second write after the original request failed.
            self.closing = None;
        }
        if outcome == Outcome::Rejected {
            self.action = None;
        }
        Ok(first)
    }

    pub fn verdict(&mut self, sec_seq: Option<u64>, refused: bool) -> Result<(), Error> {
        let a = self.action.as_mut().ok_or(Error::Stale)?;
        if let Some(seq) = sec_seq {
            if !a.floor.is_some_and(|floor| seq > floor) {
                return Err(Error::Stale);
            }
            a.floor = Some(seq);
        }
        if refused {
            self.action = None;
            self.closing = None;
        }
        Ok(())
    }

    /// A reply crossing a release can only trigger a fresh inventory read.
    pub fn solicited(&mut self, live: Live) -> Result<bool, Error> {
        let Some(q) = self.query.filter(|q| !q.delayed) else {
            return Ok(false);
        };
        if q.before.ids() != live.ids() {
            self.query = None;
            self.recheck = false;
            return Err(Error::Stale);
        }
        Ok(true)
    }

    pub fn applied(&mut self, now: u64) -> bool {
        if let (Some(q), Some(c)) = (self.query.take(), self.closing) {
            // Incoming rows are applied before scheduled ticks. A late
            // inventory can still describe a real call, but cannot be the
            // confirmation for a second release.
            if now >= q.expires || q.serial != Some(c.serial) {
                self.closing = None;
            }
        }
        std::mem::take(&mut self.recheck)
    }

    /// The caller must take a *new* ticket for the confirmed survivor.
    pub fn changed(&mut self, live: Live, from_list: bool, now: u64) -> Option<(Id, u64)> {
        if live.first().is_none() {
            self.reset();
            return None;
        }
        if self.query.is_some_and(|q| !q.before.overlaps(live)) {
            self.query = None;
            self.recheck = false;
        }
        if self
            .closing
            .is_some_and(|c| c.expires.is_none_or(|t| now >= t))
        {
            self.closing = None;
        }
        if let Some(action) = self.action.filter(|a| {
            a.before.0.map(|t| t.map(|t| (t.id, t.phase)))
                != live.0.map(|t| t.map(|t| (t.id, t.phase)))
        }) {
            self.action = None;
            if action.handoff != Some(Outcome::Confirmed) {
                self.closing = None;
            }
        }
        if from_list && self.action.is_none() {
            let c = self.closing.take()?;
            let survivor = live.lone()?;
            if c.survivor.id == survivor.id && c.survivor.ident == survivor.ident {
                return Some((survivor.id, c.serial));
            }
        }
        None
    }
}

impl super::State {
    /// Live CS counterpart for an addressed waiting-call answer. This is a
    /// read-only UI hint. The normal management checks still run on submit.
    pub fn waiting_peer(&self, owner: Binding, waiting: Id, gate: super::Gate) -> Option<Id> {
        let live = self.live();
        if self.binding != Some(owner)
            || !self.multi
            || self.manager.busy()
            || self.flight.is_some()
            || !gate.available()
            || gate.tone_on
            || live.get(Phase::Waiting)?.id != waiting
            || !live.admits(Manage::HoldAndAccept, gate.local_audio_ready)
        {
            return None;
        }
        Some(live.get(Phase::Active)?.id)
    }
}
