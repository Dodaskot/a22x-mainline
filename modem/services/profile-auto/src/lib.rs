//! Automatic SIM2 profile policy. No I/O, subscriber input, or command encoder.
//! Resolve the home network independently of serving-network registration.
//! Attach never creates a data bearer. Only the owner executes ticketed effects.
#![forbid(unsafe_code)]
mod evidence;
mod home;
mod state;

pub use a22x_telephony::{
    backend::Outcome,
    registration::{CardKey, Domain, Registration, Snapshot as Sample, Status, CS_GRACE_NS},
    subscription::{Binding, Slot},
    Error,
};
pub use evidence::*;
pub use home::*;
pub use state::*;
