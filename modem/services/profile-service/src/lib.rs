//! Single-owner secondary profile orchestration. The MM adapter owns all I/O.
#![forbid(unsafe_code)]
mod inputs;

pub use a22x_network_core::{Apn, Operation};
pub use a22x_profile_auto::{
    Binding, CardKey, Diagnosis, Effect, Error, Evidence, Gate, HomeChange, Legacy, Lookup,
    MarkerMetadata, Observation, Outcome, Pair, Profile, Registration, Snapshot, Ticket, Update,
    Work,
};
pub use a22x_profile_home::{Card, Clocks, Cut, Home, Receipt, Slot};
pub use a22x_profile_policy::Decision;
pub use inputs::{explicit_apn, CardApn, CarrierTable, File, Inputs, Networks, Selection};

/// Typed results from the owner's one-shot operations. Build supplies a fresh
/// selection input rather than accepting arbitrary bytes from an adapter.
pub enum Completion<'a> {
    Inspected {
        cut: Cut,
        lookup: Lookup,
    },
    Claimed(Outcome),
    Begun(Outcome),
    Waiting,
    /// The request of this poll was certainly never transmitted.
    Unsent,
    Resolved {
        cut: Cut,
        home: Home,
        inputs: Inputs<'a>,
    },
    Settings(Decision),
    Build(Inputs<'a>),
    Submitted(Outcome),
    Failed,
}

/// Fresh evidence, independent of the observation that created the ticket.
pub enum Recheck<'a> {
    Begin(Cut),
    FreshBegin(&'a a22x_profile_home::CheckedBegin),
    Submit(Inputs<'a>),
}

/// Use immediately on the same operation. Authorization does not report delivery.
#[must_use]
pub enum Permit<'a> {
    Begin,
    Submit(&'a [u8; apn_core::INITIAL_PROFILE_LEN]),
}

/// Preserve the owner and serial of the exact enclosing operation.
pub fn operation(ticket: Ticket) -> Operation {
    Operation {
        binding: ticket.binding(),
        serial: ticket.serial(),
    }
}

mod service;
pub use service::{Fallback, Service};
