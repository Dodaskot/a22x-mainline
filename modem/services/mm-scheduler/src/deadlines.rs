//! One next alarm per engine and scope. The service keeps its own internal
//! queue. Deliver a token once and never spin on an unchanged past deadline.
use crate::{Binding, Error, Slot};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    Shared,
    Line(Binding),
}
impl From<Binding> for Scope {
    fn from(owner: Binding) -> Self {
        Self::Line(owner)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Engine {
    Source,
    Radio,
    Voice,
    Ussd,
    Sms,
    Inbox,
    Audio,
    Ims,
    CellBroadcast,
    Mms,
    Bearer,
    Network,
    Profile,
}

const COUNT: usize = Engine::Profile as usize + 1;
const SHARED: usize = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Alarm {
    pub epoch: u32,
    pub scope: Scope,
    pub engine: Engine,
    pub token: u64,
    pub boot_ns: u64,
    order: u64,
}

#[derive(Default)]
struct Line {
    generation: u64,
    live: bool,
    tokens: [u64; COUNT],
    retired_profile: u64,
}

#[derive(Default)]
pub(super) struct Queue {
    scopes: [Line; 3],
    // Only armed timers occupy space. No allocation or sorting on idle turns.
    alarms: Vec<Alarm>,
    order: u64,
}

impl Queue {
    fn scope(&self, scope: Scope) -> Result<usize, Error> {
        let Scope::Line(owner) = scope else {
            return Ok(SHARED);
        };
        let line = &self.scopes[owner.slot as usize];
        if !line.live || line.generation != owner.generation {
            return Err(Error::Stale);
        }
        Ok(owner.slot as usize)
    }

    pub fn bind(&mut self, owner: Binding) -> Result<(), Error> {
        let line = &mut self.scopes[owner.slot as usize];
        if owner.generation <= line.generation {
            return self.scope(owner.into()).map(|_| ());
        }
        self.alarms
            .retain(|a| !matches!(a.scope, Scope::Line(b) if b.slot == owner.slot));
        *line = Line {
            generation: owner.generation,
            live: true,
            ..Line::default()
        };
        Ok(())
    }

    pub fn interrupt(&mut self, owner: Binding) -> Result<(), Error> {
        let idx = self.scope(owner.into())?;
        self.scopes[idx].live = false;
        self.alarms.retain(|a| a.scope != Scope::Line(owner));
        Ok(())
    }

    pub fn schedule(
        &mut self,
        epoch: u32,
        scope: Scope,
        engine: Engine,
        token: u64,
        boot_ns: u64,
    ) -> Result<(), Error> {
        let idx = self.scope(scope)?;
        let last = self.scopes[idx].tokens[engine as usize];
        if token <= last {
            if token == last
                && self.alarms.iter().any(|a| {
                    a.scope == scope
                        && a.engine == engine
                        && a.token == token
                        && a.boot_ns == boot_ns
                })
            {
                return Ok(());
            }
            return Err(Error::Stale);
        }
        let order = self.order.checked_add(1).ok_or(Error::TooMany)?;
        self.order = order;
        self.scopes[idx].tokens[engine as usize] = token;
        self.alarms
            .retain(|a| a.scope != scope || a.engine != engine);
        let alarm = Alarm {
            epoch,
            scope,
            engine,
            token,
            boot_ns,
            order,
        };
        // Descending order puts the earliest timer at the cheap pop end.
        let index = self
            .alarms
            .partition_point(|a| (a.boot_ns, a.order) > (boot_ns, order));
        self.alarms.insert(index, alarm);
        Ok(())
    }

    pub fn cancel(&mut self, scope: Scope, engine: Engine, token: u64) -> Result<(), Error> {
        self.scope(scope)?;
        let i = self
            .alarms
            .iter()
            .position(|a| a.scope == scope && a.engine == engine && a.token == token)
            .ok_or(Error::Stale)?;
        self.alarms.remove(i);
        Ok(())
    }

    pub fn current(&self, alarm: &Alarm) -> bool {
        self.scope(alarm.scope).is_ok_and(|idx| {
            let line = &self.scopes[idx];
            line.tokens[alarm.engine as usize] == alarm.token
                && (alarm.engine != Engine::Profile || alarm.token > line.retired_profile)
        })
    }

    pub fn next(&self) -> Option<u64> {
        self.alarms.last().map(|a| a.boot_ns)
    }

    pub fn take(&mut self, boot_ns: u64) -> Vec<Alarm> {
        let mut due = Vec::new();
        while self.next().is_some_and(|at| at <= boot_ns) {
            if let Some(alarm) = self.alarms.pop() {
                due.push(alarm);
            }
        }
        due
    }

    pub fn binding(&self, slot: Slot) -> Option<Binding> {
        let line = &self.scopes[slot as usize];
        line.live.then_some(Binding {
            slot,
            generation: line.generation,
        })
    }
}

impl Queue {
    pub fn profile_deadline(
        &mut self,
        epoch: u32,
        owner: Binding,
        next: Option<u64>,
    ) -> Result<Option<u64>, Error> {
        let scope = Scope::Line(owner);
        let idx = self.scope(scope)?;
        // A refresh may withdraw a profile after turn() already handed
        // out its alarm. That alarm must fail a subsequent current() check.
        if next.is_none() {
            self.scopes[idx].retired_profile = self.scopes[idx].tokens[Engine::Profile as usize];
        }
        let current = self
            .alarms
            .iter()
            .find(|alarm| alarm.scope == scope && alarm.engine == Engine::Profile);
        if let Some(alarm) = current {
            if Some(alarm.boot_ns) == next {
                return Ok(Some(alarm.token));
            }
            if next.is_none() {
                self.cancel(scope, Engine::Profile, alarm.token)?;
                return Ok(None);
            }
        }
        let Some(at) = next else { return Ok(None) };
        let token = self.scopes[idx].tokens[Engine::Profile as usize]
            .checked_add(1)
            .ok_or(Error::TooMany)?;
        self.schedule(epoch, scope, Engine::Profile, token, at)?;
        Ok(Some(token))
    }
}
