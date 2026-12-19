//! Single-writer policy for two MM Simple interfaces sharing one data session.
//! The caller supplies observations and performs any requested external work.
//! This crate never opens a bus, reads a file, or submits a modem operation.
//!
//! A connected IPv6-only publication gets the DNS64 resolvers, also over a
//! physical dual session: its IPv4 resolvers are out of reach there.
//!
//! ```
//! use a22x_bearer_core::*;
//! let physical = Session::parse("test 2001:db8::1 v4=192.0.2.1")?;
//! let family = select_family(physical, Family::requested(2)?, None)?;
//! let config = bearer_config(physical, Dns64::parse(b"2001:db8::53"), family)?;
//! assert!(config.connected() && config.ipv4.is_none());
//! assert!(config.ipv6.unwrap().dns[0].is_some());
//! # Ok::<(), Error>(())
//! ```
#![forbid(unsafe_code)]

mod address;
mod policy;
mod state;

pub use a22x_telephony::{
    backend::Outcome,
    subscription::{Binding, Slot},
    Error,
};
pub use address::*;
pub use policy::*;
pub use state::*;
