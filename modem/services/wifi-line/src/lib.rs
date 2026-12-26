// SPDX-License-Identifier: GPL-2.0-or-later
//! What a line has to know before it may use Wi-Fi for IMS: a validated
//! uplink, the address of its ePDG as this uplink sees it, and whether the
//! user has allowed it for this card. Nothing here blocks, and nothing runs
//! while no card is allowed.
#![deny(unsafe_op_in_unsafe_fn)]
pub mod alarm;
pub mod cards;
pub mod keepalive;
#[cfg(any(test, feature = "lab"))]
pub mod lab;
pub mod resolve;
pub mod uplink;

const SECOND: u64 = 1_000_000_000;
