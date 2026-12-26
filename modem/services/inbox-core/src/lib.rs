//! Single-owner D18 inbox state. The caller supplies committed spool records,
//! both clock samples in nanoseconds, and the receiving subscription binding.
//! No queue, file, bus, timer or modem operations occur here.
#![forbid(unsafe_code)]
use a22x_telephony::backend::MAX_OBJECTS;
pub use a22x_telephony::{
    subscription::{Binding, Slot},
    Error,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
pub mod centre;
mod decode;
pub mod disposition;
pub mod ims_ready;
pub mod report;
pub mod sim_mail;
pub mod sim_sms;
pub use decode::{decode, decode_hex, Decoded, Group, Indication, Voicemail};

pub const PART_WAIT_NS: u64 = 1800 * 1_000_000_000;
pub const READ_WINDOW_NS: u64 = 3 * 86400 * 1_000_000_000;
// Bound retained files and recent read identities independently per SIM.
pub const MAX_FILES: usize = 8192;

/// Source suffixes are independent of outgoing preferences and bus paths.
/// None is the historical layout, displayed on SIM1 with uncertain origin.
pub fn file_slot(name: &str) -> Option<Slot> {
    if name.ends_with(".sim1.hex") {
        Some(Slot::One)
    } else if name.ends_with(".sim2.hex") {
        Some(Slot::Two)
    } else {
        None
    }
}

/// Both clocks sampled by the owner at scan time. File mtimes can precede
/// boot. Only BOOTTIME deadlines leave the library, including across suspend.
#[derive(Clone, Copy)]
pub struct Clock {
    pub boottime_ns: u64,
    pub realtime_ns: u64,
}

impl Clock {
    fn deadline(self, mtime_ns: u64, interval_ns: u64) -> u64 {
        let target = u128::from(mtime_ns) + u128::from(interval_ns);
        let remaining = target.saturating_sub(u128::from(self.realtime_ns));
        self.boottime_ns
            .saturating_add(u64::try_from(remaining).unwrap_or(u64::MAX))
    }
}

/// A decoded historical or live record carries no card generation. Merely
/// scanning a file never makes it an arrival on the currently inserted card.
pub struct Entry<'a> {
    pub name: &'a str,
    /// Filesystem mtime in CLOCK_REALTIME nanoseconds.
    pub mtime_ns: u64,
    pub message: Decoded,
}

impl<'a> Entry<'a> {
    /// Historical inspection needs no State. The caller retains the PDU.
    pub fn from_pdu(name: &'a str, mtime_ns: u64, pdu: &[u8]) -> Result<Option<Self>, Error> {
        let Some(message) = decode(pdu)? else {
            return Ok(None);
        };
        let record = Entry {
            name,
            mtime_ns,
            message,
        };
        record.source()?;
        Ok(Some(record))
    }

    pub fn source(&self) -> Result<Option<Slot>, Error> {
        let slot = file_slot(self.name);
        let suffix = match slot {
            Some(Slot::One) => ".sim1.hex",
            Some(Slot::Two) => ".sim2.hex",
            None => ".hex",
        };
        let stem = self.name.strip_suffix(suffix).ok_or(Error::InvalidArgs)?;
        if stem.is_empty()
            || self.name.len() > 255
            || !stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Error::InvalidArgs);
        }
        Ok(slot)
    }

    fn check(&self, owner: Binding) -> Result<(), Error> {
        if self.source()?.unwrap_or(Slot::One) != owner.slot {
            return Err(Error::Stale);
        }
        let m = &self.message;
        if m.sender.len() > 256
            || m.sender.chars().any(char::is_control)
            || m.text.contains('\0')
            || m.text.len() > 255 * 4
            || m.timestamp.len() != 25
            || m.binary.as_deref().is_some_and(|b| b.len() > 255)
            || m.ports.len() > 127
            || m.ports
                .iter()
                .any(|(id, b)| !matches!(id, 4 | 5) || b.len() > 255)
            || m.ports.iter().map(|(_, b)| b.len() + 2).sum::<usize>() > 255
            || m.group.is_some_and(|g| {
                g.index == 0
                    || g.index > g.total
                    || !matches!(g.reference, 0..=255 | 0x10000..=0x1ffff)
            })
        {
            return Err(Error::Protocol);
        }
        Ok(())
    }
}

pub struct Delivery {
    /// Monotonic incoming sequence, independent of the public object path.
    pub id: u64,
    pub owner: Binding,
    pub files: Vec<String>,
    pub sender: String,
    pub text: String,
    pub timestamp: String,
    pub unattributed: bool,
    pub missing: u8,
    /// PID 0x41..=0x47 of the first part: replaces an earlier message of
    /// the same sender and PID.
    pub replace: Option<u8>,
    /// Octets of an 8-bit data SMS, in part order.
    pub binary: Option<Vec<u8>>,
    /// TS 23.038 message class 0..=3 of the first part, when the DCS has one.
    pub class: Option<u8>,
}

#[must_use]
pub enum Update {
    /// This file already belongs to an active object or assembly.
    Known,
    /// Another copy of a known message. Archive this file without publishing.
    Duplicate,
    /// Call drain after processing all records in modification time order.
    Pending,
    Received(Delivery),
}

#[derive(Default)]
#[must_use]
pub struct Retired {
    /// Previous binding required when the archive completes asynchronously.
    pub owner: Option<Binding>,
    /// Local delivery IDs the adapter must withdraw.
    pub ids: Vec<u64>,
    /// Both visible and unfinished records remain on disk for their old owner.
    pub files: Vec<String>,
}

struct Part {
    name: String,
    message: Arc<Decoded>,
}

struct Series {
    owner: Binding,
    group: Group,
    parts: BTreeMap<u8, Part>,
    due_ns: u64,
}

impl Series {
    fn matches(&self, owner: Binding, message: &Decoded, g: Group) -> bool {
        let first = &self
            .parts
            .first_key_value()
            .expect("nonempty series")
            .1
            .message;
        self.owner == owner
            && self.group.reference == g.reference
            && self.group.total == g.total
            && first.sender == message.sender
            && first.pid == message.pid
            && first.dcs == message.dcs
            && first.ports == message.ports
    }

    fn deadline(&self) -> Option<u64> {
        if self.parts.len() == usize::from(self.group.total) {
            Some(0)
        } else {
            // D18 uses strictly more than 1800 seconds since the latest part.
            Some(self.due_ns)
        }
    }

    fn assemble(self) -> Delivery {
        let mut files = Vec::with_capacity(self.parts.len());
        let mut text = String::new();
        let mut unattributed = false;
        let mut binary: Option<Vec<u8>> = None;
        let mut next = 1u16;
        let total = self.group.total;
        let first = &self
            .parts
            .first_key_value()
            .expect("nonempty series")
            .1
            .message;
        let sender = first.sender.clone();
        let timestamp = first.timestamp.clone();
        let replace = disposition::classify(first).replace;
        let class = disposition::message_class(first.dcs);
        for (index, part) in self.parts {
            for _ in next..u16::from(index) {
                text.push_str(" […] ");
            }
            next = u16::from(index) + 1;
            text.push_str(&part.message.text);
            if let Some(octets) = part.message.binary.as_deref() {
                binary.get_or_insert_default().extend_from_slice(octets);
            }
            unattributed |= file_slot(&part.name).is_none();
            files.push(part.name);
        }
        if next <= u16::from(total) {
            text.push_str(" […]");
        }
        Delivery {
            id: 0,
            owner: self.owner,
            missing: total - files.len() as u8,
            replace,
            binary,
            class,
            files,
            sender,
            timestamp,
            text,
            unattributed,
        }
    }
}

#[derive(Default)]
struct Lane {
    generation: u64,
    active: bool,
    known: HashSet<String>,
    // Arc shares the decoded content with pending assemblies. Equality ignores
    // IPC IDs and TP-MMS but retains format and application port boundaries.
    seen: HashMap<Arc<Decoded>, (String, u64)>,
    visible: BTreeMap<u64, Vec<String>>,
    withdrawn: HashMap<String, u64>,
}

impl Lane {
    fn require(&self, owner: Binding) -> Result<(), Error> {
        if !self.active || self.generation != owner.generation {
            return Err(Error::Stale);
        }
        Ok(())
    }

    fn room(&mut self, now_ns: u64) -> Result<(), Error> {
        if self.seen.len() >= MAX_FILES {
            self.seen
                .retain(|_, (name, until)| *until >= now_ns || self.known.contains(name));
            if self.seen.len() >= MAX_FILES {
                return Err(Error::TooMany);
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct State {
    lanes: [Lane; 2],
    // Maintain first arrival order even when both slots have complete groups.
    pending: Vec<Series>,
    next_id: u64,
}

impl State {
    /// A withdrawn binding cannot be reopened at the same generation.
    pub fn bind(&mut self, owner: Binding) -> Result<Retired, Error> {
        let lane = &self.lanes[owner.slot as usize];
        if owner.generation < lane.generation
            || (owner.generation == lane.generation && !lane.active)
        {
            return Err(Error::Stale);
        }
        let old = if lane.active && owner.generation > lane.generation {
            self.interrupt(Binding {
                slot: owner.slot,
                generation: lane.generation,
            })?
        } else {
            Retired::default()
        };
        let lane = &mut self.lanes[owner.slot as usize];
        lane.generation = owner.generation;
        lane.active = true;
        Ok(old)
    }

    pub fn interrupt(&mut self, owner: Binding) -> Result<Retired, Error> {
        let lane = &mut self.lanes[owner.slot as usize];
        lane.require(owner)?;
        lane.active = false;
        self.pending.retain(|s| s.owner != owner);
        lane.seen.clear();
        let ids = std::mem::take(&mut lane.visible).into_keys().collect();
        let mut files: Vec<_> = lane.known.drain().collect();
        files.sort_unstable();
        lane.withdrawn
            .extend(files.iter().cloned().map(|name| (name, owner.generation)));
        Ok(Retired {
            owner: Some(owner),
            ids,
            files,
        })
    }

    /// Release a withdrawal fence only after the storage owner has moved
    /// the old file out of the scan. A newer scan cannot claim that file.
    pub fn archived(&mut self, previous: Binding, name: &str) -> bool {
        let retired = &mut self.lanes[previous.slot as usize].withdrawn;
        if retired.get(name) != Some(&previous.generation) {
            return false;
        }
        retired.remove(name);
        true
    }

    /// Seed history from the read directory before observing incoming files.
    pub fn remember_read(
        &mut self,
        owner: Binding,
        now: Clock,
        entry: Entry<'_>,
    ) -> Result<(), Error> {
        let lane = &mut self.lanes[owner.slot as usize];
        lane.require(owner)?;
        entry.check(owner)?;
        if lane.withdrawn.contains_key(entry.name) {
            return Err(Error::Stale);
        }
        if now.realtime_ns.saturating_sub(entry.mtime_ns) > READ_WINDOW_NS
            || entry.message.sender.is_empty()
        {
            return Ok(());
        }
        let until = now.deadline(entry.mtime_ns, READ_WINDOW_NS);
        if let Some((_, old)) = lane.seen.get_mut(&entry.message) {
            *old = (*old).max(until);
        } else {
            lane.room(now.boottime_ns)?;
            lane.seen
                .insert(Arc::new(entry.message), (entry.name.to_owned(), until));
        }
        Ok(())
    }

    /// Call after any eligible SIM1 MMS collector has declined the frame.
    /// Input must be a committed, immutable spool basename and its decoded frame.
    pub fn observe(
        &mut self,
        owner: Binding,
        now: Clock,
        entry: Entry<'_>,
    ) -> Result<Update, Error> {
        let lane = &mut self.lanes[owner.slot as usize];
        lane.require(owner)?;
        entry.check(owner)?;
        let Entry {
            name,
            mtime_ns,
            message,
        } = entry;
        if lane.withdrawn.contains_key(name) {
            return Err(Error::Stale);
        }
        if lane.known.contains(name) {
            return Ok(Update::Known);
        }
        if !message.sender.is_empty() {
            if let Some((first, until)) = lane.seen.get(&message) {
                if *until >= now.boottime_ns || lane.known.contains(first) {
                    return Ok(Update::Duplicate);
                }
            }
        }
        let group = message.group;
        let index = group.and_then(|g| {
            self.pending
                .iter()
                .position(|s| s.matches(owner, &message, g))
        });
        if let (Some(i), Some(g)) = (index, group) {
            if self.pending[i].parts.contains_key(&g.index) {
                // Incompatible copies of one index cannot prove membership.
                return Err(Error::Protocol);
            }
        } else {
            // Reserve an ID for every future completion before retaining data.
            if self
                .next_id
                .checked_add(self.pending.len() as u64 + 1)
                .is_none()
                || lane.visible.len() + self.pending.iter().filter(|s| s.owner == owner).count()
                    >= MAX_OBJECTS
            {
                return Err(Error::TooMany);
            }
        }
        if lane.known.len() + lane.withdrawn.len() >= MAX_FILES {
            return Err(Error::TooMany);
        }
        let message = Arc::new(message);
        if !message.sender.is_empty() {
            lane.room(now.boottime_ns)?;
            lane.seen.insert(
                message.clone(),
                (name.to_owned(), now.deadline(mtime_ns, READ_WINDOW_NS)),
            );
        }
        lane.known.insert(name.to_owned());
        if let Some(g) = group {
            let due_ns = now.deadline(mtime_ns, PART_WAIT_NS + 1);
            let part = Part {
                name: name.to_owned(),
                message,
            };
            if let Some(i) = index {
                let s = &mut self.pending[i];
                s.due_ns = s.due_ns.max(due_ns);
                s.parts.insert(g.index, part);
            } else {
                self.pending.push(Series {
                    owner,
                    group: g,
                    parts: BTreeMap::from([(g.index, part)]),
                    due_ns,
                });
            }
            return Ok(Update::Pending);
        }
        let mut delivery = Delivery {
            id: 0,
            owner,
            files: vec![name.to_owned()],
            sender: message.sender.clone(),
            timestamp: message.timestamp.clone(),
            text: message.text.clone(),
            unattributed: file_slot(name).is_none(),
            missing: 0,
            replace: disposition::classify(&message).replace,
            binary: message.binary.as_deref().map(<[u8]>::to_vec),
            class: disposition::message_class(message.dcs),
        };
        self.publish(&mut delivery);
        Ok(Update::Received(delivery))
    }

    fn publish(&mut self, delivery: &mut Delivery) {
        self.next_id += 1;
        delivery.id = self.next_id;
        self.lanes[delivery.owner.slot as usize]
            .visible
            .insert(delivery.id, delivery.files.clone());
    }

    /// Drain all complete or expired series after each batch, and on deadline.
    #[must_use]
    pub fn drain(&mut self, now_ns: u64) -> Vec<Delivery> {
        let mut output: Vec<_> = self
            .pending
            .extract_if(.., |s| s.deadline().is_some_and(|d| d <= now_ns))
            .map(Series::assemble)
            .collect();
        for delivery in &mut output {
            self.publish(delivery);
        }
        output
    }

    /// Zero means an immediately ready full assembly.
    pub fn deadline_ns(&self) -> Option<u64> {
        self.pending.iter().filter_map(Series::deadline).min()
    }

    /// Obtain the original basenames in part order before archiving.
    pub fn files(&self, owner: Binding, id: u64) -> Result<&[String], Error> {
        let lane = &self.lanes[owner.slot as usize];
        lane.require(owner)?;
        lane.visible
            .get(&id)
            .map(Vec::as_slice)
            .ok_or(Error::NotFound)
    }

    /// Commit only after the caller has archived all files for this delivery.
    pub fn dismiss(&mut self, owner: Binding, id: u64) -> Result<(), Error> {
        let lane = &mut self.lanes[owner.slot as usize];
        lane.require(owner)?;
        let files = lane.visible.remove(&id).ok_or(Error::NotFound)?;
        for name in files {
            lane.known.remove(&name);
        }
        Ok(())
    }
}
