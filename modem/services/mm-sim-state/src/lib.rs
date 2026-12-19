// SPDX-License-Identifier: MIT
//! State owned by one MM incarnation. The caller collects independent
//! observations, performs durable admission and publishes the resulting
//! changes. No bus, device, timer, profile file or subscriber identifier.
#![forbid(unsafe_code)]
mod effects;
mod visibility;

pub use a22x_profile_auto::{
    Binding, CardKey, Clocks, Error, Home, Outcome, Sample, Slot, Status, Work,
};
pub use a22x_profile_home::{Delivery, Source};
pub use a22x_profile_native::{Generation, Readiness};
pub use a22x_signal_core::Quality;
pub use a22x_telephony::subscription::{Line, LineState};
pub use effects::*;
pub use visibility::*;

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Witness {
    Primary(u32),
    Secondary(Generation),
}

impl Witness {
    pub fn slot(self) -> Slot {
        match self {
            Self::Primary(_) => Slot::One,
            Self::Secondary(_) => Slot::Two,
        }
    }

    fn same_card(self, prior: Self) -> bool {
        match (self, prior) {
            (Self::Secondary(a), Self::Secondary(b)) => a.card == b.card,
            _ => self == prior,
        }
    }

    fn follows(self, prior: Self) -> bool {
        match (self, prior) {
            (Self::Primary(a), Self::Primary(b)) => a >= b,
            (Self::Secondary(a), Self::Secondary(b)) => {
                a == b
                    || a.serial > b.serial
                        && a.card.epoch >= b.card.epoch
                        && a.card.card_event >= b.card.card_event
            }
            _ => false,
        }
    }
}

/// All fields come from the same accepted observation. Quality is the
/// signal-core projection. SIM2 sampling and expiry belong to sim-observation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Radio {
    pub status: LineState,
    pub unlock: u32,
    pub registration: u32,
    pub access: u32,
    pub packet: u32,
    pub circuit: bool,
    pub quality: (u32, bool),
    pub modem_state: Option<i32>,
}

impl Radio {
    pub fn new(status: LineState, unlock: u32) -> Self {
        Self {
            status,
            unlock,
            registration: 4,
            access: 0,
            packet: 0,
            circuit: false,
            quality: Quality::UNKNOWN.as_tuple(),
            modem_state: None,
        }
    }

    pub fn state(self) -> i32 {
        self.modem_state.unwrap_or(if self.unlock != 1 {
            2
        } else if self.status.registered() {
            8
        } else if self.registration == 2 {
            7
        } else {
            6
        })
    }

    pub fn primary_quality(&mut self, rsrp: Option<i32>, nr_rsrp: Option<i32>) {
        self.quality = a22x_signal_core::primary(Slot::One, self.status, rsrp, nr_rsrp).as_tuple();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Input {
    pub run_ns: u64,
    pub witness: Witness,
    pub status: Status,
    pub radio: Radio,
    pub ready: Readiness,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Identity {
    pub received: bool,
    pub home: Option<Home>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct View {
    pub owner: Binding,
    pub run_ns: u64,
    pub witness: Witness,
    pub status: Status,
    pub radio: Radio,
    pub ready: Readiness,
    pub identity: Identity,
    /// The primary modem and bearer survive removal of its SIM.
    pub visible: bool,
    /// Link the SIM only once its interface has actually been exported.
    pub sim_exposed: bool,
}

impl View {
    pub fn line(self) -> Line {
        Line {
            owner: self.owner,
            state: self.radio.status,
        }
    }

    pub fn unlocked(self) -> bool {
        self.visible
            && self.status == Status::Ready
            && self.radio.status.unlocked()
            && self.radio.unlock == 1
    }

    /// This observation path has no independently confirmed ICCID source.
    pub fn sim_identifier(self) -> &'static str {
        ""
    }
}

#[derive(Default)]
struct Lane {
    generation: u64,
    last: Option<(Witness, Status)>,
    view: Option<View>,
    export: ExportState,
    dispatched: Option<Ticket>,
    pending: Option<Ticket>,
    uncertain: Option<Ticket>,
    lookup: Lookup,
    attempted: Option<Witness>,
}

/// Never share this state across MM owners or driver runs.
#[derive(Default)]
pub struct State {
    incarnation: Option<(u32, u64)>,
    lanes: [Lane; 2],
    present: bool,
    modes_done: bool,
    primary_missing: bool,
    removed_ms: Option<u64>,
    last_ns: u64,
    serial: u64,
    service: Service,
    restart: Restart,
}

impl State {
    pub fn line(&self, slot: Slot) -> Option<View> {
        self.lanes[slot as usize].view
    }

    pub fn current(&self, owner: Binding) -> Result<View> {
        self.line(owner.slot)
            .filter(|v| v.owner == owner)
            .ok_or(Error::Stale)
    }

    fn clock(&mut self, now_ns: u64) -> Result<()> {
        if now_ns < self.last_ns {
            return Err(Error::Stale);
        }
        self.last_ns = now_ns;
        Ok(())
    }
}
