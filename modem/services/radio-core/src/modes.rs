//! Per-generation MM modes. A preference or a registration report never
//! supplies evidence of the selected modem mode.
use crate::{Binding, Error, Slot};

pub mod n086;

/// MM (allowed, preferred). An unknown selection is published as (0, 0).
pub type Pair = (u32, u32);
const UNKNOWN: Pair = (0, 0);
const SUPPORTED: [Pair; 4] = [(2, 0), (6, 0), (14, 0), (30, 0)];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unavailable {
    /// n084 has no confirmed selection in its passive status schema.
    NoReadback,
    /// No secondary selector or verified n086 readback is available.
    ObserverOnly,
    /// An expired sample, resume, flight transition or source loss.
    Expired,
    /// A possibly applied change must be reconciled by the MM owner.
    Indeterminate,
    /// A readback outside the supported MM mode pairs.
    InvalidReport,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reading {
    /// Only a validated, independent CP readback for this exact generation.
    Confirmed(Pair),
    Unavailable(Unavailable),
}

/// Allocate once per published binding. Drop on withdrawal or owner loss.
/// This state neither submits nor authorizes a mode change.
pub struct Modes {
    owner: Binding,
    preference: Option<Pair>,
    revision: u64,
    reading: Reading,
    extension: n086::Cursor,
}

impl Modes {
    pub fn new(owner: Binding) -> Result<Self, Error> {
        if owner.generation == 0 {
            return Err(Error::InvalidArgs);
        }
        let missing = match owner.slot {
            Slot::One => Unavailable::NoReadback,
            Slot::Two => Unavailable::ObserverOnly,
        };
        Ok(Self {
            owner,
            preference: None,
            revision: 0,
            reading: Reading::Unavailable(missing),
            extension: n086::Cursor::default(),
        })
    }

    pub fn owner(&self) -> Binding {
        self.owner
    }

    /// The supported MM combinations do not assert availability of a writer.
    pub fn supported(&self) -> Vec<Pair> {
        match self.owner.slot {
            Slot::One => SUPPORTED.to_vec(),
            Slot::Two => Vec::new(),
        }
    }

    pub fn current(&self) -> Pair {
        match self.reading {
            Reading::Confirmed(pair) => pair,
            Reading::Unavailable(_) => UNKNOWN,
        }
    }

    pub fn unavailable(&self) -> Option<Unavailable> {
        match self.reading {
            Reading::Confirmed(_) => None,
            Reading::Unavailable(reason) => Some(reason),
        }
    }

    /// For the SIM1 legacy initial-profile prerequisite. Unknown, secondary
    /// and obsolete bindings cannot supply any allowed-mode bits.
    pub fn allowed_mask(&self, owner: Binding) -> u32 {
        if owner == self.owner && owner.slot == Slot::One {
            self.current().0
        } else {
            0
        }
    }

    pub fn preference(&self) -> Option<Pair> {
        self.preference
    }

    fn primary(&self, owner: Binding) -> Result<(), Error> {
        if self.owner != owner {
            Err(Error::Stale)
        } else if owner.slot != Slot::One {
            Err(Error::Unsupported)
        } else {
            Ok(())
        }
    }

    /// Save a UI preference in memory only. Do not update CurrentModes.
    pub fn set_preference(
        &mut self,
        owner: Binding,
        preference: Option<Pair>,
    ) -> Result<(), Error> {
        self.primary(owner)?;
        if preference.is_some_and(|pair| !SUPPORTED.contains(&pair)) {
            return Err(Error::Unsupported);
        }
        self.preference = preference;
        Ok(())
    }

    /// Revisions are nonzero and strictly increasing for the current owner.
    /// Return a CurrentModes delta even when an invalid observation revokes
    /// previously confirmed evidence. A stale report cannot roll it back.
    pub fn observe(
        &mut self,
        owner: Binding,
        revision: u64,
        reading: Reading,
    ) -> Result<Option<Pair>, Error> {
        self.primary(owner)?;
        if self.extension.enabled() && matches!(reading, Reading::Confirmed(_)) {
            // Once n086 is in use, a bare MM pair cannot replace a bound GET.
            return Err(Error::WrongState);
        }
        if revision <= self.revision {
            return Err(Error::Stale);
        }
        let before = self.current();
        if matches!(reading, Reading::Unavailable(_)) {
            let _ = self.invalidate_n086();
        }
        self.revision = revision;
        self.reading = match reading {
            Reading::Confirmed(pair) if !SUPPORTED.contains(&pair) => {
                Reading::Unavailable(Unavailable::InvalidReport)
            }
            Reading::Unavailable(Unavailable::ObserverOnly) => {
                Reading::Unavailable(Unavailable::InvalidReport)
            }
            other => other,
        };
        let current = self.current();
        Ok((current != before).then_some(current))
    }
}
