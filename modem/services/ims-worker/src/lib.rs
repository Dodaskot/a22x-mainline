//! Single owner for an IMS registration. All clocks are in nanoseconds.
//! The caller injects bearer observations and carries out returned effects in order.
//! There is no implicit default SIM and no automatic replay of accepted operations.
#![forbid(unsafe_code)]
pub use a22x_telephony::{
    subscription::{Binding, Slot},
    Error,
};
// The one address type of the service, see there.
#[allow(dead_code)]
#[path = "../../ims-core/src/address.rs"]
mod address;
pub mod lifecycle;
pub mod link;
pub mod marker;
pub mod registration;
pub mod service;
pub mod session;
pub mod wake;
pub mod wire;

pub const SECOND: u64 = 1_000_000_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clock {
    /// CLOCK_BOOTTIME, including suspend. Used for all protocol deadlines.
    pub boot_ns: u64,
    /// CLOCK_MONOTONIC, used to pace sampling.
    pub mono_ns: u64,
}
impl Clock {
    pub fn after(self, seconds: u64) -> u64 {
        self.boot_ns.saturating_add(seconds.saturating_mul(SECOND))
    }
}
