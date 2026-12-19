// SPDX-License-Identifier: GPL-2.0-or-later
//! Pure parser of the externally reviewed A22x R1 release contract.
#![no_std]
#![forbid(unsafe_code)]

mod pins;
pub use pins::*;

#[cfg(test)]
extern crate std;
#[cfg(test)]
mod tests;
