//! A single observation of the nonterminal, public calls of one SIM.
//! Never look up a call by caller number or by a current SIM preference.
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Draft,
    PendingFallback,
    Ims,
    Cs(Option<u8>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CurrentCalls {
    pub binding: Binding,
    pub current: Option<Id>,
    legs: [Option<(Id, Kind)>; 2],
}

impl CurrentCalls {
    pub fn multiple(&self) -> bool {
        self.legs[1].is_some()
    }

    pub fn contains(&self, id: Id) -> bool {
        self.legs.iter().flatten().any(|(key, _)| *key == id)
    }

    pub fn is_ims_call(&self, id: Id) -> bool {
        self.legs.contains(&Some((id, Kind::Ims)))
    }

    /// Only started CS objects in creation order. An unissued fallback is
    /// still reserved but cannot be released as a real modem leg.
    pub fn cs_live(&self) -> impl Iterator<Item = Id> + '_ {
        self.legs
            .iter()
            .flatten()
            .filter_map(|(id, kind)| matches!(kind, Kind::Cs(_)).then_some(*id))
    }

    pub fn by_modem_id(&self, ident: u8) -> Option<Id> {
        self.legs
            .iter()
            .flatten()
            .find_map(|(id, kind)| (*kind == Kind::Cs(Some(ident))).then_some(*id))
    }
}

impl Service {
    /// Includes ended objects still visible for an idempotent Hangup or
    /// Delete. A new generation or a hidden IMS leg is never an authority.
    pub fn voice_lane(&self, b: &Backend, id: Id) -> Result<Binding, Error> {
        let owner = b.object(id)?.owner;
        if !self.visible(b, owner, id) {
            return Err(Error::NotFound);
        }
        if !b.speaks(owner) {
            return Err(Error::WrongState);
        }
        Ok(owner)
    }

    pub fn current_calls(&self, b: &Backend, owner: Binding) -> Result<CurrentCalls, Error> {
        self.lane(owner)?;
        if b.line(owner.slot).owner != owner {
            return Err(Error::Stale);
        }
        let dialog = self.dialog.as_ref().filter(|d| d.owner == owner);
        let mut calls = CurrentCalls {
            binding: owner,
            current: None,
            legs: [None; 2],
        };
        let mut slots = calls.legs.iter_mut();
        for object in b.objects() {
            let Object::Call(phase, _) = object.state else {
                continue;
            };
            let id = object.id;
            if phase == Phase::Ended || object.owner != owner || !self.visible(b, owner, id) {
                continue;
            }
            let kind = if dialog
                .is_some_and(|d| d.volte_path == Some(id) || d.leg(id).is_some() || d.placed(id))
            {
                Kind::Ims
            } else if phase == Phase::Draft {
                Kind::Draft
            } else if self
                .candidate
                .is_some_and(|c| c.binding == owner && c.id == id)
                || self.flight.is_some_and(|p| {
                    matches!(p.token.operation,
                    Operation::Fallback(c) if c.binding == owner && c.id == id)
                })
            {
                Kind::PendingFallback
            } else {
                Kind::Cs(self.cs.modem_id(owner, id))
            };
            *slots.next().ok_or(Error::Protocol)? = Some((id, kind));
            calls.current.get_or_insert(id);
        }
        // D18 prefers Active, then Waiting, then Held in a group. If none
        // of those phases is present, preserve the first visible object.
        if let Some(id) = dialog.filter(|d| d.grouped()).and_then(|d| d.path(b)) {
            if !calls.is_ims_call(id) {
                return Err(Error::Stale);
            }
            calls.current = Some(id);
        }
        Ok(calls)
    }
}
