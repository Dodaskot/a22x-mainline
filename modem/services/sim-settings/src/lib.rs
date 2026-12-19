// SPDX-License-Identifier: GPL-2.0-or-later
//! Passive SIM settings and correlation of MM replies. The owner supplies
//! already-sanitized observations. No credentials or setting-change intents.
#![forbid(unsafe_code)]

mod port;
mod presentation;
pub mod start;
mod state;

pub use a22x_profile_auto::Observation;
pub use a22x_telephony::{
    backend::Outcome,
    registration::{CardKey, Snapshot, Status},
    subscription::{Binding, Slot},
    Error,
};
pub use port::{Endpoint, Kind, Opened, Port, Receipt};
pub use presentation::{xml_extension, Note};
pub use state::{Context, Decoration, Monitor, Refusal, State, StatusView, Verdict};

/// ModemManager UnlockRequired values. Unknown is never evidence of readiness.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Lock {
    #[default]
    Unknown = 0,
    Ready = 1,
    Pin = 2,
    Pin2 = 3,
    Puk = 4,
    Puk2 = 5,
}

impl Lock {
    pub const fn from_mm(value: u32) -> Self {
        match value {
            1 => Self::Ready,
            2 => Self::Pin,
            3 => Self::Pin2,
            4 => Self::Puk,
            5 => Self::Puk2,
            _ => Self::Unknown,
        }
    }

    pub const fn from_status(status: Status) -> Self {
        match status {
            Status::Ready => Self::Ready,
            Status::Pin => Self::Pin,
            Status::Puk => Self::Puk,
            _ => Self::Unknown,
        }
    }

    pub const fn permits_registration(self) -> bool {
        matches!(self, Self::Ready | Self::Pin2 | Self::Puk2)
    }
}

#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
pub struct Properties {
    pub unlock_required: u32,
    pub enabled_facility_locks: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Primary,
    Packet,
    Circuit,
    Facility,
    Check,
    Readback,
}

/// Only read operations can leave this library. A result must echo the
/// complete query including the original MM owner epoch and serial.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Query {
    pub binding: Binding,
    pub owner_epoch: u32,
    pub serial: u64,
    pub mode: Mode,
    pub key: Option<CardKey>,
    pub issued_ns: u64,
    pub deadline_ns: u64,
}

impl Query {
    pub const fn op(self) -> Option<u8> {
        match self.mode {
            Mode::Primary => None,
            Mode::Packet => Some(3),
            Mode::Circuit => Some(2),
            Mode::Facility | Mode::Check | Mode::Readback => Some(1),
        }
    }
}

/// MM owns the invocation. Confirmation only watches its independently
/// supplied status. It never requests a modification or grants authorization.
pub enum Request {
    Inspect,
    ConfirmPrimary { required: Lock },
    ConfirmFacility { expected: bool },
}

/// The adapter has already checked the source ABI, channel, phase and fence.
/// A missing, unsupported or inconclusive observation must be Unknown.
pub enum Reading {
    Primary { lock: Lock, events: u64 },
    Packet { reg: u8, act: u8 },
    Circuit { reg: u8, act: u8 },
    Facility(bool),
    Unknown,
}

pub enum Event {
    Primary {
        lock: Lock,
        events: u64,
    },
    Secondary {
        observation: Observation,
        /// Same selected card confirmed by the owning observation engine.
        confirmed_transition: bool,
    },
    Result {
        query: Query,
        observed_ns: u64,
        reading: Reading,
    },
    /// Evidence from the owner, never a request to execute an action.
    Acknowledged {
        serial: u64,
        observed_ns: u64,
        outcome: Outcome,
    },
    Unavailable,
    Tick,
}

/// Pass these to sim-observation with the same binding and clocks.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum DomainEvent {
    Begin(Snapshot),
    Receive {
        event: Snapshot,
        op: u8,
        issued: u64,
        observed: u64,
        reg: u8,
        act: u8,
    },
    Confirm(Snapshot),
    Clear,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    Failed,
    StillLocked,
    Aborted,
}

impl Failure {
    /// Suffix following org.freedesktop.ModemManager1.Error.
    pub const fn mm(self) -> &'static str {
        match self {
            Self::Failed => "Core.Failed",
            Self::StillLocked => "MobileEquipment.IncorrectPassword",
            Self::Aborted => "Core.Aborted",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Reply {
    pub binding: Binding,
    pub owner_epoch: u32,
    pub serial: u64,
    pub result: Result<(), Failure>,
}

/// Only changed properties are returned. The owner consumes each query once.
#[derive(Default)]
#[must_use]
pub struct Update {
    pub properties: Option<Properties>,
    pub query: Option<Query>,
    pub domain: Option<DomainEvent>,
    pub reply: Option<Reply>,
    /// Ask the owner to refresh this still-current display, even if a
    /// confirmed zero left the externally visible bit unchanged.
    pub refresh: Option<Snapshot>,
}
