// SPDX-License-Identifier: GPL-2.0-or-later
//! The media of a call which the modem does not carry, as over Wi-Fi. Pure
//! state machines: sockets, clocks, random numbers and the codec itself
//! belong to the caller. Every time is in nanoseconds of one steady clock.
#![forbid(unsafe_code)]
pub mod amr;
pub mod jitter;
pub mod packet;
pub mod rtcp;
pub mod stream;
pub mod tone;

const SECOND: u64 = 1_000_000_000;
/// Every codec here works with frames of 20 ms.
pub const FRAME_NS: u64 = SECOND / 50;

/// Units of a media clock which pass in a time, without a loss of precision
/// for any uptime.
fn units(ns: u64, rate: u32) -> u64 {
    let rate = u64::from(rate);
    ns / SECOND * rate + ns % SECOND * rate / SECOND
}
