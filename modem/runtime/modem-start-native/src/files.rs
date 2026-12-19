// SPDX-License-Identifier: GPL-2.0-or-later
//! One-shot device file operations; no automatic retry after a write.
use crate::{Error, Result, ensure};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

pub(super) fn available(path: &str) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        _ => Err(Error::Unknown),
    }
}

pub(super) fn open(path: &str, write: bool) -> Result<File> {
    OpenOptions::new()
        .read(!write)
        .write(write)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| Error::Unknown)
}

pub(super) fn read(path: &str, cap: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open(path, false)?
        .take(cap as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Unknown)?;
    ensure(!bytes.is_empty() && bytes.len() <= cap)?;
    Ok(bytes)
}

pub(super) fn prefix(path: &str, cap: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open(path, false)?
        .take(cap as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Unknown)?;
    Ok(bytes)
}

/// One write. `Ok(false)` is the driver's EIO, any other outcome is final.
pub(super) fn send_unless_io(mut fd: File, data: &[u8]) -> Result<bool> {
    match fd.write(data) {
        Ok(written) if written == data.len() => Ok(true),
        Err(error) if error.raw_os_error() == Some(libc::EIO) => Ok(false),
        _ => ensure(false).map(|()| false),
    }
}

pub(super) fn send_once(mut fd: File, data: &[u8]) -> Result<()> {
    ensure(!data.is_empty() && matches!(fd.write(data), Ok(written) if written == data.len()))
}

/// Check a specific status phrase only at field boundaries.
pub(super) fn phase(data: &[u8], expected: &[u8]) -> Result<()> {
    ensure(!expected.is_empty() && expected.len() <= data.len())?;
    let at = |i: usize| data.get(i).is_none_or(u8::is_ascii_whitespace);
    let mut matches = data.windows(expected.len()).enumerate().filter(|(pos, s)| {
        *s == expected && (*pos == 0 || at(pos - 1)) && at(*pos + expected.len())
    });
    ensure(matches.next().is_some() && matches.next().is_none())
}

pub(super) fn wait(
    limit: Duration,
    period: Duration,
    mut check: impl FnMut() -> Result<bool>,
) -> Result<()> {
    let began = Instant::now();
    loop {
        if check()? {
            return ensure(began.elapsed() <= limit);
        }
        let left = limit
            .checked_sub(began.elapsed())
            .ok_or(Error::Unfinished)?;
        if left.is_zero() {
            return Err(Error::Unfinished);
        }
        std::thread::sleep(period.min(left));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_complete_unambiguous_phase_is_evidence() {
        let marker = b"stage=prepared error=0";
        for yes in [
            b"stage=prepared error=0".as_slice(),
            b"x=1 stage=prepared error=0\nother=6",
        ] {
            phase(yes, marker).unwrap();
        }
        for no in [
            b"".as_slice(),
            b"old_stage=prepared error=0",
            b"stage=prepared error=01",
            b"stage=prepared error=0 stage=prepared error=0",
            b"stage=prepared\nerror=0",
        ] {
            assert!(phase(no, marker).is_err());
        }
    }

    #[test]
    fn uncertain_read_ends_a_wait_immediately() {
        let mut reads = 0;
        assert_eq!(
            wait(Duration::from_secs(2), Duration::from_secs(1), || {
                reads += 1;
                Err(Error::Unknown)
            }),
            Err(Error::Unknown)
        );
        assert_eq!(reads, 1);
    }
}
