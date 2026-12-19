// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{
    Binding, CardKey, DomainEvent, Error, Event, Failure, Lock, Mode, Observation, Outcome,
    Properties, Query, Reading, Reply, Request, Slot, Status, Update,
};

mod monitor;
#[cfg(test)]
mod receipt_tests;
pub use monitor::{Context, Decoration, Monitor, Refusal, StatusView, Verdict};

const SECONDARY_NS: u64 = crate::port::WINDOW_NS;
const PRIMARY_NS: u64 = 8_000_000_000;

fn secondary_deadline(now_ns: u64) -> Result<u64, Error> {
    now_ns
        .checked_add(SECONDARY_NS)
        .filter(|&end| end != u64::MAX)
        .ok_or(Error::Protocol)
}

#[derive(Clone, Copy)]
enum Pending {
    Read(Query),
    Acknowledgement { since: u64, deadline_ns: u64 },
}

/// One MM ownership period and one binding. An interruption permanently
/// retires this instance, including any previous positive facility evidence.
pub struct State {
    binding: Binding,
    owner_epoch: u32,
    serial: u64,
    now_ns: u64,
    retired: bool,
    primary: Lock,
    primary_events: u64,
    primary_floor: u64,
    current: Option<Observation>,
    carried: bool,
    inspected: bool,
    domains: bool,
    facility: Option<bool>,
    facility_issued_ns: u64,
    target: Option<bool>,
    attempted: bool,
    pending: Option<Pending>,
}

impl State {
    pub fn new(binding: Binding, owner_epoch: u32) -> Result<Self, Error> {
        if binding.generation == 0
            || owner_epoch == 0
            || binding.slot == Slot::Two
                && (binding.generation == u64::MAX || owner_epoch == u32::MAX)
        {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            binding,
            owner_epoch,
            serial: 0,
            now_ns: 0,
            retired: false,
            primary: Lock::Unknown,
            primary_events: 0,
            primary_floor: 0,
            current: None,
            carried: false,
            inspected: false,
            domains: false,
            facility: None,
            facility_issued_ns: 0,
            target: None,
            attempted: false,
            pending: None,
        })
    }

    pub fn properties(&self) -> Properties {
        let (lock, visible) = match self.current {
            None => (self.primary, false),
            Some(current) => {
                let lock = Lock::from_status(current.sample().status());
                let visible = lock == Lock::Pin
                    || (lock == Lock::Ready && self.facility.unwrap_or(self.carried));
                (lock, visible)
            }
        };
        Properties {
            unlock_required: lock as u32,
            enabled_facility_locks: u32::from(visible),
        }
    }

    /// The public zero bit alone cannot distinguish absent evidence from a
    /// verified disabled setting. Only this method returns the actual reading.
    pub fn facility(&self) -> Option<bool> {
        self.facility
    }

    /// MM may decorate its own already-known home operator identifier only
    /// for the currently visible, ready profile. No identifier enters State.
    pub fn may_project_home(&self, key: CardKey) -> bool {
        self.current
            .is_some_and(|o| o.key() == key && o.sample().status() == Status::Ready)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.pending.map(|p| match p {
            Pending::Read(query) => query.deadline_ns,
            Pending::Acknowledgement { deadline_ns, .. } => deadline_ns,
        })
    }

    pub fn awaiting_acknowledgement(&self) -> bool {
        matches!(self.pending, Some(Pending::Acknowledgement { .. }))
    }

    fn validate(&self, binding: Binding, owner_epoch: u32, now_ns: u64) -> Result<(), Error> {
        if self.retired || binding != self.binding || owner_epoch != self.owner_epoch {
            return Err(Error::Stale);
        }
        if now_ns < self.now_ns {
            return Err(Error::Protocol);
        }
        Ok(())
    }

    fn query(&self, mode: Mode, serial: u64, now_ns: u64) -> Result<Query, Error> {
        let deadline_ns = if mode == Mode::Primary {
            now_ns.checked_add(PRIMARY_NS).ok_or(Error::Protocol)?
        } else {
            if serial == u64::MAX || now_ns == 0 {
                return Err(Error::Stale);
            }
            secondary_deadline(now_ns)?
        };
        Ok(Query {
            binding: self.binding,
            owner_epoch: self.owner_epoch,
            serial,
            mode,
            key: self.current.map(Observation::key),
            issued_ns: now_ns,
            deadline_ns,
        })
    }

    /// Start one diagnostic sequence, or monitor an existing MM invocation.
    /// No request authorizes an external action. A serial is never reused.
    pub fn prepare(
        &mut self,
        binding: Binding,
        owner_epoch: u32,
        serial: u64,
        now_ns: u64,
        request: Request,
    ) -> Result<Update, Error> {
        self.validate(binding, owner_epoch, now_ns)?;
        if serial <= self.serial {
            return Err(Error::Stale);
        }
        if self.pending.is_some() {
            return Err(Error::InProgress);
        }
        let mut update = Update::default();
        let query = match request {
            Request::Inspect => {
                let event = self.current.ok_or(Error::WrongState)?.sample();
                if self.inspected || event.status() != Status::Ready {
                    return Err(Error::WrongState);
                }
                let query = self.query(Mode::Packet, serial, now_ns)?;
                self.inspected = true;
                self.domains = true;
                update.domain = Some(DomainEvent::Begin(event));
                query
            }
            Request::ConfirmPrimary { required } => {
                if binding.slot != Slot::One || !matches!(required, Lock::Pin | Lock::Puk) {
                    return Err(Error::Unsupported);
                }
                if self.primary != required || self.primary_events <= self.primary_floor {
                    return Err(Error::WrongState);
                }
                let query = self.query(Mode::Primary, serial, now_ns)?;
                self.primary_floor = self.primary_events;
                query
            }
            Request::ConfirmFacility { expected } => {
                if binding.slot != Slot::Two {
                    return Err(Error::Unsupported);
                }
                if self.attempted || self.facility != Some(!expected) {
                    return Err(Error::WrongState);
                }
                // Both reads encode op 1. The wire carries the issuance time,
                // but neither the MM serial nor the local Query mode.
                if now_ns <= self.facility_issued_ns {
                    return Err(Error::Stale);
                }
                let query = self.query(Mode::Check, serial, now_ns)?;
                self.target = Some(expected);
                self.attempted = true;
                query
            }
        };
        self.now_ns = now_ns;
        self.serial = serial;
        self.pending = Some(Pending::Read(query));
        update.query = Some(query);
        Ok(update)
    }

    fn finish(&mut self, result: Result<(), Failure>, update: &mut Update) {
        let primary = matches!(
            self.pending,
            Some(Pending::Read(Query {
                mode: Mode::Primary,
                ..
            }))
        );
        if primary || self.target.is_some() {
            update.reply = Some(Reply {
                binding: self.binding,
                owner_epoch: self.owner_epoch,
                serial: self.serial,
                result,
            });
        }
        self.pending = None;
        self.target = None;
    }

    fn clear_domains(&mut self, update: &mut Update) {
        if self.domains {
            self.domains = false;
            update.domain = Some(DomainEvent::Clear);
        }
    }

    fn fail(&mut self, failure: Failure, update: &mut Update) {
        self.finish(Err(failure), update);
        self.facility = None;
        self.carried = false;
        self.clear_domains(update);
    }

    fn retire(&mut self, update: &mut Update) {
        self.fail(Failure::Aborted, update);
        self.primary = Lock::Unknown;
        self.current = None;
        self.retired = true;
    }

    fn changed(&self, before: Properties, mut update: Update) -> Update {
        let properties = self.properties();
        update.properties = (properties != before).then_some(properties);
        update
    }

    pub fn interrupt(&mut self, binding: Binding) -> Result<Update, Error> {
        self.validate(binding, self.owner_epoch, self.now_ns)?;
        let before = self.properties();
        let mut update = Update::default();
        self.retire(&mut update);
        Ok(self.changed(before, update))
    }

    fn primary(&mut self, lock: Lock, events: u64, update: &mut Update) {
        if lock == Lock::Unknown
            || events == 0
            || events < self.primary_events
            || (events == self.primary_events && self.primary != lock)
        {
            self.retire(update);
            return;
        }
        self.primary = lock;
        self.primary_events = events;
    }

    fn secondary(&mut self, observation: Observation, confirmed: bool, update: &mut Update) {
        let next = observation.sample();
        if !matches!(
            next.status(),
            Status::Ready | Status::Pin | Status::Puk | Status::Locked | Status::Blocked
        ) {
            self.retire(update);
            return;
        }
        if let Some(old) = self.current {
            let previous = old.sample();
            if !next.follows(previous) {
                self.retire(update);
                return;
            }
            if old.key() != observation.key() {
                // A positive displayed bit can survive only this single
                // independently witnessed transition for the selected card.
                let continued = confirmed
                    && previous.status() == Status::Pin
                    && next.status() == Status::Ready
                    && old.key().epoch.checked_add(1) == Some(observation.key().epoch)
                    && observation.key().card_event == observation.boundary()
                    && observation.boundary() > previous.events();
                if !continued {
                    self.retire(update);
                    return;
                }
                self.carried = true;
            }
            if previous != next {
                self.clear_domains(update);
            }
        }
        self.current = Some(observation);
    }

    fn next_read(&mut self, mode: Mode, update: &mut Update) {
        match self.query(mode, self.serial, self.now_ns) {
            Ok(query) => {
                self.pending = Some(Pending::Read(query));
                update.query = Some(query);
            }
            Err(_) => self.fail(Failure::Failed, update),
        }
    }

    fn result(&mut self, query: Query, observed: u64, reading: Reading, update: &mut Update) {
        if self.now_ns >= query.deadline_ns
            || query.key.is_some_and(|key| query.issued_ns < key.run_ns)
            || observed < query.issued_ns
            || (query.mode == Mode::Readback && observed == query.issued_ns)
            || observed > self.now_ns
            || self.current.map(Observation::key) != query.key
        {
            self.fail(Failure::Failed, update);
            return;
        }
        match (query.mode, reading) {
            (Mode::Primary, Reading::Primary { lock, events }) => {
                if events <= self.primary_floor
                    || events < self.primary_events
                    || (events == self.primary_events && self.primary != lock)
                {
                    self.fail(Failure::Failed, update);
                    return;
                }
                self.primary(lock, events, update);
                if self.retired {
                    return;
                }
                let result = match lock {
                    Lock::Ready => Ok(()),
                    Lock::Pin | Lock::Puk => Err(Failure::StillLocked),
                    _ => Err(Failure::Failed),
                };
                self.finish(result, update);
            }
            (Mode::Packet, Reading::Packet { reg, act })
            | (Mode::Circuit, Reading::Circuit { reg, act }) => {
                if self.domains {
                    if let Some(event) = self.current {
                        update.domain = Some(DomainEvent::Receive {
                            event: event.sample(),
                            op: if query.mode == Mode::Packet { 3 } else { 2 },
                            issued: query.issued_ns,
                            observed,
                            reg,
                            act,
                        });
                    }
                }
                let next = if query.mode == Mode::Packet {
                    Mode::Circuit
                } else {
                    Mode::Facility
                };
                self.next_read(next, update);
            }
            (Mode::Facility, Reading::Facility(enabled)) => {
                self.facility = Some(enabled);
                self.facility_issued_ns = query.issued_ns;
                self.carried = false;
                update.refresh =
                    Monitor::refresh_mode(!self.retired, self.current.map(Observation::sample));
                if self.domains {
                    update.domain = self.current.map(|o| DomainEvent::Confirm(o.sample()));
                }
                self.pending = None;
            }
            (Mode::Check, Reading::Facility(enabled))
                if self.facility == Some(enabled) && self.target == Some(!enabled) =>
            {
                // Wait for external evidence only. No command or permission
                // to change a setting is emitted by this state transition.
                if let Ok(deadline_ns) = secondary_deadline(self.now_ns) {
                    self.pending = Some(Pending::Acknowledgement {
                        since: self.now_ns,
                        deadline_ns,
                    });
                } else {
                    self.fail(Failure::Failed, update);
                }
            }
            (Mode::Readback, Reading::Facility(enabled)) if self.target == Some(enabled) => {
                self.facility = Some(enabled);
                self.carried = false;
                update.refresh =
                    Monitor::refresh_mode(!self.retired, self.current.map(Observation::sample));
                self.finish(Ok(()), update);
            }
            _ => self.fail(Failure::Failed, update),
        }
    }

    pub fn observe(
        &mut self,
        binding: Binding,
        owner_epoch: u32,
        now_ns: u64,
        event: Event,
    ) -> Result<Update, Error> {
        self.validate(binding, owner_epoch, now_ns)?;
        // A foreign stream must not consume this owner's pending reply, even
        // when its event arrives exactly at the local deadline.
        if matches!(
            (&event, binding.slot),
            (Event::Primary { .. }, Slot::Two) | (Event::Secondary { .. }, Slot::One)
        ) {
            return Err(Error::WrongState);
        }
        let before = self.properties();
        let mut update = Update::default();
        // A callback must match its pending operation before it can consume
        // the timeout. A tick or ambient observation can expire it directly.
        if !matches!(event, Event::Result { .. } | Event::Acknowledged { .. })
            && self.deadline_ns().is_some_and(|end| now_ns >= end)
        {
            self.fail(Failure::Failed, &mut update);
        }
        match event {
            Event::Primary { lock, events } => self.primary(lock, events, &mut update),
            Event::Secondary {
                observation,
                confirmed_transition,
            } => self.secondary(observation, confirmed_transition, &mut update),
            Event::Result {
                query,
                observed_ns,
                reading,
            } => {
                if !matches!(self.pending, Some(Pending::Read(wanted)) if query == wanted) {
                    return Err(Error::Stale);
                }
                self.now_ns = now_ns;
                self.result(query, observed_ns, reading, &mut update);
            }
            Event::Acknowledged {
                serial,
                observed_ns,
                outcome,
            } => {
                let Some(Pending::Acknowledgement { since, deadline_ns }) = self.pending else {
                    return Err(Error::Stale);
                };
                if serial != self.serial {
                    return Err(Error::Stale);
                }
                self.now_ns = now_ns;
                if now_ns >= deadline_ns
                    || outcome != Outcome::Confirmed
                    || observed_ns <= since
                    || observed_ns > now_ns
                {
                    self.fail(Failure::Failed, &mut update);
                } else {
                    self.next_read(Mode::Readback, &mut update);
                }
            }
            Event::Unavailable => self.retire(&mut update),
            Event::Tick => {}
        }
        self.now_ns = now_ns;
        Ok(self.changed(before, update))
    }
}
