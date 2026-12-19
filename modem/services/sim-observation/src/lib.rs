// SPDX-License-Identifier: MIT
//! Pure secondary observation. The MM owner supplies verified reads, clocks,
//! transport ownership and a newly allocated binding on every replacement.
//! Presentation-only evidence never grants access to the service path.
#![forbid(unsafe_code)]
mod display;
mod domains;
mod local;
mod objects;
mod observer;
mod publication;
mod radio;
mod sidecar;
mod source;

pub use a22x_profile_auto::{Clocks, Observation, MAX_CLOCK_DRIFT_NS};
pub use a22x_profile_native::{Generation, Readiness, Services};
pub use a22x_signal_core::Quality;
pub use a22x_telephony::{
    registration::{CardKey, Domain, Snapshot, Status},
    subscription::{Binding, LineState, Slot},
    Error,
};
pub use display::*;
pub use domains::*;
pub use local::*;
pub use objects::*;
pub use observer::*;
pub use publication::*;
pub use radio::*;
pub use sidecar::*;
/// Modemd uses the same passive reader, including its unknown-on-error policy.
pub use source::slot2_sample_now as sim2_sample;
pub use source::*;

pub fn slot2_follows(old: Snapshot, new: Snapshot) -> bool {
    new.follows(old)
}

/// The settings layer still needs its own selected witness, ownership and
/// a consumed request. A change in epoch alone is insufficient.
pub fn confirmed_transition(old: Observation, new: Observation) -> bool {
    let a = old.sample();
    let b = new.sample();
    a.status() == Status::Pin
        && b.status() == Status::Ready
        && b.key().epoch == a.key().epoch + 1
        && b.key().card_event == new.boundary()
        && new.boundary() > a.events()
        && slot2_follows(a, b)
}

fn drift_mark(t: Clocks) -> i128 {
    i128::from(t.boottime_ns) - i128::from(t.monotonic_ns)
}
