//! Single-owner, nonblocking IMS integration for a two-slot MM event loop.
//! The caller owns authorization, durable operation records, all external
//! effects and readiness polling. A turn never sleeps or calls itself.
#![forbid(unsafe_code)]
pub use a22x_ims_dispatch as dispatch;
pub use client::{Command, Config, Delivery, EventKind, Observation, Slot};
pub use dispatch::{client, Binding, Error, Input, Key, Outcome, Output, Ports};
use std::os::fd::RawFd;

mod lane;
mod routing;
use lane::Lane;

/// At most this many worker events, one deadline and one pending packet
/// per attached slot in one turn. One client read is itself bounded.
pub const EVENTS_PER_SLOT: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Space {
    Pipe,
    Dispatch,
}

/// Reconciliation key. A CP plan is reconciled as a whole. Each individual
/// submission must be journalled separately using Operation::Cp.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Doubt {
    pub key: Key,
    pub space: Space,
    pub serial: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Operation {
    Pipe(Key),
    Dispatch(Key),
    Cp { key: Key, step: u8 },
}

/// A private pipe receipt never means a radio or signaling acknowledgement.
#[must_use]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Receipt {
    pub key: Key,
    pub serial: Option<u64>,
    pub delivery: Delivery,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    Clock,
    Client,
    Worker,
    Feedback,
    Timer,
    Reader,
}

#[must_use]
pub struct Notice {
    pub binding: Binding,
    /// External MM serial only when known, never an invented attribution.
    pub serial: Option<u64>,
    pub operation: Option<Operation>,
    pub kind: NoticeKind,
}

/// Personal payloads are intentionally neither Debug nor Clone.
pub enum NoticeKind {
    Publish(EventKind),
    Withdraw(EventKind),
    Voice(EventKind),
    Ussi(client::UssiEvent),
    Receipt(Receipt),
    /// Typed asynchronous adapter action or receipt. Publish and Observe
    /// are consumed internally and never appear inside Action.
    Action(Output),
    Failed {
        stage: Stage,
        error: Error,
    },
}

#[derive(Default)]
pub struct Service {
    lanes: [Option<Lane>; 2],
    first: usize,
}

impl Service {
    pub fn new() -> Self {
        Self::default()
    }
    fn lane(&self, owner: Binding) -> Option<&Lane> {
        self.lanes[owner.slot as usize]
            .as_ref()
            .filter(|l| l.owner == owner)
    }
    fn get(&mut self, owner: Binding) -> Result<&mut Lane, Error> {
        self.lanes[owner.slot as usize]
            .as_mut()
            .filter(|l| l.owner == owner)
            .ok_or(Error::Stale)
    }
    /// A replacement is explicit and never of an older generation. Retain the
    /// old slot until the new pair of pipes has been installed successfully.
    pub fn attach(&mut self, owner: Binding, config: Config, now_ns: u64) -> Result<(), Error> {
        let slot = &mut self.lanes[owner.slot as usize];
        if let Some(old) = slot {
            if owner.generation < old.owner.generation || now_ns < old.now {
                return Err(Error::Stale);
            }
            if !old.drained() || old.uncertain().next().is_some() {
                return Err(Error::InProgress);
            }
        }
        *slot = Some(Lane::new(owner, config, now_ns)?);
        Ok(())
    }
    pub fn binding(&self, slot: Slot) -> Option<Binding> {
        self.lanes[slot as usize].as_ref().map(|l| l.owner)
    }
    pub fn ready(&self, owner: Binding) -> bool {
        self.lane(owner).is_some_and(Lane::ready)
    }
    pub fn registered(&self, owner: Binding) -> bool {
        self.lane(owner).is_some_and(Lane::registered)
    }
    /// Disable the external reader while a previously accepted packet
    /// waits for a command or radio readiness. Never consume a second copy.
    pub fn reader_available(&self, owner: Binding) -> bool {
        self.lane(owner).is_some_and(Lane::reader_available)
    }
    pub fn usable(&self, owner: Binding) -> bool {
        self.lane(owner).is_some_and(Lane::usable)
    }
    pub fn multi_ready(&self, owner: Binding) -> bool {
        self.lane(owner)
            .is_some_and(|l| l.ready() && l.client.multi_ready())
    }
    pub fn owns_voice(&self, owner: Binding) -> bool {
        self.lane(owner).is_some_and(|l| l.client.owns_voice())
    }
    pub fn epoch(&self, owner: Binding) -> Option<u64> {
        self.lane(owner).and_then(|l| l.dispatch.epoch())
    }
    pub fn phase(&self, owner: Binding) -> Option<client::Phase> {
        self.lane(owner).map(|l| l.client.phase())
    }
    /// A drained slot can still contain unresolved operation records.
    pub fn drained(&self, owner: Binding) -> bool {
        self.lane(owner).is_some_and(Lane::drained)
    }
    /// The two MM entry points share a strictly increasing positive serial
    /// space per Binding, independent of automatic worker feedback writes.
    pub fn submit(
        &mut self,
        owner: Binding,
        serial: u64,
        now_ns: u64,
        command: Command<'_>,
    ) -> Result<Receipt, Error> {
        self.get(owner)?.submit(serial, now_ns, command)
    }
    /// Network, Error, Failure and Removed are the only external observations.
    /// The dispatcher owns all correlated protocol completions.
    pub fn observe(
        &mut self,
        owner: Binding,
        serial: u64,
        now_ns: u64,
        value: Observation<'_>,
    ) -> Result<Receipt, Error> {
        self.get(owner)?.observe(serial, now_ns, value)
    }
    /// One external completion, or one complete packet accepted for the
    /// next reader turn. Private Worker and Tick inputs are rejected.
    pub fn input(
        &mut self,
        owner: Binding,
        now_ns: u64,
        wall_ms: u64,
        value: Input<'_>,
        ports: &mut impl Ports,
    ) -> Result<Vec<Notice>, Error> {
        self.get(owner)?.input(now_ns, wall_ms, value, ports)
    }
    /// At most one bounded turn for each slot, alternating the first slot.
    /// A failure on one slot never discards the other's result.
    #[must_use]
    pub fn step(&mut self, now_ns: u64, wall_ms: u64, ports: &mut impl Ports) -> Vec<Notice> {
        let mut notices = Vec::new();
        for i in [self.first, self.first ^ 1] {
            if let Some(lane) = &mut self.lanes[i] {
                lane.step(now_ns, wall_ms, ports, &mut notices);
            }
        }
        self.first ^= 1;
        notices
    }
    /// Borrowed POLLIN targets [SIM1 private, SIM1 status, SIM2 private,
    /// SIM2 status]. Fetch again after mutations. Never read or close them.
    pub fn poll_fds(&self) -> [RawFd; 4] {
        let [a, b] = self
            .lanes
            .each_ref()
            .map(|l| l.as_ref().map_or([-1; 2], |l| l.client.poll_fds()));
        [a[0], a[1], b[0], b[1]]
    }
    /// Absolute CLOCK_BOOTTIME in ns. A ready backlog is immediately due.
    pub fn deadline_ns(&self) -> Option<u64> {
        self.lanes
            .iter()
            .flatten()
            .filter_map(Lane::deadline_ns)
            .min()
    }
    pub fn stop(&mut self, owner: Binding, now_ns: u64) -> Result<(), Error> {
        self.get(owner)?.stop(now_ns)
    }
    pub fn interrupt(&mut self, owner: Binding) -> Result<(), Error> {
        self.get(owner)?.interrupt()
    }
    pub fn uncertain(&self, slot: Slot) -> Option<Doubt> {
        self.uncertain_all(slot).next()
    }
    pub fn uncertain_all(&self, slot: Slot) -> impl Iterator<Item = Doubt> + '_ {
        self.lanes[slot as usize].iter().flat_map(Lane::uncertain)
    }
    /// Independent final evidence only. No action, respawn or retry occurs.
    pub fn reconcile(
        &mut self,
        owner: Binding,
        space: Space,
        serial: u64,
        outcome: Outcome,
    ) -> Result<(), Error> {
        let l = self.get(owner)?;
        match space {
            Space::Pipe => l.client.reconcile(owner, serial, outcome),
            Space::Dispatch => l.dispatch.reconcile(owner, serial, outcome),
        }
    }
}
