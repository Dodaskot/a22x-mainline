//! D18 semantics for a complete set of independently attributed records.
//! Use one owner per backend. Never run this adapter alongside a live Inbox.
//! A filename, receipt sequence or current SIM alone cannot prove ownership.
use super::{
    current, Admission, Backend, Binding, Call, Context, Delete, Deleted, Error, Id, Message,
    Method, Result, Routing, Service, Slot, Update, View,
};
use a22x_inbox_core::{
    Clock, Decoded, Delivery, Entry, Group, State, Update as Observed, MAX_FILES, READ_WINDOW_NS,
};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Borrow one immutable record after the caller has verified its binding.
/// A historical filename without a SIM suffix requires a SIM1 witness too.
#[derive(Clone, Copy)]
pub struct Record<'a> {
    pub owner: Binding,
    pub name: &'a str,
    pub mtime_ns: u64,
    pub packet: &'a [u8],
}

impl<'a> Record<'a> {
    /// Borrow the existing spool owner's exact bytes. That owner retains
    /// the original versioned record and supplies the binding independently.
    /// Keep read records separate from the complete pending set.
    pub fn from_confirmed(owner: Binding, file: &'a a22x_inbox_service::Record) -> Result<Self> {
        if owner.generation == 0 || file.slot().unwrap_or(Slot::One) != owner.slot {
            return Err(Error::Stale);
        }
        Ok(Self {
            owner,
            name: &file.name,
            mtime_ns: file.mtime_ns,
            packet: &file.raw,
        })
    }

    fn decode(self, core: &Backend) -> Result<Option<Entry<'a>>> {
        let line = core.line(self.owner.slot);
        if self.owner.generation == 0 || line.owner != self.owner {
            return Err(Error::Stale);
        }
        if !line.state.registered() {
            return Err(Error::WrongState);
        }
        let entry = match Entry::from_pdu(self.name, self.mtime_ns, self.packet) {
            Err(Error::Protocol) | Ok(None) => return Ok(None),
            other => other?.ok_or(Error::Protocol)?,
        };
        if entry.source()?.unwrap_or(Slot::One) != self.owner.slot {
            return Err(Error::Stale);
        }
        Ok(Some(entry))
    }
}

/// One full scan, including any unfinished parts from earlier scans.
/// Only the first eligible SMS of each generation seeds the read index.
pub struct Batch<'a> {
    pub realtime_ns: u64,
    pub inbox: &'a [Record<'a>],
    pub read: &'a [Record<'a>],
}

pub struct Held<'a> {
    pub record: Record<'a>,
    pub message: Decoded,
}

/// Indices into this poll's SIM1 collector input, in assembly order.
pub struct Push {
    pub parts: Vec<usize>,
    pub data: Vec<u8>,
}

/// An owner supplies the SIM1 MMS collector. A failed collection leaves
/// that record unconsumed for the owner. SIM2 is never offered to it.
pub trait Collector {
    fn check(&mut self) {}
    fn collect(&mut self, _record: Record<'_>, _message: &Decoded) -> Result<bool> {
        Ok(false)
    }
    fn deliver(&mut self, _held: &[Held<'_>]) -> Vec<Push> {
        Vec::new()
    }
}
impl Collector for () {}

/// Expired outgoing calls are always returned, including after an ingress
/// error. Repetitions are archive intents only. No file is changed here.
#[must_use]
pub struct Tick<'a> {
    pub outgoing: Update,
    pub added: Vec<Message>,
    pub repeated: Vec<Record<'a>>,
    pub unattributed: usize,
    /// One metadata-only diagnostic per owner, independently of row counts.
    pub note_unattributed: bool,
    pub result: Result<()>,
}

struct Stored {
    committed: bool,
    owner: Binding,
    files: Vec<String>,
    timestamp: String,
    data: Option<Vec<u8>>,
}

// The decoder's group already contains everything used to format "part".
// Its timestamp includes the original zone, including a zero offset.
// Python compares the displayed text, even for equal-length binary bodies.
#[derive(PartialEq, Eq, Hash)]
struct Key {
    sender: String,
    timestamp: String,
    group: Option<Group>,
    text: String,
}

fn sms_key(message: &Decoded) -> Key {
    Key {
        sender: message.sender.clone(),
        timestamp: message.timestamp.clone(),
        group: message.group,
        text: message.text.clone(),
    }
}

#[derive(Default)]
struct Lane {
    generation: u64,
    sequence: u64,
    seeded: bool,
    seen: HashMap<Key, String>,
}

impl Lane {
    fn remember(&mut self, key: Key, name: &str, read: bool) -> Result<bool> {
        if let Some(first) = self.seen.get_mut(&key) {
            if read {
                name.clone_into(first);
            }
            return Ok(first != name);
        }
        if self.seen.len() >= MAX_FILES {
            return Err(Error::TooMany);
        }
        self.seen.insert(key, name.into());
        Ok(false)
    }
}

/// Service and record state are kept together so a deferred Delete cannot
/// accidentally refer to an object from a different owner or generation.
pub struct D18 {
    service: Service,
    lanes: [Lane; 2],
    rows: BTreeMap<Id, Stored>,
    deadline_ns: Option<u64>,
    warned_unattributed: bool,
}

impl D18 {
    pub fn new(routing: Routing) -> Self {
        Self {
            service: Service::new(routing),
            lanes: Default::default(),
            rows: BTreeMap::new(),
            deadline_ns: None,
            warned_unattributed: false,
        }
    }

    /// Drive send_next, reserve, request and observe on this same service.
    pub fn service(&mut self) -> &mut Service {
        &mut self.service
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.service
            .deadline_ns(None)
            .into_iter()
            .chain(self.deadline_ns)
            .min()
    }

    pub fn list(&self, core: &Backend, slot: Slot) -> Vec<Id> {
        self.service.list(core, slot)
    }

    pub fn view<'a>(&'a self, core: &'a Backend, id: Id) -> Result<View<'a>> {
        let mut view = self.service.view(core, None, id)?;
        if view.message.received {
            let row = self.rows.get(&id).ok_or(Error::Stale)?;
            if row.owner != view.message.owner || !current(core, row.owner) {
                return Err(Error::Stale);
            }
            view.timestamp = Some(&row.timestamp);
            view.data = row.data.as_deref();
        }
        Ok(view)
    }

    pub fn message_call(
        &mut self,
        core: &mut Backend,
        call: Call,
        ctx: Context,
        method: Method,
    ) -> Result<Admission> {
        self.service.admit(core, None, call, ctx, method, |msg| {
            self.rows
                .get(&msg.id)
                .is_some_and(|row| row.owner == msg.owner)
        })
    }

    /// Exact files for the currently pending archive. The owner must retain
    /// the binding and original call serial through its asynchronous reply.
    pub fn archive_files(&self, core: &Backend, delete: Delete) -> Result<&[String]> {
        let msg = delete.message;
        if self.service.archives.get(&msg.id) != Some(&delete)
            || !current(core, msg.owner)
            || !current(core, delete.call.owner)
        {
            return Err(Error::Stale);
        }
        self.rows
            .get(&msg.id)
            .filter(|r| r.owner == msg.owner && !r.committed)
            .map(|r| r.files.as_slice())
            .ok_or(Error::Stale)
    }

    /// Apply a completed disk operation. If backend publication is full,
    /// drain it and present the same successful receipt again. Its source
    /// stays fenced and no additional archive action is permitted.
    pub fn archived(
        &mut self,
        core: &mut Backend,
        delete: Delete,
        result: Result<()>,
    ) -> Result<Deleted> {
        let msg = delete.message;
        if self.service.archives.get(&msg.id) != Some(&delete) {
            return Err(Error::Stale);
        }
        if current(core, msg.owner) {
            let row = self.rows.get_mut(&msg.id).ok_or(Error::Stale)?;
            if row.owner != msg.owner || (row.committed && result.is_err()) {
                return Err(Error::Stale);
            }
            if result.is_ok() {
                // A mirror can have changed generation since the disk
                // request. Remove the archived original, then suppress the
                // stale caller's reply through the ordinary service check.
                row.committed = true;
                core.delete(msg.owner, msg.id)?;
                self.rows.remove(&msg.id);
            }
        }
        self.service.deleted(core, delete, result)
    }

    fn refresh(&mut self, core: &Backend) {
        for slot in Slot::ALL {
            let generation = core.line(slot).owner.generation;
            let lane = &mut self.lanes[slot as usize];
            if lane.generation != generation {
                *lane = Lane {
                    generation,
                    ..Lane::default()
                };
            }
        }
        self.rows
            .retain(|id, row| current(core, row.owner) && core.object(*id).is_ok());
    }

    fn sms_repeat(
        &mut self,
        core: &Backend,
        batch: &Batch<'_>,
        record: Record<'_>,
        m: &Decoded,
    ) -> Result<bool> {
        // Seed both available lanes at the first eligible arrival. A line
        // whose records cannot be inspected yet was never seeded.
        for slot in Slot::ALL {
            let lane = &mut self.lanes[slot as usize];
            if lane.seeded || lane.generation == 0 || !core.line(slot).state.registered() {
                continue;
            }
            let generation = lane.generation;
            for old in batch.read.iter().filter(|old| {
                old.owner.slot == slot
                    && old.owner.generation == generation
                    && batch.realtime_ns.saturating_sub(old.mtime_ns) <= READ_WINDOW_NS
            }) {
                if let Ok(Some(entry)) = old.decode(core) {
                    lane.remember(sms_key(&entry.message), old.name, true)?;
                }
            }
            lane.seeded = true;
        }
        let lane = &mut self.lanes[record.owner.slot as usize];
        if m.sender.is_empty() || m.timestamp.is_empty() {
            return Ok(false);
        }
        lane.remember(sms_key(m), record.name, false)
    }

    // PerSim emits the diagnostic once for the lifetime of the owner.
    // The scan count still includes every eligible historical record.
    fn note_unattributed(&mut self, tick: &mut Tick<'_>) {
        tick.unattributed += 1;
        if !self.warned_unattributed {
            self.warned_unattributed = true;
            tick.note_unattributed = true;
        }
    }

    fn sms_received(
        &mut self,
        core: &mut Backend,
        delivery: Delivery,
        data: Option<Vec<u8>>,
    ) -> Result<Message> {
        let owner = delivery.owner;
        // Backend::update_line retires only the replaced lane's inbound
        // sequence. Match that lifetime even if a later scan is rejected.
        let lane = &mut self.lanes[owner.slot as usize];
        if lane.generation != owner.generation {
            return Err(Error::Stale);
        }
        let sequence = lane.sequence.checked_add(1).ok_or(Error::TooMany)?;
        let id = core.incoming(owner, sequence, delivery.sender, Some(delivery.text))?;
        lane.sequence = sequence;
        self.rows.insert(
            id,
            Stored {
                committed: false,
                owner,
                files: delivery.files,
                timestamp: delivery.timestamp,
                data,
            },
        );
        Ok(self.service.message(core, core.object(id)?))
    }

    pub fn sms_poll<'a>(
        &mut self,
        core: &mut Backend,
        ctx: Context,
        batch: Batch<'a>,
        collector: &mut impl Collector,
    ) -> Result<Tick<'a>> {
        let (outgoing, _) = self.service.poll(core, ctx, None)?;
        self.refresh(core);
        let mut tick = Tick {
            outgoing,
            added: vec![],
            repeated: vec![],
            unattributed: 0,
            note_unattributed: false,
            result: Ok(()),
        };
        tick.result = self.scan(core, ctx.now_ns, batch, collector, &mut tick);
        Ok(tick)
    }

    fn scan<'a>(
        &mut self,
        core: &mut Backend,
        boottime_ns: u64,
        batch: Batch<'a>,
        collector: &mut impl Collector,
        tick: &mut Tick<'a>,
    ) -> Result<()> {
        if batch.inbox.len() > 2 * MAX_FILES || batch.read.len() > 2 * MAX_FILES {
            return Err(Error::TooMany);
        }
        let now = Clock {
            boottime_ns,
            realtime_ns: batch.realtime_ns,
        };
        let known: HashMap<_, _> = self
            .rows
            .values()
            .flat_map(|row| row.files.iter().map(move |name| (name.as_str(), row.owner)))
            .collect();
        let mut pending = Vec::new();
        let mut names = HashSet::new();
        for &record in batch.inbox {
            if !names.insert(record.name) {
                return Err(Error::Protocol);
            }
            if let Some(owner) = known.get(record.name) {
                if *owner != record.owner {
                    return Err(Error::Stale);
                }
                continue;
            }
            if let Some(entry) = record.decode(core)? {
                pending.push((record, entry));
            }
        }
        pending.sort_by_key(|(file, _)| file.mtime_ns);
        let mut state = State::default();
        for slot in Slot::ALL {
            let line = core.line(slot);
            if line.owner.generation != 0 && line.state.unlocked() {
                let retired = state.bind(line.owner)?;
                debug_assert!(retired.owner.is_none());
            }
        }
        let mut held = Vec::new();
        let mut parts = Vec::new();
        let mut positions = HashMap::new();
        collector.check();
        for (record, entry) in pending {
            let owner = record.owner;
            if owner.slot == Slot::One {
                match collector.collect(record, &entry.message) {
                    Ok(true) => {
                        held.push(Held {
                            record,
                            message: entry.message,
                        });
                        continue;
                    }
                    Ok(false) => {}
                    Err(_) => continue,
                }
            }
            if self.sms_repeat(core, &batch, record, &entry.message)? {
                tick.repeated.push(record);
                continue;
            }
            if entry.source()?.is_none() {
                self.note_unattributed(tick);
            }
            let m = &entry.message;
            if let Some(group) = m.group {
                // In one complete scan, the newest occurrence of a position
                // wins. Preserve the order in which the groups first appeared.
                let key = (
                    owner.slot as usize,
                    m.sender.clone(),
                    group,
                    m.pid,
                    m.dcs,
                    m.ports.clone(),
                );
                let index = *positions.entry(key).or_insert(parts.len());
                if index == parts.len() {
                    parts.push((owner, entry));
                } else {
                    parts[index] = (owner, entry);
                }
            } else {
                let Observed::Received(delivery) = state.observe(owner, now, entry)? else {
                    return Err(Error::Protocol);
                };
                tick.added.push(self.sms_received(core, delivery, None)?);
            }
        }
        let mut used = HashSet::new();
        for push in collector.deliver(&held) {
            if push.data.is_empty()
                || push.parts.len() > 255
                || push.data.len() > 140 * push.parts.len()
            {
                return Err(Error::InvalidArgs);
            }
            let first = held
                .get(*push.parts.first().ok_or(Error::InvalidArgs)?)
                .ok_or(Error::InvalidArgs)?;
            let mut files = Vec::new();
            for index in push.parts {
                let part = held.get(index).ok_or(Error::InvalidArgs)?;
                if !used.insert(index) || first.record.owner != part.record.owner {
                    return Err(Error::InvalidArgs);
                }
                files.push(part.record.name.to_owned());
            }
            let delivery = Delivery {
                id: 0,
                owner: first.record.owner,
                files,
                sender: first.message.sender.clone(),
                timestamp: first.message.timestamp.clone(),
                text: String::new(),
                unattributed: false,
                missing: 0,
            };
            tick.added
                .push(self.sms_received(core, delivery, Some(push.data))?);
        }
        for (owner, entry) in parts {
            if !matches!(state.observe(owner, now, entry)?, Observed::Pending) {
                return Err(Error::Protocol);
            }
        }
        for delivery in state.drain(boottime_ns) {
            tick.added.push(self.sms_received(core, delivery, None)?);
        }
        self.deadline_ns = state.deadline_ns();
        Ok(())
    }
}

#[test]
fn rejected_scan_clears_the_retired_lane_counter_but_preserves_the_owner_notice() {
    use a22x_telephony::subscription::{Line, LineState};
    use std::num::NonZeroU32;
    for removed in Slot::ALL {
        let mut b = Backend::new(NonZeroU32::MIN);
        let mut d = D18::new(Routing::Explicit);
        for slot in Slot::ALL {
            b.update_line(Line {
                owner: Binding {
                    slot,
                    generation: 1,
                },
                state: LineState::Home,
            })
            .unwrap();
        }
        d.refresh(&b);
        d.warned_unattributed = true;
        for lane in &mut d.lanes {
            lane.sequence = 73;
            lane.seeded = true;
        }
        b.update_line(Line {
            owner: Binding {
                slot: removed,
                generation: 2,
            },
            state: LineState::Absent,
        })
        .unwrap();
        let old = [Record {
            owner: Binding {
                slot: removed,
                generation: 1,
            },
            name: "old.hex",
            mtime_ns: 1,
            packet: &[],
        }];
        let tick = d
            .sms_poll(
                &mut b,
                Context::default(),
                Batch {
                    realtime_ns: 1,
                    inbox: &old,
                    read: &[],
                },
                &mut (),
            )
            .unwrap();
        assert_eq!(tick.result, Err(Error::Stale));
        assert!(d.warned_unattributed && !tick.note_unattributed);
        for slot in Slot::ALL {
            let lane = &d.lanes[slot as usize];
            assert_eq!(lane.sequence, if slot == removed { 0 } else { 73 });
            assert_eq!(lane.seeded, slot != removed);
        }
    }
}
