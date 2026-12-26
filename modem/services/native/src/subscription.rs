//! Physical slots, card generations and independent service preferences.
//! D-Bus object path suffixes are deliberately absent from this model.
use crate::Error;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Slot {
    One,
    Two,
}

impl Slot {
    pub const ALL: [Slot; 2] = [Slot::One, Slot::Two];
    pub fn number(self) -> u8 {
        self as u8 + 1
    }
    fn other(self) -> Self {
        match self {
            Self::One => Self::Two,
            Self::Two => Self::One,
        }
    }
}

impl TryFrom<u8> for Slot {
    type Error = Error;
    fn try_from(value: u8) -> Result<Self, Error> {
        match value {
            1 => Ok(Self::One),
            2 => Ok(Self::Two),
            _ => Err(Error::InvalidArgs),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Service {
    Voice,
    Messaging,
    Data,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Selection {
    Explicit(Slot),
    Preferred,
    /// Opt-in, only for an automatic data request. No fallback on explicit selection.
    AutomaticData {
        allow_roaming_fallback: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LineState {
    Absent,
    Pin,
    Puk,
    Searching,
    Home,
    Roaming,
    Offline,
}
impl LineState {
    pub fn registered(self) -> bool {
        matches!(self, Self::Home | Self::Roaming)
    }
    pub fn unlocked(self) -> bool {
        self.registered() || self == Self::Searching
    }
    pub fn visible(self) -> bool {
        !matches!(self, Self::Absent | Self::Offline)
    }
}

/// The owner allocates a strictly increasing generation on replacement,
/// withdrawal, flight or driver restart even when the SIM looks identical.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Binding {
    pub slot: Slot,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Line {
    pub owner: Binding,
    pub state: LineState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Choice {
    pub owner: Binding,
    pub fallback: bool,
}

pub(crate) struct Lines {
    lines: [Line; 2],
    preferred: [Option<Slot>; 3],
    /// Lines without a mobile network whose registration goes over Wi-Fi.
    air: [bool; 2],
    /// Slots without a usable card which carry a call for help.
    help: [bool; 2],
}

impl Default for Lines {
    fn default() -> Self {
        Self {
            lines: Slot::ALL.map(|slot| Line {
                owner: Binding {
                    slot,
                    generation: 0,
                },
                state: LineState::Absent,
            }),
            preferred: [None; 3],
            air: [false; 2],
            help: [false; 2],
        }
    }
}

impl Lines {
    pub fn get(&self, slot: Slot) -> Line {
        self.lines[slot as usize]
    }

    /// Such a line serves calls and messages, never data. Its state stays
    /// the one of the mobile radio, and every other owner of the line counts
    /// on that. Said anew after each change of the line.
    pub fn serve_over_wifi(&mut self, slot: Slot, on: bool) {
        let searching = self.get(slot).state == LineState::Searching;
        self.air[slot as usize] = on && searching;
    }

    /// Until this slot has another owner. It gives calls their way and their
    /// sound there, never a registration, messages or data.
    ///
    /// The end of the call must not close it. The helper of its sound is
    /// still stopping then, and to take the line away forces its release: the
    /// count of the sound commands begins anew for the same owner, and every
    /// later call on this slot is silent.
    pub fn open_help(&mut self, owner: Binding) -> Result<(), Error> {
        let line = self.get(owner.slot);
        if owner.generation == 0 || line.owner != owner {
            return Err(Error::Stale);
        }
        if line.state.unlocked() {
            return Err(Error::WrongState);
        }
        self.help[owner.slot as usize] = true;
        Ok(())
    }

    pub fn helps(&self, owner: Binding) -> bool {
        self.get(owner.slot).owner == owner && self.help[owner.slot as usize]
    }

    fn serves(&self, slot: Slot) -> bool {
        self.get(slot).state.registered() || self.air[slot as usize]
    }

    pub fn update(&mut self, line: Line) -> Result<(), Error> {
        self.air[line.owner.slot as usize] = false;
        let old = self.get(line.owner.slot);
        if line.owner.generation == 0 || line.owner.generation < old.owner.generation {
            return Err(Error::Stale);
        }
        // Never reopen an obsolete lease with the same generation. A lock
        // after service also requires a fresh card witness.
        if old.owner == line.owner
            && old.state != line.state
            && (!old.state.visible()
                || !line.state.visible()
                || (old.state.unlocked() && !line.state.unlocked()))
        {
            return Err(Error::Stale);
        }
        if old.owner.generation != 0 && old.owner != line.owner {
            for preferred in &mut self.preferred {
                if *preferred == Some(line.owner.slot) {
                    *preferred = None;
                }
            }
        }
        if old.owner != line.owner || line.state.unlocked() {
            self.help[line.owner.slot as usize] = false;
        }
        self.lines[line.owner.slot as usize] = line;
        Ok(())
    }

    pub fn require(&self, owner: Binding) -> Result<(), Error> {
        let current = self.get(owner.slot);
        if current.owner != owner {
            return Err(Error::Stale);
        }
        if !self.serves(owner.slot) {
            return Err(Error::WrongState);
        }
        Ok(())
    }

    pub fn preferences(&self) -> [Option<Slot>; 3] {
        self.preferred
    }
    pub fn prefer(&mut self, service: Service, slot: Slot) {
        self.preferred[service as usize] = Some(slot);
    }

    pub fn choose(&self, service: Service, selection: Selection) -> Result<Choice, Error> {
        if matches!(selection, Selection::AutomaticData { .. }) && service != Service::Data {
            return Err(Error::InvalidArgs);
        }
        let slot = match selection {
            Selection::Explicit(slot) => slot,
            _ => self.preferred[service as usize].ok_or(Error::WrongState)?,
        };
        let requested = self.get(slot);
        if requested.state.registered() || service != Service::Data && self.serves(slot) {
            return Ok(Choice {
                owner: requested.owner,
                fallback: false,
            });
        }
        if let Selection::AutomaticData {
            allow_roaming_fallback,
        } = selection
        {
            let alternative = self.get(slot.other());
            if alternative.state == LineState::Home
                || (allow_roaming_fallback && alternative.state == LineState::Roaming)
            {
                return Ok(Choice {
                    owner: alternative.owner,
                    fallback: true,
                });
            }
        }
        Err(Error::WrongState)
    }
}
