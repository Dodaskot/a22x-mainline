//! Versioned, fixed-width receipt journal. No message bodies, identities,
//! channel configuration, network digits or user paths are retained here.
use crate::{Binding, Error, Outcome, Result, Slot};
use a22x_cb_core::Receipt;
use std::collections::VecDeque;

const MAGIC: &[u8; 8] = b"A22CB001";
const HEADER: usize = 80;
const RECORD: usize = 32;
const MAX_SEEN: usize = 256;
const MAX_OPEN: usize = 256;
const AGE_NS: u64 = 86_400_000_000_000;
pub(crate) const MAX_BYTES: usize = HEADER + RECORD * (MAX_SEEN + MAX_OPEN) + 4;

#[derive(Clone, Copy, Eq, PartialEq)]
#[repr(u8)]
enum Status {
    Reserved = 1,
    Confirmed,
    Rejected,
    Unknown,
}

struct Entry {
    serial: u64,
    receipt: Receipt,
    status: Status,
}

#[derive(Default)]
pub(crate) struct Book {
    run_ns: u64,
    card_event: u64,
    serial: u64,
    stamp: u64,
    pub dedicated: bool,
    pub after_ns: u64,
    pub config: Option<(Binding, u64)>,
    entries: VecDeque<Entry>,
}

// Detect truncation or accidental corruption, independent of file permissions.
fn crc32(bytes: &[u8]) -> u32 {
    let mut value = u32::MAX;
    for &byte in bytes {
        value ^= u32::from(byte);
        for _ in 0..8 {
            value = (value >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(value & 1));
        }
    }
    !value
}

fn owner(generation: u64) -> Result<Binding> {
    if generation == 0 {
        return Err(Error::Protocol);
    }
    Ok(Binding {
        slot: Slot::One,
        generation,
    })
}

fn valid_scope(run_ns: u64, card_event: u64, now_ns: u64) -> bool {
    run_ns > 0 && run_ns <= now_ns && (1..=u64::from(u32::MAX)).contains(&card_event)
}

impl Book {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if !(HEADER + 4..=MAX_BYTES).contains(&bytes.len()) || !bytes.starts_with(MAGIC) {
            return Err(Error::Protocol);
        }
        let (body, checksum) = bytes.split_at(bytes.len() - 4);
        if crc32(body).to_le_bytes() != checksum {
            return Err(Error::Protocol);
        }
        let word = |offset: usize| u64::from_le_bytes(body[offset..offset + 8].try_into().unwrap());
        let (run_ns, card_event, serial, stamp, after_ns) =
            (word(8), word(16), word(24), word(32), word(40));
        let config = match (word(48), word(56)) {
            (0, 0) => None,
            (_, 0) => return Err(Error::Protocol),
            (generation, tag) => Some((owner(generation)?, tag)),
        };
        let (flags, count) = (word(64), word(72));
        let (records, tail) = body[HEADER..].as_chunks::<RECORD>();
        if !valid_scope(run_ns, card_event, stamp)
            || after_ns > stamp
            || flags > 1
            || count != records.len() as u64
            || !tail.is_empty()
        {
            return Err(Error::Protocol);
        }
        let mut entries = VecDeque::with_capacity(records.len());
        let (mut prev_serial, mut prev_time, mut reserved) = (0, run_ns, 0);
        for raw in records {
            let tag = u64::from_le_bytes(raw[..8].try_into().unwrap());
            let generation = u64::from_le_bytes(raw[8..16].try_into().unwrap());
            let delivered_ns = u64::from_le_bytes(raw[16..24].try_into().unwrap());
            let message_serial = u16::from_le_bytes([raw[24], raw[25]]);
            let channel = u16::from_le_bytes([raw[26], raw[27]]);
            let status = match raw[28] {
                1 => {
                    reserved += 1;
                    Status::Reserved
                }
                2 => Status::Confirmed,
                3 => Status::Rejected,
                4 => Status::Unknown,
                _ => return Err(Error::Protocol),
            };
            if tag <= prev_serial
                || tag > serial
                || delivered_ns < prev_time
                || delivered_ns > stamp
                || raw[29..] != [0; 3]
                || reserved > MAX_OPEN
            {
                return Err(Error::Protocol);
            }
            entries.push_back(Entry {
                serial: tag,
                receipt: Receipt {
                    owner: owner(generation)?,
                    serial: message_serial,
                    channel,
                    delivered_ns,
                },
                status,
            });
            prev_serial = tag;
            prev_time = delivered_ns;
        }
        Ok(Self {
            run_ns,
            card_event,
            serial,
            stamp,
            dedicated: flags == 1,
            after_ns,
            config,
            entries,
        })
    }

    pub fn encode(&mut self, now_ns: u64) -> Vec<u8> {
        self.stamp = now_ns;
        let mut bytes = Vec::with_capacity(HEADER + RECORD * self.entries.len() + 4);
        let (generation, tag) = self.config.map_or((0, 0), |(b, s)| (b.generation, s));
        bytes.extend_from_slice(MAGIC);
        for num in [
            self.run_ns,
            self.card_event,
            self.serial,
            self.stamp,
            self.after_ns,
            generation,
            tag,
            u64::from(self.dedicated),
            self.entries.len() as u64,
        ] {
            bytes.extend_from_slice(&num.to_le_bytes());
        }
        for item in &self.entries {
            let r = item.receipt;
            for num in [item.serial, r.owner.generation, r.delivered_ns] {
                bytes.extend_from_slice(&num.to_le_bytes());
            }
            bytes.extend_from_slice(&r.serial.to_le_bytes());
            bytes.extend_from_slice(&r.channel.to_le_bytes());
            bytes.extend_from_slice(&[item.status as u8, 0, 0, 0]);
        }
        bytes.extend_from_slice(&crc32(&bytes).to_le_bytes());
        bytes
    }

    // Retain the same 24-hour / 256-completion FIFO as D11. A live callback
    // must still find its own reservation if it arrives after FIFO eviction.
    fn trim(&mut self, now: u64) {
        let skip = self.entries.len().saturating_sub(MAX_SEEN);
        let mut index = 0;
        self.entries.retain(|entry| {
            let keep = index >= skip && now - entry.receipt.delivered_ns < AGE_NS;
            index += 1;
            keep || entry.status == Status::Reserved
        });
    }

    pub fn resume(
        &mut self,
        binding: Binding,
        run_ns: u64,
        card_event: u64,
        now: u64,
    ) -> Result<Vec<Receipt>> {
        if !valid_scope(run_ns, card_event, now) {
            return Err(Error::InvalidArgs);
        }
        if self.run_ns == run_ns && (now < self.stamp || card_event < self.card_event) {
            return Err(Error::Stale);
        }
        if self.run_ns != run_ns {
            self.dedicated = false;
            self.after_ns = 0;
        }
        if (self.run_ns, self.card_event) != (run_ns, card_event) {
            self.entries.clear();
        }
        self.run_ns = run_ns;
        self.card_event = card_event;
        // A crash cannot prove which effects reached the helper. These are
        // tombstones for deduplication, never jobs for a new owner to run.
        self.abandon();
        self.trim(now);
        Ok(self
            .entries
            .iter()
            .map(|e| Receipt {
                owner: binding,
                ..e.receipt
            })
            .collect())
    }

    pub fn abandon(&mut self) {
        for entry in &mut self.entries {
            if entry.status == Status::Reserved {
                entry.status = Status::Unknown;
            }
        }
    }

    pub fn reserve(&mut self, receipt: Receipt) -> Result<u64> {
        if self
            .entries
            .iter()
            .filter(|e| e.status == Status::Reserved)
            .count()
            >= MAX_OPEN
        {
            return Err(Error::TooMany);
        }
        self.serial = self.serial.checked_add(1).ok_or(Error::TooMany)?;
        self.entries.push_back(Entry {
            serial: self.serial,
            receipt,
            status: Status::Reserved,
        });
        self.trim(receipt.delivered_ns);
        Ok(self.serial)
    }

    pub fn reservation(&self, binding: Binding, serial: u64) -> Result<Receipt> {
        self.entries
            .iter()
            .find(|e| {
                e.serial == serial && e.receipt.owner == binding && e.status == Status::Reserved
            })
            .map(|e| e.receipt)
            .ok_or(Error::Stale)
    }

    pub fn complete(
        &mut self,
        binding: Binding,
        serial: u64,
        outcome: Outcome,
        now: u64,
    ) -> Result<()> {
        self.reservation(binding, serial)?;
        let item = self
            .entries
            .iter_mut()
            .find(|e| e.serial == serial)
            .ok_or(Error::Stale)?;
        item.status = match outcome {
            Outcome::Confirmed => Status::Confirmed,
            Outcome::Rejected => Status::Rejected,
            Outcome::Unknown => Status::Unknown,
        };
        self.trim(now);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reseal(buf: &mut [u8]) {
        let (body, check) = buf.split_at_mut(buf.len() - 4);
        check.copy_from_slice(&crc32(body).to_le_bytes());
    }

    #[test]
    fn checksum_and_consistent_metadata_are_both_required() {
        assert_eq!(crc32(b"123456789"), 0xcbf43926);
        let mut book = Book::default();
        let owner = owner(7).unwrap();
        book.resume(owner, 2, 1, 3).unwrap();
        for serial in 1..=2 {
            book.reserve(Receipt {
                owner,
                serial,
                channel: 1,
                delivered_ns: 3,
            })
            .unwrap();
        }
        let initial = book.encode(3);
        assert!(Book::decode(&initial).is_ok());
        // Valid CRC must not mask a stale epoch, malformed reservation or
        // repeated ticket. All offsets are part of the v1 binary schema.
        for (at, value) in [
            (0, 0),
            (8, 0),
            (16, 0),
            (24, 1),
            (32, 1),
            (40, 4),
            (48, 1),
            (56, 1),
            (64, 2),
            (72, 1),
            (80, 0),
            (88, 0),
            (96, 1),
            (108, 5),
            (109, 1),
            (112, 1),
            (128, 4),
        ] {
            let mut mutated = initial.clone();
            mutated[at] = value;
            reseal(&mut mutated);
            assert!(matches!(Book::decode(&mutated), Err(Error::Protocol)));
        }
        for end in 0..initial.len() {
            assert!(Book::decode(&initial[..end]).is_err());
        }
    }

    #[test]
    fn ticket_counter_never_wraps() {
        let mut book = Book {
            serial: u64::MAX,
            ..Book::default()
        };
        let r = Receipt {
            owner: owner(1).unwrap(),
            serial: 1,
            channel: 1,
            delivered_ns: 2,
        };
        assert_eq!(book.reserve(r), Err(Error::TooMany));
        assert!(book.entries.is_empty());
    }
}
