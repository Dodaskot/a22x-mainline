// SPDX-License-Identifier: GPL-2.0-or-later
//! Pure port of the reviewed mm_generation.py contract. The opaque run
//! number is derived only from two validated, independent raw observations.
use crate::{require, Result};
use a22x_admission_native::{generation, FileId};
use a22x_telephony::passive::{healthy_run, MAX_STATE};

pub const ORIGIN: &str = "/sys/kernel/debug/a22x_sms/state";
pub const READER_SOURCE_SHA256: &str = a22x_admission_native::GENERATION;
pub const OPEN_FLAGS: i32 = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;

/// One sample of metadata, with the type bits included in st_mode.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Source {
    pub id: FileId,
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
    pub links: u64,
}

pub struct Read<'a> {
    pub ordinal: u64,
    pub named_before: Source,
    pub opened_before: Source,
    pub flags: i32,
    pub raw: &'a [u8],
    pub eof: bool,
    pub opened_after: Source,
    pub named_after: Source,
}

/// Collection must record the original path and the two realpath results.
/// This crate has no API to open these paths or acquire slot information.
pub struct ReadPair<'a> {
    pub path: &'a str,
    pub resolved_before: &'a str,
    pub original: Source,
    pub reads: [Read<'a>; 2],
    pub resolved_after: &'a str,
}

fn healthy(raw: &[u8]) -> Result<u64> {
    // healthy_run checks the complete grammar, duplicates, health flags,
    // both exact generation fields and consistency with t_first. Nothing
    // other than the full run identifier is retained.
    require(raw.len() <= MAX_STATE, "mm-generation")?;
    let ms = raw
        .split(|b| matches!(*b, b' ' | b'\n'))
        .find_map(|s| s.strip_prefix(b"t_first="))
        .and_then(|s| core::str::from_utf8(s).ok())
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or("mm-generation")?;
    healthy_run(raw, ms).map_err(|_| "mm-generation")
}

impl Read<'_> {
    fn verify(&self, id: Source) -> Result<u64> {
        require(
            self.named_before == id
                && self.opened_before == id
                && self.opened_after == id
                && self.named_after == id
                && self.flags == OPEN_FLAGS
                && self.eof,
            "generation-source",
        )?;
        healthy(self.raw)
    }
}

impl Source {
    fn check(self) -> Result<()> {
        require(
            self.uid == 0
                && self.gid == 0
                && self.mode == (libc::S_IFREG | 0o400)
                && self.links == 1
                && self.id.ino != 0,
            "generation-source",
        )
    }
}

impl ReadPair<'_> {
    pub(crate) fn verify(self, after: u64) -> Result<(u64, u64)> {
        let id = self.original;
        id.check()?;
        require(
            self.path == ORIGIN && self.resolved_before == ORIGIN && self.resolved_after == ORIGIN,
            "generation-source",
        )?;
        let [a, b] = self.reads;
        require(
            after < a.ordinal && a.ordinal < b.ordinal,
            "stale-generation",
        )?;
        let value = generation([a.verify(id)?, b.verify(id)?])?;
        Ok((value, b.ordinal))
    }
}

/// The BOOT owner implements these narrow operations. Each open returns a
/// newly owned handle (closed on Drop) and a fresh global capture ordinal.
/// A read is exactly one bounded read, never an unbounded fill or a retry.
pub trait GenerationReader {
    type Handle;
    fn credentials(&self) -> Result<(u32, u32)>;
    fn resolve(&self, path: &str) -> Result<String>;
    fn named(&self, path: &str) -> Result<Source>;
    fn open(&self, path: &str, flags: i32) -> Result<(u64, Self::Handle)>;
    fn opened(&self, handle: &Self::Handle) -> Result<Source>;
    fn read_once(&self, handle: &mut Self::Handle, buf: &mut [u8]) -> Result<usize>;
}

fn one<R: GenerationReader>(r: &R, id: Source, after: u64) -> Result<(u64, u64)> {
    require(r.named(ORIGIN)? == id, "generation-source")?;
    let (ordinal, mut handle) = r.open(ORIGIN, OPEN_FLAGS)?;
    require(ordinal > after, "stale-generation")?;
    require(r.opened(&handle)? == id, "generation-source")?;
    let mut buffer = [0; MAX_STATE + 1];
    let count = r.read_once(&mut handle, &mut buffer)?;
    require(
        (1..=MAX_STATE).contains(&count) && r.read_once(&mut handle, &mut [0])? == 0,
        "mm-generation",
    )?;
    require(r.opened(&handle)? == id, "generation-source")?;
    drop(handle);
    require(r.named(ORIGIN)? == id, "generation-source")?;
    Ok((healthy(&buffer[..count])?, ordinal))
}

pub(crate) fn acquire<R: GenerationReader>(r: &R, after: u64) -> Result<(u64, u64)> {
    require(
        r.credentials()? == (0, 0) && r.resolve(ORIGIN)? == ORIGIN,
        "generation-source",
    )?;
    let id = r.named(ORIGIN)?;
    id.check()?;
    let (first, next) = one(r, id, after)?;
    let (second, last) = one(r, id, next)?;
    let run = generation([first, second])?;
    require(r.resolve(ORIGIN)? == ORIGIN, "generation-source")?;
    Ok((run, last))
}
