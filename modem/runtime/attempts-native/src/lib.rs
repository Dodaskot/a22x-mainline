// SPDX-License-Identifier: GPL-2.0-or-later
//! One locked R1 attempt. The caller owns the boot-state decision and timer.
//! No default root, rollback, automatic retry or command path. The only file
//! creation is `prepare`: a root installed next to another one has no counter
//! yet, and it then starts at zero.
#![cfg(target_os = "linux")]
#![deny(unsafe_op_in_unsafe_fn)]
mod files;
use a22x_boot_state_native::{encode_count, parse_count, Error, Result};
use a22x_platform_native::Root;
use files::{Directory, FileCounter, Kind};

#[cfg(test)]
mod tests;
#[cfg(not(test))]
use files::Changes;
#[cfg(test)]
use tests::Changes;

fn check(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Error::CountChanged)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Fresh,
    Incremented,
    Synced,
    Reset,
    Failed,
}

/// Owns the exclusive locks until dropped. Every failed step consumes the
/// current permission, even if a system call could have changed the file.
/// Make `var/lib/a22x-modem/attempts` with the value 0 when it is missing.
/// Returns true when it was made. An existing file is never touched: a bad one
/// is refused later by `Attempts::open`, as before. The file appears whole or
/// not at all (written unnamed, then linked), so a reader started at the same
/// moment never sees it empty.
pub fn prepare(root: &Root) -> Result<bool> {
    files::prepare(root)
}

pub struct Attempts {
    directory: Directory,
    counter: FileCounter,
    charging: Option<FileCounter>,
    last: Option<u8>,
    phase: Phase,
    changes: Changes,
}
impl Attempts {
    pub fn open(root: &Root) -> Result<Self> {
        Self::acquire(Directory::open(root)?)
    }
    fn acquire(directory: Directory) -> Result<Self> {
        let counter = FileCounter::lock(&directory, Kind::Attempts)?.ok_or(Error::Count)?;
        parse_count(&counter.value)?;
        let charging = FileCounter::lock(&directory, Kind::Charging)?;
        let attempts = Self {
            directory,
            counter,
            charging,
            last: None,
            phase: Phase::Fresh,
            changes: Changes::default(),
        };
        attempts.check_charging()?;
        attempts.counter.current(&attempts.directory)?;
        Ok(attempts)
    }

    fn check_charging(&self) -> Result<()> {
        match &self.charging {
            None => check(self.directory.named(Kind::Charging)?.is_none()),
            Some(file) => {
                let data = file.current(&self.directory)?;
                let body = data.strip_suffix(b"\n").unwrap_or(&data);
                let text = std::str::from_utf8(body).map_err(|_| Error::Count)?;
                if text.parse::<u32>().is_ok_and(|n| n.to_string() == text) {
                    Ok(())
                } else {
                    Err(Error::Count)
                }
            }
        }
    }

    pub fn read(&mut self) -> Result<u8> {
        let previous = std::mem::replace(&mut self.phase, Phase::Failed);
        self.last = None;
        check(previous != Phase::Failed)?;
        let raw = self.counter.current(&self.directory)?;
        let value = parse_count(&raw)?;
        self.phase = previous;
        self.last = Some(value);
        Ok(value)
    }

    /// The increment consumes the latest successful read. Only a later
    /// synchronized, freshly read increment may be cleared by supervision.
    pub fn write(&mut self, value: u8) -> Result<()> {
        let previous = std::mem::replace(&mut self.phase, Phase::Failed);
        let expected = self.last.take().ok_or(Error::CountChanged)?;
        let digit = encode_count(value)?;
        let next = match previous {
            Phase::Fresh if value == expected + 1 => {
                self.check_charging()?;
                Phase::Incremented
            }
            Phase::Synced if expected > 0 && value == 0 => Phase::Reset,
            _ => return Err(Error::CountChanged),
        };
        check(parse_count(&self.counter.current(&self.directory)?)? == expected)?;
        self.counter
            .replace(&self.directory, &digit, &mut self.changes)?;
        check(parse_count(&self.counter.current(&self.directory)?)? == value)?;
        if next == Phase::Reset {
            self.counter.persist(&self.directory, &mut self.changes)?;
        }
        self.phase = next;
        Ok(())
    }

    /// The modem ran and was stopped on purpose: this start was not a failure.
    pub fn forgive(&mut self) -> Result<()> {
        let previous = std::mem::replace(&mut self.phase, Phase::Failed);
        self.last = None;
        check(previous == Phase::Fresh)?;
        if parse_count(&self.counter.current(&self.directory)?)? != 0 {
            self.counter
                .replace(&self.directory, &encode_count(0)?, &mut self.changes)?;
            self.counter.persist(&self.directory, &mut self.changes)?;
        }
        self.phase = Phase::Reset;
        Ok(())
    }

    /// Durability boundary before the boot-state owner may prepare or activate.
    /// The optional charging counter is validated again and cleared once.
    pub fn sync(&mut self) -> Result<()> {
        let previous = std::mem::replace(&mut self.phase, Phase::Failed);
        self.last = None;
        check(previous == Phase::Incremented)?;
        self.counter.persist(&self.directory, &mut self.changes)?;
        self.check_charging()?;
        if let Some(charge) = &mut self.charging {
            let bytes = if charge.value.ends_with(b"\n") {
                b"0\n".as_slice()
            } else {
                b"0"
            };
            charge.replace(&self.directory, bytes, &mut self.changes)?;
            charge.persist(&self.directory, &mut self.changes)?;
        }
        self.changes.global()?;
        self.counter.current(&self.directory)?;
        self.check_charging()?;
        self.phase = Phase::Synced;
        Ok(())
    }
}
