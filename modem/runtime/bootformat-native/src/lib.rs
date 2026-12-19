// SPDX-License-Identifier: GPL-2.0-or-later
//! Deterministic newc and Android BOOT v2, with no image file or device I/O.
//! All offsets and lengths are in bytes. Parsed sections borrow the input.
//!
//! The host needs libz for byte-compatible ramdisk creation and the fixed
//! /usr/bin/gzip and /usr/bin/xz helpers for the bounded pipe transforms.
//!
//! ```
//! use a22x_bootformat_native::{
//!     Boot, Entry, MAX_RAMDISK_RAW, Result, gzip_decompress, unpack_newc,
//! };
//!
//! fn update(image: &[u8], partition: usize, payload: Vec<u8>) -> Result<Vec<u8>> {
//!     let boot = Boot::parse(image)?;
//!     let mut entries = unpack_newc(&gzip_decompress(boot.ramdisk, MAX_RAMDISK_RAW)?)?;
//!     entries.insert("fixture".into(), Entry::new(0o100600, payload));
//!     boot.replace_ramdisk(&entries, partition)
//! }
//! ```
#![deny(unsafe_code)]

mod archive;
mod boot;
mod compression;
mod id;
// Only this module accesses the host zlib ABI used by the reference encoder.
#[allow(unsafe_code)]
mod zlib;

pub use archive::{pack_newc, unpack_newc, valid_path, Entries, Entry};
pub use boot::{check_partition, Boot};
pub use compression::{gzip_compress, gzip_decompress, xz_compress, xz_decompress, xz_recovery};
pub use id::boot_id;

use std::fmt;

pub const LIMIT: usize = 33_554_432;
pub const EPOCH: u32 = 1_797_326_359;
/// Bound the uncompressed outer newc before its allocation. The independent
/// nested XZ helper instead receives the caller's own output budget.
pub const MAX_RAMDISK_RAW: usize = 128 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    Invalid(&'static str),
    DoesNotFit(usize),
    OutputLimit,
    Overflow,
    Tool(&'static str),
    Io(std::io::ErrorKind),
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(category) => out.write_str(category),
            Self::DoesNotFit(size) => write!(out, "boot-does-not-fit-{size}-bytes"),
            Self::OutputLimit => out.write_str("output-limit"),
            Self::Overflow => out.write_str("size-overflow"),
            Self::Tool(category) => write!(out, "{category}-failed"),
            Self::Io(reason) => write!(out, "codec-io-{reason}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.kind())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Round up to a multiple of the page size without wrapping.
pub fn align(n: usize, page: usize) -> Result<usize> {
    if page == 0 {
        return Err(Error::Invalid("invalid-alignment"));
    }
    n.div_ceil(page).checked_mul(page).ok_or(Error::Overflow)
}

fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b).ok_or(Error::Overflow)
}

fn zeroed(size: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).map_err(|_| Error::Overflow)?;
    bytes.resize(size, 0);
    Ok(bytes)
}
