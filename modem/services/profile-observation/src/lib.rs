// SPDX-License-Identifier: MIT
//! Typed profile observation on an already authenticated source. The adapter
//! supplies each bounded read and verifies directory and record identities.
#![forbid(unsafe_code)]
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU8, Ordering};
use std::thread::{self, ThreadId};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Unavailable;
pub type Result<T> = std::result::Result<T, Unavailable>;

fn check(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Unavailable)
}

/// Keep signed errors and all counters, including unhealthy observations.
/// This value carries no permission for a HOME request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Health {
    pub t_first: u32,
    pub blocked: u32,
    pub error: i32,
    pub stop: u32,
    pub finished: u32,
}

fn number(value: &str) -> bool {
    if let Some(hex) = value.strip_prefix("0x") {
        return (1..=8).contains(&hex.len())
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'));
    }
    let (digits, limit) = value.strip_prefix('-').map_or((value, 20), |d| (d, 10));
    value == "0"
        || (1..=limit).contains(&digits.len())
            && !digits.starts_with('0')
            && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Other counters are opaque. Their grammar allows twenty decimal digits
/// even if their magnitude does not fit u64.
pub fn project(raw: &[u8]) -> Result<Health> {
    check(
        raw.len() <= 8192
            && raw.ends_with(b"\n")
            && raw.iter().all(|b| matches!(b, b' '..=b'~' | b'\n')),
    )?;
    let mut keys = BTreeSet::new();
    let mut fields = [None; 5];
    let labels = ["t_first", "blocked", "error", "stop", "finished"];
    for field in std::str::from_utf8(raw)
        .map_err(|_| Unavailable)?
        .split_ascii_whitespace()
    {
        let (key, value) = field.split_once('=').ok_or(Unavailable)?;
        check(
            (1..=63).contains(&key.len())
                && key.as_bytes()[0].is_ascii_lowercase()
                && key
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
                && keys.insert(key)
                && number(value),
        )?;
        if let Some(i) = labels.iter().position(|k| *k == key) {
            fields[i] = Some(value);
        }
    }
    let field = |i: usize| {
        fields[i]
            .ok_or(Unavailable)?
            .parse::<u32>()
            .map_err(|_| Unavailable)
    };
    Ok(Health {
        t_first: field(0)?,
        blocked: field(1)?,
        error: fields[2]
            .ok_or(Unavailable)?
            .parse()
            .map_err(|_| Unavailable)?,
        stop: field(3)?,
        finished: field(4)?,
    })
}

const CLOSED: u8 = 0;
const AVAILABLE: u8 = 1;
const BUSY: u8 = 2;

/// Thread-affine read policy. Create once after the filesystem adapter has
/// verified its sources. Any failure closes this instance permanently.
pub struct Records {
    owner: ThreadId,
    state: AtomicU8,
}

struct Attempt<'a> {
    records: &'a Records,
    success: bool,
}
impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if !self.success {
            self.records.close();
        }
    }
}

impl Records {
    pub fn from_verified_source() -> Self {
        Self {
            owner: thread::current().id(),
            state: AtomicU8::new(AVAILABLE),
        }
    }
    pub fn close(&self) {
        self.state.store(CLOSED, Ordering::Release);
    }
    pub fn closed(&self) -> bool {
        self.state.load(Ordering::Acquire) == CLOSED
    }

    fn value<T>(&self, action: impl FnOnce() -> Result<T>) -> Result<T> {
        let mut guard = Attempt {
            records: self,
            success: false,
        };
        check(thread::current().id() == self.owner)?;
        self.state
            .compare_exchange(AVAILABLE, BUSY, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Unavailable)?;
        let value = action()?;
        self.state
            .compare_exchange(BUSY, AVAILABLE, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Unavailable)?;
        guard.success = true;
        Ok(value)
    }

    /// The callback is the trusted equivalent of a bounded, EOF-checked read.
    pub fn health<'a>(
        &self,
        fetch: impl FnOnce(&'static str, usize) -> Result<&'a [u8]>,
    ) -> Result<Health> {
        self.value(|| project(fetch("state", 8193)?))
    }

    /// Only the three public observation nodes are permitted. A borrowed
    /// value cannot outlive the caller's storage.
    pub fn read<'a>(
        &self,
        name: &str,
        limit: usize,
        fetch: impl FnOnce(&'static str, usize) -> Result<&'a [u8]>,
    ) -> Result<&'a [u8]> {
        self.value(|| {
            let fixed = match (name, limit) {
                ("home_head_v1", 129) => "home_head_v1",
                ("dual_v1", 1601) => "dual_v1",
                ("home_v1", 513) => "home_v1",
                _ => return Err(Unavailable),
            };
            let raw = fetch(fixed, limit)?;
            check(
                raw.len() < limit
                    && raw.ends_with(b"\n")
                    && raw.iter().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'=' | b' ' | b'\n' | b'-')
                    }),
            )?;
            Ok(raw)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unwind_closes_window() {
        let records = Records::from_verified_source();
        assert!(std::panic::catch_unwind(
            || records.health(|_, _| panic!("synthetic source failure"))
        )
        .is_err());
        assert!(records.closed());
        assert_eq!(
            records.health(|_, _| panic!("must stay closed")),
            Err(Unavailable)
        );
    }
    #[test]
    fn results_borrow_the_callers_buffer() {
        let buffer = b"v=1\n";
        let records = Records::from_verified_source();
        let data = records
            .read("home_head_v1", 129, |_, _| Ok(buffer))
            .unwrap();
        assert!(std::ptr::eq(data, &buffer[..]));
        records.close();
        assert_eq!(data, buffer);
    }
}
