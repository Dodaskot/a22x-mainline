// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{descriptor, Error, Slot};
use std::fs::File;
use std::io::{self, Read};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    State,
    SimStatus,
    Sim2,
    Sec,
    Sms,
    Voice,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileName {
    State,
    SimStatus,
    Sim2,
    Sec,
    Inbox2,
    Inbox,
    Calls,
    Calls1,
    HomeRequest,
    Apn,
}

impl FileName {
    pub const fn directory(self) -> &'static str {
        match self {
            Self::SimStatus => "a22x_ccci_runtime_probe",
            _ => "a22x_sms",
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::State => "state",
            Self::SimStatus => "sim-card-status",
            Self::Sim2 => "sim2_v2",
            Self::Sec => "sec",
            Self::Inbox2 => "inbox2",
            Self::Inbox => "inbox",
            Self::Calls => "calls",
            Self::Calls1 => "calls1",
            Self::HomeRequest => "home_request_v1",
            Self::Apn => "apn",
        }
    }
}

impl Source {
    pub const fn file_name(self, slot: Slot) -> FileName {
        match self {
            Self::State => FileName::State,
            Self::SimStatus => FileName::SimStatus,
            Self::Sim2 => FileName::Sim2,
            Self::Sec => FileName::Sec,
            Self::Sms => FileName::Inbox2,
            Self::Voice => match slot {
                Slot::One => FileName::Calls,
                Slot::Two => FileName::Calls1,
            },
        }
    }

    pub const fn limit(self) -> usize {
        match self {
            Self::State => a22x_telephony::passive::MAX_STATE,
            Self::SimStatus | Self::Sim2 => a22x_telephony::registration::MAX_RECORD,
            Self::Sec | Self::Voice => a22x_mm_core::events::MAX_BYTES,
            // sms_store::MAX_SNAPSHOT, without enabling the optional store.
            Self::Sms => 16 * (10 + 3 + 261 * 2 + 1),
        }
    }
}

pub(super) fn read(file: &mut File, buf: &mut [u8]) -> Result<usize, Error> {
    let mut used = 0;
    loop {
        // seq_file cannot be sized via fstat. Probe one byte at capacity so
        // an exact fit succeeds, while a truncated snapshot is never returned.
        let result = if used == buf.len() {
            file.read(&mut [0])
        } else {
            file.read(&mut buf[used..])
        };
        match result {
            Ok(0) => return Ok(used),
            Ok(_) if used == buf.len() => return Err(Error::TooMany),
            Ok(n) => used += n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Err(Error::InProgress),
            Err(_) => return Err(Error::Aborted),
        }
    }
}

/// Read from a fresh descriptor, including the initial pre-bind state probes.
/// MM checks provenance and chooses the node. Content parsing and cursors
/// belong to the consumers. Only the successful prefix is valid.
pub fn read_source(class: Source, mut file: File, buf: &mut [u8]) -> Result<usize, Error> {
    descriptor::check(&mut file, false)?;
    let len = buf.len().min(class.limit());
    if len == 0 {
        return Err(Error::InvalidArgs);
    }
    let buf = &mut buf[..len];
    let result = read(&mut file, buf);
    if result.is_err() {
        buf.fill(0);
    }
    result
}
