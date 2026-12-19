//! Single outstanding transaction in the lifetime of one private fixture.
//! The record is deliberately insufficient to replay a request. It contains
//! neither subscriber content nor executable operations or access details.
use a22x_telephony::{
    backend::{Action, Ticket},
    subscription::{Binding, Slot},
    Error,
};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"A22XTX01";
const SIZE: usize = 38;
type Record = [u8; SIZE];

fn checksum(input: &[u8]) -> u32 {
    // CRC-32/ISO-HDLC detects unintended changes, not malicious tampering.
    let mut crc = !0u32;
    for byte in input {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let bit = crc & 1;
            crc >>= 1;
            if bit != 0 {
                crc ^= 0xedb88320;
            }
        }
    }
    !crc
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Receipt {
    pub object: u64,
    pub serial: u64,
    pub owner: Binding,
    pub action: Action,
}

impl From<Ticket> for Receipt {
    fn from(ticket: Ticket) -> Self {
        Self {
            object: ticket.object().raw(),
            serial: ticket.serial(),
            owner: ticket.owner(),
            action: ticket.action(),
        }
    }
}

impl Receipt {
    fn encode(self) -> Record {
        let mut bytes = [0; SIZE];
        bytes[..8].copy_from_slice(MAGIC);
        bytes[8..16].copy_from_slice(&self.object.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.serial.to_le_bytes());
        bytes[24..32].copy_from_slice(&self.owner.generation.to_le_bytes());
        bytes[32] = self.owner.slot.number();
        bytes[33] = match self.action {
            Action::Start => 1,
            Action::Answer => 2,
            Action::Hangup => 3,
            Action::Send => 4,
        };
        let crc = checksum(&bytes[..34]);
        bytes[34..].copy_from_slice(&crc.to_le_bytes());
        bytes
    }

    fn decode(bytes: Record) -> Option<Self> {
        if &bytes[..8] != MAGIC || bytes[34..] != checksum(&bytes[..34]).to_le_bytes() {
            return None;
        }
        let object = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
        let serial = u64::from_le_bytes(bytes[16..24].try_into().ok()?);
        let generation = u64::from_le_bytes(bytes[24..32].try_into().ok()?);
        if object >> 32 == 0
            || object >> 32 != serial >> 32
            || object as u32 == 0
            || serial as u32 == 0
            || generation == 0
        {
            return None;
        }
        Some(Self {
            object,
            serial,
            owner: Binding {
                slot: Slot::try_from(bytes[32]).ok()?,
                generation,
            },
            action: match bytes[33] {
                1 => Action::Start,
                2 => Action::Answer,
                3 => Action::Hangup,
                4 => Action::Send,
                _ => return None,
            },
        })
    }
}

/// A single owner holds all bus names throughout every mutation. No second
/// process may use this directory as its own bus. Never overwrite a record,
/// even on error or after receiving an acknowledgement with a different ID.
pub struct Journal {
    path: PathBuf,
    directory: File,
    current: Option<Receipt>,
    failed: bool,
}

impl Journal {
    pub fn open(dir: &Path) -> io::Result<Self> {
        let mut journal = Self {
            path: dir.join("transaction.v1"),
            directory: File::open(dir)?,
            current: None,
            failed: false,
        };
        journal.current = journal.read()?;
        Ok(journal)
    }

    fn read(&self) -> io::Result<Option<Receipt>> {
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "invalid transaction record");
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.mode() & 0o7777 != 0o600
            || meta.uid() != self.directory.metadata()?.uid()
            || meta.len() != SIZE as u64
        {
            return Err(bad());
        }
        let mut bytes = [0; SIZE];
        file.read_exact(&mut bytes)?;
        Receipt::decode(bytes).map(Some).ok_or_else(bad)
    }

    pub fn outstanding(&self) -> Option<Receipt> {
        self.current
    }

    pub fn ready(&self) -> Result<(), Error> {
        if self.failed {
            return Err(Error::Protocol);
        }
        if self.current.is_some() {
            return Err(Error::InProgress);
        }
        Ok(())
    }

    pub fn prepare(&mut self, ticket: Ticket) -> Result<(), Error> {
        self.ready()?;
        self.failed = true;
        let pending = Receipt::from(ticket);
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&self.path)
            .map_err(|_| Error::Protocol)?;
        file.write_all(&pending.encode())
            .and_then(|_| file.sync_all())
            .and_then(|_| self.directory.sync_all())
            .map_err(|_| Error::Protocol)?;
        if self.read().map_err(|_| Error::Protocol)? != Some(pending) {
            return Err(Error::Protocol);
        }
        self.current = Some(pending);
        self.failed = false;
        Ok(())
    }

    pub fn settle(&mut self, receipt: Receipt) -> Result<(), Error> {
        if self.failed {
            return Err(Error::Protocol);
        }
        if self.current != Some(receipt) {
            return Err(Error::Stale);
        }
        self.failed = true;
        if self.read().map_err(|_| Error::Protocol)? != self.current {
            return Err(Error::Protocol);
        }
        fs::remove_file(&self.path)
            .and_then(|_| self.directory.sync_all())
            .map_err(|_| Error::Protocol)?;
        self.current = None;
        self.failed = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verify_format_and_single_bit_damage() {
        assert_eq!(checksum(b"123456789"), 0xcbf43926);
        for action in [Action::Start, Action::Answer, Action::Hangup, Action::Send] {
            let receipt = Receipt {
                object: (7 << 32) + 1,
                serial: (7 << 32) + 3,
                owner: Binding {
                    slot: Slot::Two,
                    generation: 42,
                },
                action,
            };
            let bytes = receipt.encode();
            assert_eq!(Receipt::decode(bytes), Some(receipt));
            for bit in 0..(SIZE * 8) {
                let mut damaged = bytes;
                damaged[bit / 8] ^= 1 << (bit % 8);
                assert!(Receipt::decode(damaged).is_none());
            }
        }
    }
}
