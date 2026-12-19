//! Deterministic Internet profile preferences and a read-only two-pass NM policy.
//! Inputs are typed projections of an observation. Do not serialize them.
//! This library never talks to a bus, reads a file, or activates a connection.
//!
//! A call ticket is valid for one reply. A failed operation is terminal.
//!
//! ```
//! use a22x_profile_policy::{Binding, DevicePolicy, Effect, Error, Operation,
//!     ReadSettings, Reply, Slot, Source, DBUS};
//!
//! let op = Operation { binding: Binding { slot: Slot::Two, generation: 1 }, serial: 1 };
//! let policy = DevicePolicy { device: "fixture", home: "00101", roaming: false };
//! let mut read = ReadSettings::<u64>::start(op, 0, policy)?;
//! let call = read.effect().unwrap();
//! assert!(matches!(call.effect, Effect::GetNameOwner));
//! let done = read.advance(call.ticket, 1, Source::SameBus(DBUS),
//!     Reply::Failed(Error::Timeout))?.unwrap();
//! assert_eq!(done.op, op);
//! assert!(!done.allowed());
//! assert!(read.effect().is_none());
//! # Ok::<(), Error>(())
//! ```
#![forbid(unsafe_code)]

mod catalogue;
mod policy;
mod reader;

pub use a22x_network_core::{Binding, Error, Operation, Slot};
pub use catalogue::*;
pub use policy::*;
pub use reader::*;

fn digits(s: &str, len: std::ops::RangeInclusive<usize>) -> bool {
    len.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

fn operator(s: &str) -> bool {
    digits(s, 5..=6)
}
