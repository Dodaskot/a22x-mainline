//! In-memory Authority1 projection. No transport, path handling or authorization.
//! The caller owns authentication, D-Bus types and current physical evidence.
//! Public serials are never accepted as backend generations.
#![forbid(unsafe_code)]

use a22x_telephony::{
    subscription::{Binding, Line, Slot},
    Error,
};
use std::cell::Cell;
use std::collections::BTreeMap;

/// Inputs from the owner, for both lines in one observation.
#[derive(Clone, Copy, Default)]
pub struct Availability {
    pub owns_name: bool,
    pub present: bool,
    pub blocked: bool,
    pub per_sim: bool,
}

#[derive(Clone, Copy)]
pub struct Observation {
    pub line: Line,
    /// Re-read independently of the object properties.
    pub witness: Option<Binding>,
    pub exported: bool,
    pub sim_matches: bool,
    pub sim_active: bool,
    pub unlock: u32,
}

impl Observation {
    pub fn visible_token(&self, slot: Slot, state: Availability) -> Option<Binding> {
        let owner = self.line.owner;
        (state.owns_name
            && state.present
            && !state.blocked
            && state.per_sim
            && (slot == Slot::One || self.exported)
            && self.sim_matches
            && self.sim_active
            && matches!(self.unlock, 1 | 3 | 5)
            && owner.slot == slot
            && owner.generation != 0
            && self.line.state.unlocked()
            && self.witness == Some(owner))
        .then_some(owner)
    }
}

#[derive(Clone, Copy, Default)]
pub struct Activity {
    pub legacy_send: bool,
    pub legacy_sms: bool,
    /// Set only for a USSD dialogue in state 2 or 3.
    pub dialogue: Option<Binding>,
    pub uncertain: [bool; 2],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Call,
    Sms,
}

/// An opaque, stable object handle supplied by the owner.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ChildId(pub u64);

#[derive(Clone, Copy)]
struct Child {
    owner: Binding,
    serial: u64,
    kind: Kind,
    pending: bool,
}

#[derive(Clone, Copy, Default)]
struct Epoch {
    serial: u64,
    greatest: u64,
    token: Option<Binding>,
}

impl Epoch {
    fn visible(self) -> u64 {
        self.token.map_or(0, |_| self.serial)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    Modem(Slot),
    Child(ChildId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Method {
    CreateCall,
    Create,
    Start,
    Accept,
    Hangup,
    Send,
    Initiate,
    Respond,
    Cancel,
}

#[derive(Clone, Copy)]
pub struct Request {
    pub slot: Slot,
    pub serial: u64,
    pub target: Target,
    pub method: Method,
}

#[derive(Default)]
pub struct Authority {
    epochs: [Epoch; 2],
    initialized: bool,
    children: BTreeMap<ChildId, Child>,
    guard: Cell<Option<Binding>>,
}

impl Authority {
    /// Returns true only for a visible serial change after initial publication.
    /// Older evidence hides the line. It cannot reinstall a retired generation.
    pub fn refresh(&mut self, state: Availability, lines: [Observation; 2]) -> Result<bool, Error> {
        let before = self.epochs.map(Epoch::visible);
        let mut next = self.epochs;
        for slot in Slot::ALL {
            let i = slot as usize;
            let epoch = &mut next[i];
            let line = lines[i];
            if line.line.owner.slot == slot {
                epoch.greatest = epoch.greatest.max(line.line.owner.generation);
            }
            let token = line
                .visible_token(slot, state)
                .filter(|binding| binding.generation == epoch.greatest);
            if token.is_some() && token != epoch.token {
                epoch.serial = epoch.serial.checked_add(1).ok_or(Error::TooMany)?;
            }
            epoch.token = token;
        }
        let changed = self.initialized && state.owns_name && before != next.map(Epoch::visible);
        self.epochs = next;
        self.initialized = true;
        Ok(changed)
    }

    /// Revoke the public serial even if the next observation has identical properties.
    pub fn withdraw(&mut self, slot: Slot, owns_name: bool) -> bool {
        self.epochs[slot as usize].token.take().is_some() && owns_name
    }

    /// Register once after refresh. A child created without an established
    /// token stays unbound until explicitly removed, even on a later refresh.
    pub fn bind(&mut self, id: ChildId, owner: Binding, kind: Kind) -> Result<(), Error> {
        if self.children.contains_key(&id) {
            return Err(Error::WrongState);
        }
        let epoch = self.epochs[owner.slot as usize];
        let serial = if epoch.token == Some(owner) {
            epoch.serial
        } else {
            0
        };
        self.children.insert(
            id,
            Child {
                owner,
                serial,
                kind,
                pending: false,
            },
        );
        Ok(())
    }

    /// The caller computes pending from a submitted/sending SMS or a live call attempt.
    pub fn pending(&mut self, id: ChildId, owner: Binding, value: bool) -> Result<(), Error> {
        let child = self.children.get_mut(&id).ok_or(Error::NotFound)?;
        let epoch = self.epochs[owner.slot as usize];
        if child.owner != owner || child.serial != epoch.visible() || epoch.token != Some(owner) {
            return Err(Error::Stale);
        }
        child.pending = value;
        Ok(())
    }

    /// Delete when the underlying object is removed, independently of visibility.
    pub fn remove(&mut self, id: ChildId) {
        self.children.remove(&id);
    }

    /// Refresh both lines atomically. The returned borrow cannot outlive a
    /// subsequent refresh, object change or withdrawal.
    pub fn snapshot(
        &mut self,
        state: Availability,
        lines: [Observation; 2],
        activity: Activity,
    ) -> Result<Snapshot<'_>, Error> {
        let changed = self.refresh(state, lines)?;
        let mut flags = [0; 2];
        for slot in Slot::ALL {
            let i = slot as usize;
            if let Some(token) = self.epochs[i].token {
                flags[i] = 0x45;
                if !activity.legacy_send && !activity.legacy_sms {
                    flags[i] |= 2;
                }
                if activity.dialogue == Some(token) {
                    flags[i] |= 8;
                }
                if activity.uncertain[i] {
                    flags[i] |= 32;
                }
            }
        }
        for child in self.children.values() {
            if child.kind == Kind::Sms && child.pending && self.current(child) {
                flags[child.owner.slot as usize] |= 16;
            }
        }
        Ok(Snapshot {
            authority: self,
            flags,
            changed,
        })
    }

    fn current(&self, child: &Child) -> bool {
        let epoch = self.epochs[child.owner.slot as usize];
        epoch.token == Some(child.owner) && epoch.serial == child.serial
    }
}

pub struct Snapshot<'a> {
    authority: &'a Authority,
    flags: [u32; 2],
    pub changed: bool,
}

struct Reset<'a>(&'a Cell<Option<Binding>>);

impl Drop for Reset<'_> {
    fn drop(&mut self) {
        self.0.set(None);
    }
}

impl Snapshot<'_> {
    pub fn line(&self, slot: Slot) -> Option<(u64, u32)> {
        let i = slot as usize;
        let epoch = self.authority.epochs[i];
        epoch.token.map(|_| (epoch.serial, self.flags[i]))
    }

    pub fn child(&self, id: ChildId) -> Option<(Slot, u64, bool)> {
        let child = self.authority.children.get(&id)?;
        self.authority
            .current(child)
            .then_some((child.owner.slot, child.serial, child.pending))
    }

    /// Preflight for an already authorized, decoded request. A fresh witness
    /// is required again before the callback receives the private binding.
    pub fn invoke<T>(
        &self,
        request: Request,
        fresh: impl FnOnce(Slot) -> Option<Binding>,
        dispatch: impl FnOnce(Binding) -> Result<T, Error>,
    ) -> Result<T, Error> {
        use Method::*;
        let Request {
            slot,
            serial,
            target,
            method,
        } = request;
        let auth = self.authority;
        let (current, flags) = self.line(slot).ok_or(Error::WrongState)?;
        if serial == 0 || current != serial {
            return Err(Error::WrongState);
        }
        match method {
            Start | Accept | Hangup | Send => {
                let Target::Child(id) = target else {
                    return Err(Error::NotFound);
                };
                let child = auth.children.get(&id).ok_or(Error::NotFound)?;
                if child.owner.slot != slot || !auth.current(child) {
                    return Err(Error::WrongState);
                }
                if (method == Send) != (child.kind == Kind::Sms) {
                    return Err(Error::InvalidArgs);
                }
            }
            _ if target != Target::Modem(slot) => return Err(Error::InvalidArgs),
            _ => {}
        }
        if matches!(method, Create | Send) && flags & 2 == 0 {
            return Err(Error::Unsupported);
        }
        if matches!(method, Respond | Cancel) && flags & 8 == 0 {
            return Err(Error::WrongState);
        }
        if auth.guard.get().is_some() {
            return Err(Error::InProgress);
        }
        let token = auth.epochs[slot as usize].token.ok_or(Error::WrongState)?;
        auth.guard.set(Some(token));
        let _reset = Reset(&auth.guard);
        if fresh(slot) != Some(token) {
            return Err(Error::WrongState);
        }
        dispatch(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_overflow_leaves_both_slots_unchanged() {
        let mut owner = Authority::default();
        owner.epochs[1].serial = u64::MAX;
        let state = Availability {
            owns_name: true,
            present: true,
            per_sim: true,
            blocked: false,
        };
        let data = Slot::ALL.map(|slot| {
            let owner = Binding {
                slot,
                generation: 1,
            };
            Observation {
                line: Line {
                    owner,
                    state: a22x_telephony::subscription::LineState::Home,
                },
                witness: Some(owner),
                exported: true,
                sim_matches: true,
                sim_active: true,
                unlock: 1,
            }
        });
        assert_eq!(owner.refresh(state, data), Err(Error::TooMany));
        assert_eq!(owner.epochs.map(Epoch::visible), [0, 0]);
        assert_eq!(owner.epochs[0].serial, 0);
    }
}
