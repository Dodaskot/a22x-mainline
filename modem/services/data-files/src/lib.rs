//! Single-owner, descriptor-relative data observations and gated local effects.
//! No bus, device discovery, address setup, logging or autonomous retries.
//! The caller owns authorization, external reservations and durable receipts.
#![deny(unsafe_op_in_unsafe_fn)]

mod directory;
mod sample;

pub use a22x_bearer_core::{Dns64, Session};
pub use a22x_network_core::{
    Apn, Binding, Lane, Operation, Outcome, Primary, Setting, Slot, Status, Store,
};
pub use sample::Snapshot;

use directory::{write_once, Node};
use sample::{Observation, Sources};
use std::fs::File;
use std::io::Write;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Root,
    Node,
    Protocol,
    TooLarge,
    Changed,
    Stale,
    Clock,
    OwnerLost,
    InvalidIntent,
    ReadOnly,
    Uncertain,
    Io,
}

/// Verified directories from the MM owner. Only fixed basenames can be opened.
pub struct Config {
    /// Directory containing state and, on a switching modem, data_lane.
    pub sms: File,
    /// The common data interface directory, absent when there is no interface.
    pub interface: Option<File>,
    /// Directory containing data-sim and the optional dns64 file.
    pub settings: File,
    /// Same directory as the radio service's two switch markers.
    pub markers: File,
}

/// Apply only effects issued by the data service and reserved by the MM owner.
/// APN fields are borrowed from the current binding just for this call.
pub enum Effect<'a> {
    Switch {
        op: Operation,
        from: Lane,
        apn: Option<Apn<'a>>,
    },
    Store(Store),
}

impl Effect<'_> {
    pub fn operation(&self) -> Operation {
        match self {
            Self::Switch { op, .. } => *op,
            Self::Store(store) => store.op,
        }
    }

    fn kind(&self) -> usize {
        match self {
            Self::Switch { .. } => 0,
            Self::Store(_) => 1,
        }
    }
}

#[derive(Default)]
struct Lease {
    generation: u64,
    active: bool,
    applied: [u64; 2],
}

#[derive(Clone, Copy)]
enum Pending {
    Switch {
        from: Lane,
    },
    Store {
        previous: Option<directory::Stamp>,
        target: Slot,
    },
}

#[derive(Clone, Copy)]
struct Attempt {
    io: Operation,
    kind: Pending,
}

/// One command buffer for a single write. network-core validates the fields
/// and supplies the placeholders for a partially empty credential pair.
struct Command {
    bytes: [u8; 320],
    len: usize,
}

impl Command {
    fn new(slot: Slot, apn: Option<Apn<'_>>) -> Result<Self, Error> {
        let mut result = Self {
            bytes: [0; 320],
            len: 0,
        };
        let mut out = &mut result.bytes[..];
        match (slot, apn) {
            (Slot::One, None) => out.write_all(b"0"),
            (Slot::Two, Some(apn)) => {
                let (kind, name, pair) = apn.fields();
                match pair {
                    Some((u, p)) => write!(out, "1 {kind} {name} {u} {p}"),
                    None => write!(out, "1 {kind} {name}"),
                }
            }
            _ => return Err(Error::InvalidIntent),
        }
        .map_err(|_| Error::InvalidIntent)?;
        result.len = 320 - out.len();
        Ok(result)
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl Drop for Command {
    fn drop(&mut self) {
        self.bytes.fill(0);
        std::hint::black_box(&self.bytes);
    }
}

pub struct Files {
    sources: Sources,
    leases: [Lease; 2],
    owner_lost: bool,
    clock: Option<(u64, u64)>,
    last_io: u64,
    sample: Option<Observation>,
    pending: Option<Attempt>,
}

impl Files {
    pub fn open(config: Config) -> Result<Self, Error> {
        Ok(Self {
            sources: Sources::new(config)?,
            leases: Default::default(),
            owner_lost: false,
            clock: None,
            last_io: 0,
            sample: None,
            pending: None,
        })
    }

    fn live(&self) -> Result<(), Error> {
        if self.owner_lost {
            Err(Error::OwnerLost)
        } else {
            Ok(())
        }
    }

    pub fn bind(&mut self, binding: Binding) -> Result<(), Error> {
        self.live()?;
        let lease = &mut self.leases[binding.slot as usize];
        if binding.generation == 0
            || binding.generation < lease.generation
            || binding.generation == lease.generation && !lease.active
        {
            return Err(Error::Stale);
        }
        if binding.generation > lease.generation {
            *lease = Lease {
                generation: binding.generation,
                active: true,
                applied: [0; 2],
            };
            self.sample = None;
        }
        Ok(())
    }

    fn current(&self, binding: Binding) -> Result<(), Error> {
        self.live()?;
        let lease = &self.leases[binding.slot as usize];
        if !lease.active || lease.generation != binding.generation {
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub fn interrupt(&mut self, binding: Binding) -> Result<(), Error> {
        self.current(binding)?;
        self.leases[binding.slot as usize].active = false;
        self.sample = None;
        Ok(())
    }

    pub fn owner_lost(&mut self) {
        self.owner_lost = true;
        self.sample = None;
    }

    /// The owner may supply a newly verified interface directory after loss.
    /// No observation from the previous directory can authorize another effect.
    pub fn replace_interface(&mut self, root: Option<File>) -> Result<(), Error> {
        self.live()?;
        self.sample = None;
        self.sources.replace_interface(root)
    }

    fn time(&mut self, now_ns: u64, monotonic_ns: u64) -> Result<(), Error> {
        self.live()?;
        if monotonic_ns > now_ns
            || self
                .clock
                .is_some_and(|(b, m)| now_ns < b || monotonic_ns < m)
        {
            return Err(Error::Clock);
        }
        self.clock = Some((now_ns, monotonic_ns));
        Ok(())
    }

    /// Supply BOOTTIME and MONOTONIC nanoseconds from the same observation.
    pub fn snapshot(&mut self, now_ns: u64, monotonic_ns: u64) -> Result<Snapshot, Error> {
        self.sample = None;
        self.time(now_ns, monotonic_ns)?;
        let sample = self.sources.sample(now_ns, monotonic_ns)?;
        self.sample = Some(sample);
        Ok(sample.view)
    }

    /// A consumed IO serial is distinct from the original service operation.
    pub fn uncertain(&self) -> Option<Operation> {
        self.pending.map(|a| a.io)
    }

    /// Call only after recording the MM reservation. Revalidate the last
    /// snapshot against an independent observation before the first write.
    /// Err is pre-mutation. Once an effect starts any failed or incomplete
    /// write yields Unknown and bars both slots until explicit reconciliation.
    pub fn apply(
        &mut self,
        binding: Binding,
        io_serial: u64,
        now_ns: u64,
        monotonic_ns: u64,
        effect: Effect<'_>,
        expected: &Snapshot,
    ) -> Result<Outcome, Error> {
        self.apply_with(
            Operation {
                binding,
                serial: io_serial,
            },
            (now_ns, monotonic_ns),
            effect,
            expected,
            write_once,
        )
    }

    fn apply_with(
        &mut self,
        io: Operation,
        clock: (u64, u64),
        effect: Effect<'_>,
        expected: &Snapshot,
        write: impl FnOnce(&File, &[u8]) -> Result<(), Error>,
    ) -> Result<Outcome, Error> {
        self.current(io.binding)?;
        if self.pending.is_some() {
            return Err(Error::Uncertain);
        }
        let action = effect.operation();
        let kind = effect.kind();
        let index = io.binding.slot as usize;
        if io.serial <= self.last_io
            || action.binding != io.binding
            || action.serial <= self.leases[index].applied[kind]
        {
            return Err(Error::Stale);
        }
        let prior = self.sample.take().ok_or(Error::Stale)?;
        self.time(clock.0, clock.1)?;
        if prior.view != *expected {
            return Err(Error::Stale);
        }
        let before = self.sources.sample(clock.0, clock.1)?;
        if !prior.matches(before) {
            return Err(Error::Changed);
        }
        if !before.has_interface() && !matches!(effect, Effect::Switch { .. }) {
            return Err(Error::ReadOnly);
        }
        let view = before.view;
        let result = match effect {
            Effect::Switch { from, apn, .. } => {
                let slot = io.binding.slot;
                if view.selected != Some(slot)
                    || from.slot == slot
                    || view.lane != Some(from)
                    || from.want != 0
                    || !view.radio_on
                    || !view.mobile_enabled
                {
                    return Err(Error::InvalidIntent);
                }
                let command = Command::new(slot, apn)?;
                let file = self
                    .sources
                    .sms
                    .lane_writer(before.lane.ok_or(Error::Changed)?)?;
                self.last_io = io.serial;
                self.leases[index].applied[kind] = action.serial;
                self.pending = Some(Attempt {
                    io,
                    kind: Pending::Switch { from },
                });
                // Confirm only command acceptance here. Publication requires
                // a new observation of the settled selected lane.
                write(&file, command.as_bytes())
            }
            Effect::Store(store) => {
                let unchanged = view.explicit == Some(store.selected);
                if !unchanged && self.sources.settings.probe(Node::NewChoice)?.is_some() {
                    return Err(Error::Changed);
                }
                self.last_io = io.serial;
                self.leases[index].applied[kind] = action.serial;
                if unchanged {
                    return Ok(Outcome::Confirmed);
                }
                self.pending = Some(Attempt {
                    io,
                    kind: Pending::Store {
                        previous: before.choice,
                        target: store.selected,
                    },
                });
                let dir = &self.sources.settings;
                dir.create_choice().and_then(|file| {
                    write(&file, store.content())?;
                    dir.publish(&file, before.choice, store.content())
                })
            }
        };
        if result.is_err() {
            return Ok(Outcome::Unknown);
        }
        self.pending = None;
        Ok(Outcome::Confirmed)
    }

    /// An independent owner receipt and a new snapshot are both required.
    /// Reconciliation never consumes the effect a second time.
    pub fn reconcile(
        &mut self,
        io: Operation,
        outcome: Outcome,
        snapshot: &Snapshot,
    ) -> Result<(), Error> {
        self.live()?;
        let attempt = self.pending.ok_or(Error::Stale)?;
        let current = self.sample.ok_or(Error::Stale)?;
        if io != attempt.io || outcome == Outcome::Unknown || current.view != *snapshot {
            return Err(Error::Stale);
        }
        let clock = self.clock.ok_or(Error::Stale)?;
        if !current.matches(self.sources.sample(clock.0, clock.1)?) {
            return Err(Error::Changed);
        }
        let valid = match attempt.kind {
            Pending::Switch { from } => match outcome {
                Outcome::Confirmed => {
                    snapshot.owner == Some(io.binding.slot)
                        && snapshot.lane.is_some_and(|l| l.switches != from.switches)
                }
                Outcome::Rejected => snapshot.lane == Some(from),
                _ => false,
            },
            Pending::Store { previous, target } => {
                let matches = if outcome == Outcome::Confirmed {
                    snapshot.explicit == Some(target)
                } else {
                    current.choice == previous
                };
                matches && self.sources.settings.probe(Node::NewChoice)?.is_none()
            }
        };
        if !valid {
            return Err(Error::Changed);
        }
        self.pending = None;
        self.sample = None;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/unit/mod.rs"]
mod tests;
