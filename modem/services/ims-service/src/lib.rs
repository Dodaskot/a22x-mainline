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
use dispatch::cp::ChannelState;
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

/// The sound channel of one SIM in the modem, as the last client which used
/// the modem has left it. It outlives any client in between whose sound is
/// elsewhere.
#[derive(Default)]
struct Channel(ChannelState);

impl Channel {
    /// What the next client begins with. `old` is the client before it, if
    /// the modem has carried out its commands.
    fn next(&mut self, old: Option<ChannelState>) -> ChannelState {
        self.0 = old.unwrap_or(self.0);
        self.0
    }
}

#[derive(Default)]
pub struct Service {
    lanes: [Option<Lane>; 2],
    first: usize,
    channels: [Channel; 2],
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
        // Live ports retain the last accepted registration after a worker
        // exits. A new Initial for the same SIM must exceed it, including
        // when an intervening replacement exits before its first exchange.
        let floor = slot
            .as_ref()
            .filter(|old| old.owner == owner)
            .map_or(0, |old| old.client.last_ticket());
        let mut lane = Lane::new(owner, config, now_ns, floor)?;
        // The channel belongs to the SIM slot, whichever client or card of it
        // has started it.
        let old = slot.as_ref().filter(|old| !old.apart);
        let old = old.map(|old| old.dispatch.channel());
        lane.dispatch
            .inherit(self.channels[owner.slot as usize].next(old));
        *slot = Some(lane);
        Ok(())
    }
    /// The commands of this client are not for the modem: its calls go over
    /// Wi-Fi and have their sound on this side. Say so before its first step.
    /// It neither stops the channel in the modem nor proves it silent.
    pub fn apart(&mut self, owner: Binding) -> Result<(), Error> {
        let lane = self.get(owner)?;
        lane.apart = true;
        lane.dispatch.inherit(ChannelState::default());
        Ok(())
    }
    /// The modem still has the sound of a call of this slot which is over.
    /// `Some(true)`: its client is there and closes it. `Some(false)`: that
    /// client is gone, and only the next one over the cell can do it.
    pub fn owed(&self, slot: Slot) -> Option<bool> {
        let lane = self.lanes[slot as usize].as_ref().filter(|l| !l.apart);
        match lane {
            Some(lane) => lane.dispatch.owed().then(|| !lane.drained()),
            None => (self.channels[slot as usize].0.owed(true)).then_some(false),
        }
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
    /// See Dispatcher::sms_line. Before the first packet of each turn.
    pub fn sms_line(
        &mut self,
        owner: Binding,
        declared: bool,
        line: dispatch::sms::submit::Line,
    ) -> Result<(), Error> {
        self.get(owner)?.dispatch.sms_line(owner, declared, line)
    }
    pub fn sms_ready(&self, owner: Binding) -> bool {
        self.lane(owner)
            .is_some_and(|l| l.usable() && l.dispatch.sms_ready())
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
    /// See [dispatch::Dispatcher::farewell].
    pub fn farewell(&mut self, owner: Binding) -> Vec<String> {
        self.get(owner)
            .map(|lane| lane.dispatch.farewell())
            .unwrap_or_default()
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A call over the cell, one over Wi-Fi, and one over the cell again.
    #[test]
    fn a_client_over_wifi_neither_stops_nor_silences_the_channel_of_the_modem() {
        let owner = Binding {
            slot: Slot::Two,
            generation: 1,
        };
        let silent = dispatch::cp::State::new(owner).channel();
        let running = silent.started();
        assert_ne!(silent, running);
        for left in [silent, running] {
            let mut channel = Channel::default();
            assert_eq!(channel.next(None), silent, "the first client");
            // The client over the cell ends, one over Wi-Fi follows.
            assert_eq!(channel.next(Some(left)), left);
            // That one is no evidence, however many of them there were.
            assert_eq!(channel.next(None), left);
            assert_eq!(channel.next(None), left);
            // Only a client of the modem can prove the silence.
            assert_eq!(channel.next(Some(silent)), silent);
        }
    }
}
