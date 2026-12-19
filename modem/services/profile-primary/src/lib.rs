//! Automatic profile scheduling. The MM owner performs every read and action.
#![forbid(unsafe_code)]
pub use a22x_profile_service::{Apn, Binding, Clocks, Error, File, Home, Inputs, Outcome, Slot};

mod evidence;
pub use evidence::{Control, Idle, Legacy};
mod service;
pub use service::{Explicit, Service};
pub mod secondary;

#[derive(Clone, Copy, Default)]
pub struct Snapshot {
    /// From the same mm-sim-state view as the binding.
    pub run_ns: u64,
    pub card_event: u32,
    pub ready: bool,
    pub received: bool,
    pub home: Option<Home>,
    /// Session before this poll, as in Modemd.apn_sync.
    pub session: bool,
    pub idle: Idle,
    pub legacy: Option<Legacy>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Effect {
    /// Read public policy and the current APN control summary.
    Build,
    /// Queue the CID1 profile.
    Set,
    /// Submit the initial profile once.
    Submit,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Ticket {
    binding: Binding,
    run_ns: u64,
    card_event: u32,
    serial: u64,
    issued_ns: u64,
    effect: Effect,
}

impl Ticket {
    pub fn binding(self) -> Binding {
        self.binding
    }
    pub fn run_ns(self) -> u64 {
        self.run_ns
    }
    pub fn card_event(self) -> u32 {
        self.card_event
    }
    pub fn serial(self) -> u64 {
        self.serial
    }
    pub fn issued_ns(self) -> u64 {
        self.issued_ns
    }
    pub fn effect(self) -> Effect {
        self.effect
    }
}

#[must_use]
#[derive(Default)]
pub struct Update {
    pub ticket: Option<Ticket>,
    pub cancel: Option<Ticket>,
}

/// The owner reports a confirmed Set only after the complete write succeeded.
/// A failed operation after possible delivery is always unknown.
pub enum Completion<'a> {
    Build {
        inputs: Inputs<'a>,
        control: Option<Control>,
    },
    Set(Outcome),
    Submitted(Outcome),
    Failed,
}

pub struct Recheck<'a> {
    pub inputs: Inputs<'a>,
    pub control: Control,
}

/// Consume immediately on the same MM owner thread. The effect itself is
/// external. No byte framing, commands, file access or receipt synthesis here.
#[must_use]
pub enum Permit<'a> {
    Set { apn: Apn<'a>, reopen: bool },
    Submit(&'a [u8; apn_core::INITIAL_PROFILE_LEN]),
}

pub mod owner;
