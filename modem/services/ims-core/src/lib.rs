//! IMS SIP policy shared by both SIMs. No I/O, ambient clock, global state,
//! credential processing, or transport. Use one state instance per binding.
#![forbid(unsafe_code)]

pub mod address;
pub mod body;
mod sip;
pub use sip::*;

/// Errors are intentionally field-free. SIP values must not escape via diagnostics.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    InvalidHeader,
    InvalidRequest,
    InvalidLength,
    TooLarge,
    TooMany,
    Incomplete,
    Ambiguous,
    InvalidContact,
    InvalidExpiry,
    BindingActive,
    BindingMissing,
    InvalidContext,
    InvalidPath,
    InvalidPolicy,
    Busy,
    Stale,
    Overflow,
}

mod binding;
pub use binding::*;

mod registration;
pub use registration::*;
mod renewal;
pub use renewal::*;
pub mod client_flow;

mod stream;
pub use stream::*;

mod policy;
pub use policy::*;

mod routing;
pub use routing::*;

mod envelope;
pub use envelope::*;

mod metadata;
pub use metadata::*;

mod transaction;
pub use transaction::*;
