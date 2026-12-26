//! MM access technology is a current radio observation. Neither a supported
//! mode, a preferred mode, nor a signal-strength measurement is an input.
use crate::{
    modes::{Modes, Pair},
    Binding, Error, Slot,
};
use a22x_telephony::{
    passive::projection,
    registration::{CardKey, Registration, Snapshot, ACT_NR},
};

mod secondary_nr;
pub use secondary_nr::{secondary_nr, secondary_technologies, secondary_with_nr};

pub const LTE: u32 = 1 << 14;
pub const NR: u32 = 1 << 15;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Access {
    owner: Binding,
    technologies: u32,
    scg: Option<bool>,
}

fn require(owner: Binding, slot: Slot) -> Result<(), Error> {
    if owner.slot != slot || owner.generation == 0 {
        Err(Error::InvalidArgs)
    } else {
        Ok(())
    }
}

/// One coherent, already matched SIM1 sample. The caller has validated
/// registration, card generation, availability and the current driver run.
pub fn primary(owner: Binding, registered: bool, act: u8, scg: u8) -> Result<Access, Error> {
    // The historical aggregate registration mask lacks a packet domain.
    // It cannot establish either standalone or non-standalone NR.
    primary_with_ps(owner, registered, false, act, scg)
}

/// A domain-specific report. Set packet only for a current registered PS
/// sample of this card. Only pass an active SCG matched to the same
/// serving network and registration. A voice-only report cannot prove NR.
pub fn primary_with_ps(
    owner: Binding,
    registered: bool,
    packet: bool,
    act: u8,
    scg: u8,
) -> Result<Access, Error> {
    require(owner, Slot::One)?;
    let technologies = current_technologies(registered, packet, act, scg)?;
    Ok(Access {
        owner,
        technologies,
        scg: (registered && packet && act == 33).then_some(scg == 1),
    })
}

/// Access bits for a validated registration of the current SIM. An aggregate
/// registration mask alone cannot prove the domain of the last report.
pub fn current_technologies(
    registered: bool,
    packet: bool,
    act: u8,
    scg: u8,
) -> Result<u32, Error> {
    // The device produces 255 before the first LTE SCG event. Standalone
    // registration does not require the LTE secondary-cell indicator.
    if scg > 1 && !(registered && packet && act == ACT_NR && scg == u8::MAX) {
        return Err(Error::Protocol);
    }
    Ok(match (registered, act) {
        (true, 1) => 1 << 1,
        (true, 2) => 1 << 3,
        (true, 3) => 1 << 4,
        (true, 33) if packet && scg == 1 => LTE | NR,
        (true, 33) => LTE,
        // Native NR registration, independent of SCG on a prior LTE cell.
        (true, ACT_NR) if packet => NR,
        _ => 0,
    })
}

/// SIM2 uses only its own independently confirmed n084 snapshot and the
/// owning profile's availability. The v2 schema has no SCG indication.
pub fn secondary(
    owner: Binding,
    confirmed: CardKey,
    sample: Snapshot,
    available: bool,
) -> Result<Access, Error> {
    require(owner, Slot::Two)?;
    if sample.key() != confirmed {
        return Err(Error::Stale);
    }
    let technologies = if available {
        projection(sample, Registration::Wait).access_technologies
    } else {
        0
    };
    Ok(Access {
        owner,
        technologies,
        scg: None,
    })
}

impl Access {
    pub fn technologies(self) -> u32 {
        self.technologies
    }

    /// None denotes absent or inapplicable evidence, not an observed detach.
    pub fn scg(self) -> Option<bool> {
        self.scg
    }

    /// Only add access-technologies to Simple.GetStatus at REGISTERED or above.
    pub fn simple_status(self, modem_state: i32) -> Option<u32> {
        (modem_state >= 8).then_some(self.technologies)
    }

    pub fn properties(self, modes: &Modes) -> Result<Properties, Error> {
        if self.owner != modes.owner() {
            return Err(Error::Stale);
        }
        Ok(Properties {
            owner: self.owner,
            access_technologies: self.technologies,
            current_modes: modes.current(),
        })
    }
}

/// Optional MM PropertiesChanged fields for a continuing publication.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Changes {
    pub access_technologies: Option<u32>,
    pub current_modes: Option<Pair>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Properties {
    pub owner: Binding,
    pub access_technologies: u32,
    pub current_modes: Pair,
}

impl Properties {
    /// Compare each property even if registration and modem state are
    /// unchanged. A replacement needs the owner's remove/add sequence.
    pub fn changes(self, previous: Self) -> Result<Changes, Error> {
        if previous.owner != self.owner {
            return Err(Error::Stale);
        }
        Ok(Changes {
            access_technologies: (self.access_technologies != previous.access_technologies)
                .then_some(self.access_technologies),
            current_modes: (self.current_modes != previous.current_modes)
                .then_some(self.current_modes),
        })
    }
}
