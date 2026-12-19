// SPDX-License-Identifier: GPL-2.0-or-later
//! The owner supplies a fresh, already opened handle for each transaction.
//! This module has no paths. The only outgoing bytes are diagnostic reads.
use crate::{CardKey, Error, Mode, Note, Observation, Query, Reading, Slot};
use std::io::{self, Read, Write};

pub(crate) const WINDOW_NS: u64 = 4_000_000_000;
pub(crate) const POLL_NS: u64 = 60_000_000;
// n084-io::command::validate_secondary limits the age at submission.
// The longer reply window never permits dispatching an old request.
const SUBMIT_NS: u64 = 500_000_000;

type TimedReading = (u64, Reading);

/// The offer is specific to one endpoint. Open using CLOEXEC and NOFOLLOW
/// and report the full file mode, including the type, from that same handle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Endpoint {
    Request,
    Response,
}

pub struct Opened<T> {
    pub handle: T,
    pub endpoint: Endpoint,
    pub uid: u32,
    pub mode: u32,
    pub no_follow: bool,
    pub close_on_exec: bool,
}

impl<T> Opened<T> {
    pub fn checked(self, expected: Endpoint) -> Result<T, Error> {
        let mode = match expected {
            Endpoint::Request => 0o100200,
            Endpoint::Response => 0o100400,
        };
        if self.endpoint != expected
            || self.uid != 0
            || self.mode != mode
            || !self.no_follow
            || !self.close_on_exec
        {
            return Err(Error::Rejected);
        }
        Ok(self.handle)
    }
}

/// Synchronous, bounded operations on the MM owner's synthetic or supplied
/// handles. The state machine controls the read sequence and all deadlines.
pub trait Port {
    type Handle: Read + Write;
    fn open(&mut self, endpoint: Endpoint) -> io::Result<Opened<Self::Handle>>;
    fn crosscheck(&mut self) -> Option<Observation>;
    fn boottime_ns(&self) -> u64;
    /// Optional sink for fixed operation classes only.
    fn note(&mut self, _note: Note) {}
}

/// Receipt classes. The two attestation classes only describe past results.
/// There is no encoder for changing a setting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Kind {
    Facility = 1,
    Circuit = 2,
    Packet = 3,
    Disabled = 4,
    Enabled = 5,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Receipt {
    Pending,
    Domain { observed_ns: u64, reg: u8, act: u8 },
    Facility { observed_ns: u64, enabled: bool },
    Acknowledged { observed_ns: u64 },
}

const COLUMNS: [&str; 13] = [
    "version",
    "channel",
    "run_ns",
    "epoch",
    "card_event",
    "issued",
    "op",
    "phase",
    "observed",
    "enabled",
    "reg",
    "act",
    "fenced",
];

fn decimal(word: &str) -> Option<i128> {
    if word == "-1" {
        return Some(-1);
    }
    if !(1..=20).contains(&word.len())
        || word.len() > 1 && word.starts_with('0')
        || !word.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    word.parse().ok()
}

impl Receipt {
    /// Parse one complete record. A pending observation permits another
    /// passive read within the original deadline, never a repeated submission.
    pub fn parse(
        raw: &[u8],
        key: CardKey,
        issued_ns: u64,
        kind: Kind,
        now_ns: u64,
    ) -> Result<Self, Error> {
        if now_ns.checked_sub(issued_ns).is_none_or(|d| d >= WINDOW_NS) {
            return Err(Error::Timeout);
        }
        let invalid = Error::Protocol;
        if raw.len() > 512 || !raw.is_ascii() {
            return Err(invalid);
        }
        let mut words = std::str::from_utf8(raw)
            .map_err(|_| invalid)?
            .strip_suffix('\n')
            .ok_or(invalid)?
            .split(' ');
        let mut fields = [0; 13];
        for (out, name) in fields.iter_mut().zip(COLUMNS) {
            let (field, value) = words
                .next()
                .and_then(|s| s.split_once('='))
                .ok_or(invalid)?;
            if field != name {
                return Err(invalid);
            }
            *out = decimal(value).ok_or(invalid)?;
        }
        let [version, channel, run, epoch, card, issued, op, phase, observed, enabled, reg, act, fenced] =
            fields;
        if words.next().is_some()
            || version != 1
            || channel != 195
            || run != i128::from(key.run_ns)
            || epoch != i128::from(key.epoch)
            || card != i128::from(key.card_event)
            || issued != i128::from(issued_ns)
            || op != kind as i128
            || !matches!(fenced, 0 | 1)
        {
            return Err(invalid);
        }
        if phase == 1 && (observed, enabled, reg, act) == (0, -1, -1, -1) {
            return Ok(Self::Pending);
        }
        let observed_ns = u64::try_from(observed).map_err(|_| invalid)?;
        if phase != 2 || !(issued_ns..=now_ns).contains(&observed_ns) {
            return Err(invalid);
        }
        match (kind, enabled, reg, act, fenced) {
            (Kind::Facility, 0 | 1, -1, -1, 0) => Ok(Self::Facility {
                observed_ns,
                enabled: enabled == 1,
            }),
            (Kind::Packet | Kind::Circuit, -1, 0..=255, 0..=255, 0) => Ok(Self::Domain {
                observed_ns,
                reg: reg as u8,
                act: act as u8,
            }),
            (Kind::Disabled | Kind::Enabled, -1, -1, -1, 1) => {
                Ok(Self::Acknowledged { observed_ns })
            }
            _ => Err(invalid),
        }
    }
}

impl Query {
    fn timely(self, now: u64) -> Result<(), Error> {
        if (self.issued_ns..self.deadline_ns).contains(&now) {
            Ok(())
        } else {
            Err(Error::Timeout)
        }
    }

    fn diagnostic(self) -> Result<(CardKey, Kind), Error> {
        if self.binding.slot != Slot::Two {
            return Err(Error::WrongState);
        }
        let kind = match self.mode {
            Mode::Packet => Kind::Packet,
            Mode::Circuit => Kind::Circuit,
            Mode::Facility | Mode::Check | Mode::Readback => Kind::Facility,
            Mode::Primary => return Err(Error::Unsupported),
        };
        let key = self.key.ok_or(Error::WrongState)?;
        if matches!(self.owner_epoch, 0 | u32::MAX)
            || [
                self.binding.generation,
                self.serial,
                key.run_ns,
                key.epoch,
                key.card_event,
                self.issued_ns,
                self.deadline_ns,
            ]
            .into_iter()
            .any(|v| matches!(v, 0 | u64::MAX))
            || key.card_event < key.epoch
            || self.issued_ns < key.run_ns
            || self.issued_ns.checked_add(WINDOW_NS) != Some(self.deadline_ns)
        {
            return Err(Error::Stale);
        }
        Ok((key, kind))
    }

    /// Both the MM startup and the passive monitor use this one encoder.
    /// The fixed final zero is mandatory. No change operation has a frame.
    pub(crate) fn packet(self) -> Result<crate::start::Request, Error> {
        let (key, kind) = self.diagnostic()?;
        let mut request = crate::start::Encoded {
            query: self,
            bytes: [0; 56],
        };
        let words = [
            1,
            key.run_ns,
            key.epoch,
            key.card_event,
            self.issued_ns,
            kind as u64,
            0,
        ];
        for (out, word) in request.bytes.as_chunks_mut::<8>().0.iter_mut().zip(words) {
            out.copy_from_slice(&word.to_le_bytes());
        }
        Ok(crate::start::Request(request))
    }

    // Keep the last pre-write clock as the floor for the completion.
    pub(crate) fn send(self, port: &mut impl Port) -> Result<u64, Error> {
        let (_, kind) = self.diagnostic()?;
        let request = self.packet()?;
        let before = port.boottime_ns();
        self.submittable(before)?;
        port.note(Note::Start(kind));
        let mut handle = port
            .open(Endpoint::Request)
            .map_err(|_| Error::Aborted)?
            .checked(Endpoint::Request)?;
        let opened = port.boottime_ns();
        if opened < before {
            return Err(Error::Stale);
        }
        self.submittable(opened)?;
        match handle.write(&request.bytes) {
            Ok(56) => Ok(opened),
            _ => Err(Error::Aborted),
        }
    }

    fn submittable(self, now: u64) -> Result<(), Error> {
        if now.checked_sub(self.issued_ns).ok_or(Error::Stale)? >= SUBMIT_NS {
            return Err(Error::Timeout);
        }
        Ok(())
    }

    pub(crate) fn receipt(self, row: &[u8], now_ns: u64) -> Result<Receipt, Error> {
        let (key, kind) = self.diagnostic()?;
        // Even a pending row carrying a fence cannot advance or prolong
        // a read-only exchange. The generic parser also supports history.
        if !row.ends_with(b" fenced=0\n") {
            return Err(Error::Protocol);
        }
        Receipt::parse(row, key, self.issued_ns, kind, now_ns)
    }

    // A pending row also carries the local completion time. The owner's
    // second card check must finish at or after this read.
    pub(crate) fn receive(
        self,
        port: &mut impl Port,
        floor_ns: u64,
    ) -> Result<(u64, Option<TimedReading>), Error> {
        let (_, kind) = self.diagnostic()?;
        let before = port.boottime_ns();
        if before < floor_ns {
            return Err(Error::Stale);
        }
        self.timely(before)?;
        let mut raw = [0; 513];
        let mut handle = port
            .open(Endpoint::Response)
            .map_err(|_| Error::Aborted)?
            .checked(Endpoint::Response)?;
        let opened = port.boottime_ns();
        self.timely(opened)?;
        if opened < before {
            return Err(Error::Stale);
        }
        let size = handle.read(&mut raw).map_err(|_| Error::Aborted)?;
        drop(handle);
        let now_ns = port.boottime_ns();
        if now_ns < opened {
            return Err(Error::Stale);
        }
        let row = raw.get(..size).ok_or(Error::Protocol)?;
        let reading = match self.receipt(row, now_ns)? {
            Receipt::Pending => None,
            Receipt::Domain {
                observed_ns,
                reg,
                act,
            } => {
                port.note(Note::Reply(kind, Some((reg, act))));
                Some((
                    observed_ns,
                    if kind == Kind::Packet {
                        Reading::Packet { reg, act }
                    } else {
                        Reading::Circuit { reg, act }
                    },
                ))
            }
            Receipt::Facility {
                observed_ns,
                enabled,
            } => {
                port.note(Note::Reply(kind, None));
                Some((observed_ns, Reading::Facility(enabled)))
            }
            Receipt::Acknowledged { .. } => return Err(Error::Protocol),
        };
        Ok((now_ns, reading))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Binding;

    #[test]
    fn only_a_current_owner_can_encode_the_three_read_shapes() {
        let key = CardKey {
            run_ns: 7,
            epoch: 2,
            card_event: 4,
        };
        let good = Query {
            binding: Binding {
                slot: Slot::Two,
                generation: 1,
            },
            owner_epoch: 2,
            serial: 3,
            mode: Mode::Packet,
            key: Some(key),
            issued_ns: 8,
            deadline_ns: 8 + WINDOW_NS,
        };
        for (mode, op) in [
            (Mode::Packet, 3u64),
            (Mode::Circuit, 2),
            (Mode::Facility, 1),
            (Mode::Check, 1),
            (Mode::Readback, 1),
        ] {
            let q = Query { mode, ..good };
            let packet = q.packet().unwrap();
            assert!(packet.query == q);
            assert_eq!(
                packet.bytes.as_chunks::<8>().0,
                [1, 7, 2, 4, 8, op, 0].map(u64::to_le_bytes)
            );
        }
        for index in 0..15 {
            let mut bad = good;
            match index {
                0 => bad.binding.slot = Slot::One,
                1 => bad.binding.generation = u64::MAX,
                2 => bad.owner_epoch = u32::MAX,
                3 => bad.serial = 0,
                4 => bad.serial = u64::MAX,
                5 => bad.mode = Mode::Primary,
                6 => bad.key = None,
                7 => bad.key.as_mut().unwrap().run_ns = 0,
                8 => bad.key.as_mut().unwrap().epoch = 0,
                9 => bad.key.as_mut().unwrap().card_event = 1,
                10 => bad.key.as_mut().unwrap().card_event = u64::MAX,
                11 => bad.key.as_mut().unwrap().run_ns = 9,
                12 => bad.issued_ns = 0,
                13 => bad.deadline_ns -= 1,
                _ => bad.deadline_ns += 1,
            }
            assert!(bad.packet().is_err(), "{index}");
        }
    }
}
