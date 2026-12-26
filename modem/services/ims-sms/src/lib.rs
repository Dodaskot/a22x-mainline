//! SMS over IMS without I/O. The IMS dispatcher owns the engine and supplies
//! its transport; the inbox consumes the frames built here.
//!
//! The rule above all others: one SMS never goes twice. A submission may move
//! to the NAS path only when it is proven that nothing left this device, or
//! that the network definitively refused it. Anything else stays unknown.
#![forbid(unsafe_code)]

pub mod engine;
pub mod message;
pub mod rp;
pub mod submit;

/// Body type of every SIP MESSAGE carrying an SMS. In the text of a message
/// such a body is hexadecimal, see a22x_ims_core::body.
pub use a22x_ims_core::body::SMS as CONTENT_TYPE;
/// Feature tag for the protected REGISTER Contact (TS 24.341 5.3.2.2). Only
/// when the carrier profile enables SMS over IMS and the inbox is open.
pub use a22x_ims_core::SMSIP;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// Truncated, over-long or reserved encoding.
    Malformed,
    /// Longer than the frame or field allows.
    TooLong,
}
