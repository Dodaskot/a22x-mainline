// SPDX-License-Identifier: GPL-2.0-or-later
//! One asynchronous SIM2 inspection per owner. The transport supplies fresh
//! snapshots and carries each packet at most once. There is no I/O here.
use crate::{
    port::POLL_NS, Binding, DomainEvent, Error, Event, Mode, Observation, Query, Reading, Receipt,
    Request as Intent, Slot, State, Status,
};
use a22x_profile_auto::{Clocks, MAX_CLOCK_DRIFT_NS};

const MAX_AGE_NS: u64 = 8_000_000_000;

/// The owner verifies publication, connection identity and current driver
/// health before supplying each independently crosschecked observation.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Witness {
    pub binding: Binding,
    pub owner_epoch: u32,
    pub event: Observation,
    pub boot_ns: u64,
    pub monotonic_ns: u64,
    pub radio_on: bool,
}
impl Witness {
    pub fn new(
        binding: Binding,
        owner_epoch: u32,
        event: Observation,
        clocks: Clocks,
        radio_on: bool,
    ) -> Self {
        Self {
            binding,
            owner_epoch,
            event,
            boot_ns: clocks.boottime_ns,
            monotonic_ns: clocks.monotonic_ns,
            radio_on,
        }
    }

    fn clocks(self) -> Clocks {
        Clocks {
            boottime_ns: self.boot_ns,
            monotonic_ns: self.monotonic_ns,
        }
    }
}

// BOOTTIME includes suspend. A sample between the PS and CS replies can
// be close to each one while the two replies are too far apart to join.
#[derive(Clone, Copy)]
struct ClockWindow {
    last: Clocks,
    min_offset: u64,
    max_offset: u64,
}

impl ClockWindow {
    fn begin(now: Clocks) -> Option<Self> {
        let offset = now.boottime_ns.checked_sub(now.monotonic_ns)?;
        (now.boottime_ns != u64::MAX).then_some(Self {
            last: now,
            min_offset: offset,
            max_offset: offset,
        })
    }

    fn advance(self, now: Clocks) -> Option<Self> {
        if now.boottime_ns < self.last.boottime_ns || now.monotonic_ns < self.last.monotonic_ns {
            return None;
        }
        let mut next = Self::begin(now)?;
        next.min_offset = next.min_offset.min(self.min_offset);
        next.max_offset = next.max_offset.max(self.max_offset);
        (next.max_offset - next.min_offset < MAX_CLOCK_DRIFT_NS).then_some(next)
    }
}

/// One diagnostic request, issued solely by the inspection. Transport code
/// can borrow the fields, but cannot splice the bytes of another issuance
/// into the owned request, change its owner, or construct another request.
///
/// ```compile_fail
/// use a22x_sim_settings::start::Request;
/// fn replace(mut issued: Request, other: &Request) {
///     issued.bytes = other.bytes;
/// }
/// ```
/// ```compile_fail
/// use a22x_sim_settings::start::Request;
/// fn retag(mut issued: Request) {
///     issued.query.owner_epoch = 1;
/// }
/// ```
#[must_use]
pub struct Request(pub(crate) Encoded);

/// Read-only projection of an issued packet. The transport takes Request
/// by value, never this projection.
pub struct Encoded {
    pub query: Query,
    pub bytes: [u8; 56],
}

impl std::ops::Deref for Request {
    type Target = Encoded;
    fn deref(&self) -> &Encoded {
        &self.0
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        self.0.bytes.fill(0);
        std::hint::black_box(&self.0.bytes);
    }
}

/// Evidence of two independent negative registrations. The setting is an
/// observation. Neither it nor this record authorizes any radio operation.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Dormant {
    pub binding: Binding,
    pub owner_epoch: u32,
    pub event: Observation,
    pub boot_ns: u64,
    pub monotonic_ns: u64,
    pub enabled: bool,
    pub cs: (u8, u8),
    pub ps: (u8, u8),
}

/// Four MM display properties only. No driver event, transport command,
/// service readiness or registration witness can be obtained from this.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DisplayDomains {
    pub modem_state: i32,
    pub registration: u32,
    pub access_technologies: u32,
    pub active: bool,
}

#[derive(Clone, Copy)]
struct DisplayReceipt {
    fields: DisplayDomains,
    clocks: ClockWindow,
}

impl DisplayReceipt {
    // The owner accepts this inspection only before either unsolicited
    // domain has appeared. Never override even one existing driver value.
    fn completed(start: &Start) -> Option<Self> {
        let event = start.last.event.sample();
        if event.ps().is_some() || event.cs().is_some() {
            return None;
        }
        let mut registration = None;
        let mut access = 0;
        for (reg, act) in [start.packet?, start.circuit?] {
            let bit = match act {
                1 => 1 << 1,
                2 => 1 << 3,
                3 => 1 << 4,
                33 => 1 << 14,
                255 if !matches!(reg, 2 | 6) => 0,
                _ => return None,
            };
            let value = match reg {
                1 | 3 | 4 => continue,
                2 => 1,
                6 => 5,
                _ => return None,
            };
            if registration.replace(value).is_some_and(|old| old != value) {
                return None;
            }
            access |= bit;
        }
        Some(Self {
            fields: DisplayDomains {
                modem_state: 8,
                registration: registration?,
                access_technologies: access,
                active: true,
            },
            clocks: start.clocks,
        })
    }
}

/// A completed read of the public facility bit. A newer registration can
/// still describe this card. A different card, owner or connection cannot.
/// This object carries no dormant proof and cannot issue another request.
#[must_use]
pub struct Facility {
    binding: Binding,
    owner_epoch: u32,
    last: Option<Observation>,
    enabled: bool,
    display: Option<DisplayReceipt>,
}

impl Facility {
    /// Keep a verified zero distinct from a missing observation. Only bit
    /// zero belongs to this setting in EnabledFacilityLocks.
    pub fn mask(&self, owner: Binding, epoch: u32, current: Observation) -> Option<u32> {
        let last = self.last?;
        (owner == self.binding
            && epoch == self.owner_epoch
            && current.key() == last.key()
            && current.sample().status() == Status::Ready
            && current.sample().follows(last.sample()))
        .then_some(u32::from(self.enabled))
    }

    /// Advance the publication floor. Losing a witness permanently retires
    /// this observation, even if an old callback supplies the original row.
    pub fn observe(&mut self, owner: Binding, epoch: u32, current: Observation) -> Option<u32> {
        let mask = self.mask(owner, epoch, current);
        if mask.is_none() || self.last != Some(current) {
            self.clear_display();
        }
        self.last = mask.map(|_| current);
        mask
    }

    fn current_display(
        &self,
        owner: Binding,
        epoch: u32,
        current: Observation,
        now: Clocks,
    ) -> Option<DisplayReceipt> {
        if self.binding != owner || self.owner_epoch != epoch || self.last != Some(current) {
            return None;
        }
        let mut display = self.display?;
        display.clocks = display.clocks.advance(now)?;
        Some(display)
    }

    /// A pure getter for a current publication. The owner also checks the
    /// live pair, radio and absence of an active bearer before using it.
    pub fn display(
        &self,
        owner: Binding,
        epoch: u32,
        current: Observation,
        now: Clocks,
    ) -> Option<DisplayDomains> {
        Some(self.current_display(owner, epoch, current, now)?.fields)
    }

    /// Advance both clocks on every admitted owner observation. Loss of
    /// continuity permanently withdraws only the supplemental display.
    pub fn observe_display(
        &mut self,
        owner: Binding,
        epoch: u32,
        current: Observation,
        now: Clocks,
    ) -> Option<DisplayDomains> {
        self.display = self.current_display(owner, epoch, current, now);
        Some(self.display?.fields)
    }

    /// External packet evidence can precede the next v2 event. Its arrival
    /// ends this supplement without forgetting the independent facility bit.
    pub fn clear_display(&mut self) {
        self.display = None;
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
#[must_use]
pub enum Step {
    /// Earliest passive read in BOOTTIME ns. The original deadline remains.
    Wait(u64),
    /// Call take once with an updated observation for the next operation.
    Next,
    Complete(Option<Dormant>),
}

enum Phase {
    First,
    Next {
        previous: Query,
        observed: u64,
        reading: Reading,
    },
    Issued(Query),
    Waiting(Query, u64),
    Reading(Query),
    Complete(Option<Dormant>),
    Closed,
}

pub struct Start {
    state: State,
    clocks: ClockWindow,
    last: Witness,
    serial: u64,
    packet: Option<(u8, u8)>,
    circuit: Option<(u8, u8)>,
    phase: Phase,
}

impl Start {
    pub fn new(w: Witness, serial: u64) -> Result<Self, Error> {
        let event = w.event.sample();
        if w.binding.slot != Slot::Two || !w.radio_on || event.status() != Status::Ready {
            return Err(Error::WrongState);
        }
        if matches!(serial, 0 | u64::MAX)
            || w.binding.generation == u64::MAX
            || w.owner_epoch == u32::MAX
            || w.boot_ns.min(w.monotonic_ns) < w.event.key().run_ns
        {
            return Err(Error::InvalidArgs);
        }
        let mut state = State::new(w.binding, w.owner_epoch)?;
        let _ = state.observe(
            w.binding,
            w.owner_epoch,
            w.boot_ns,
            Event::Secondary {
                observation: w.event,
                confirmed_transition: false,
            },
        )?;
        Ok(Self {
            state,
            clocks: ClockWindow::begin(w.clocks()).ok_or(Error::InvalidArgs)?,
            last: w,
            serial,
            packet: None,
            circuit: None,
            phase: Phase::First,
        })
    }

    fn next_clocks(&self, w: Witness) -> Option<ClockWindow> {
        if w.binding != self.last.binding
            || w.owner_epoch != self.last.owner_epoch
            || !w.radio_on
            || w.event != self.last.event
        {
            return None;
        }
        self.clocks.advance(w.clocks())
    }

    // Consume first. Every error, including an unexpected second take or a
    // lost write completion, leaves this owner unable to issue another packet.
    fn take_phase(&mut self) -> Result<Phase, Error> {
        if matches!(self.phase, Phase::Closed | Phase::Complete(_)) {
            return Err(Error::WrongState);
        }
        Ok(std::mem::replace(&mut self.phase, Phase::Closed))
    }

    fn consume(&mut self, w: Witness) -> Result<Phase, Error> {
        let prior = self.take_phase()?;
        self.clocks = self.next_clocks(w).ok_or(Error::Stale)?;
        self.last = w;
        Ok(prior)
    }

    /// Issue before the external submission. On busy, short, uncertain or
    /// rejected delivery use sent(false) or abort. Never submit the bytes twice.
    pub fn take(&mut self, w: Witness) -> Result<Request, Error> {
        let (update, expected) = match self.consume(w)? {
            Phase::First => (
                self.state.prepare(
                    w.binding,
                    w.owner_epoch,
                    self.serial,
                    w.boot_ns,
                    Intent::Inspect,
                )?,
                Mode::Packet,
            ),
            Phase::Next {
                previous,
                observed,
                reading,
            } => {
                if w.boot_ns >= previous.deadline_ns {
                    return Err(Error::Timeout);
                }
                if w.boot_ns <= observed {
                    return Err(Error::Stale);
                }
                let next = if previous.mode == Mode::Packet {
                    Mode::Circuit
                } else {
                    Mode::Facility
                };
                // Advance State only at issuance, so the new timestamp belongs
                // to this packet even when the owner deferred its callback.
                let event = Event::Result {
                    query: previous,
                    observed_ns: observed,
                    reading,
                };
                (
                    self.state
                        .observe(w.binding, w.owner_epoch, w.boot_ns, event)?,
                    next,
                )
            }
            _ => return Err(Error::InProgress),
        };
        let query = update.query.ok_or(Error::Protocol)?;
        let key = w.event.key();
        if query.mode != expected
            || query.key != Some(key)
            || query.issued_ns != w.boot_ns
            || query.deadline_ns == u64::MAX
        {
            return Err(Error::Protocol);
        }
        let request = query.packet()?;
        self.phase = Phase::Issued(query);
        Ok(request)
    }

    fn wait(&mut self, q: Query) -> u64 {
        let at = self.last.boot_ns.saturating_add(POLL_NS).min(q.deadline_ns);
        self.phase = Phase::Waiting(q, at);
        at
    }

    /// Accepted means one complete write of 56 bytes. Returns BOOTTIME ns.
    pub fn sent(&mut self, w: Witness, query: Query, accepted: bool) -> Result<u64, Error> {
        let Phase::Issued(q) = self.consume(w)? else {
            return Err(Error::WrongState);
        };
        if q != query {
            return Err(Error::Stale);
        }
        if !accepted {
            return Err(Error::Aborted);
        }
        if w.boot_ns >= q.deadline_ns {
            return Err(Error::Timeout);
        }
        Ok(self.wait(q))
    }

    /// Record the owner's clocks even on an early turn. This cannot spend
    /// a wake, move the deadline, or replace the fresh pre-read witness.
    pub fn read_due(&mut self, now: Clocks) -> Result<bool, Error> {
        let Phase::Waiting(query, at) = self.take_phase()? else {
            return Err(Error::WrongState);
        };
        self.clocks = self.clocks.advance(now).ok_or(Error::Stale)?;
        if now.boottime_ns >= query.deadline_ns {
            return Err(Error::Timeout);
        }
        self.phase = Phase::Waiting(query, at);
        Ok(now.boottime_ns >= at)
    }

    /// Spend this wake before opening the response. The post-read witness
    /// must follow this exact sample, including both clocks. On an I/O
    /// error the owner aborts the sequence without reopening the request.
    pub fn before_read(&mut self, w: Witness, query: Query) -> Result<(), Error> {
        let Phase::Waiting(q, at) = self.consume(w)? else {
            return Err(Error::WrongState);
        };
        if q != query {
            return Err(Error::Stale);
        }
        if w.boot_ns >= q.deadline_ns {
            return Err(Error::Timeout);
        }
        if w.boot_ns < at {
            return Err(Error::WrongState);
        }
        self.phase = Phase::Reading(q);
        Ok(())
    }

    /// Supply exactly one bounded transport record. Memory-backed owners
    /// may provide an atomic observation. MM brackets its live read using
    /// before_read and supplies a second witness here.
    pub fn receive(&mut self, w: Witness, query: Query, raw: &[u8]) -> Result<Step, Error> {
        if matches!(self.phase, Phase::Waiting(_, _)) {
            self.before_read(w, query)?;
        }
        let Phase::Reading(q) = self.consume(w)? else {
            return Err(Error::WrongState);
        };
        if q != query {
            return Err(Error::Stale);
        }
        if w.boot_ns >= q.deadline_ns {
            return Err(Error::Timeout);
        }
        if !matches!(q.mode, Mode::Packet | Mode::Circuit | Mode::Facility) {
            return Err(Error::Protocol);
        }
        match q.receipt(raw, w.boot_ns)? {
            Receipt::Pending => Ok(Step::Wait(self.wait(q))),
            Receipt::Domain {
                observed_ns,
                reg,
                act,
            } => {
                let reading = if q.mode == Mode::Packet {
                    self.packet = Some((reg, act));
                    Reading::Packet { reg, act }
                } else {
                    self.circuit = Some((reg, act));
                    Reading::Circuit { reg, act }
                };
                self.phase = Phase::Next {
                    previous: q,
                    observed: observed_ns,
                    reading,
                };
                Ok(Step::Next)
            }
            Receipt::Facility {
                observed_ns,
                enabled,
            } => {
                let event = Event::Result {
                    query: q,
                    observed_ns,
                    reading: Reading::Facility(enabled),
                };
                let update = self
                    .state
                    .observe(w.binding, w.owner_epoch, w.boot_ns, event)?;
                if update.domain != Some(DomainEvent::Confirm(w.event.sample()))
                    || update.query.is_some()
                    || self.state.facility() != Some(enabled)
                {
                    return Err(Error::Protocol);
                }
                let cs = self.circuit.ok_or(Error::Protocol)?;
                let ps = self.packet.ok_or(Error::Protocol)?;
                let event = w.event.sample();
                let eligible =
                    event.cs().is_none() && event.ps().is_none() && cs == (1, 255) && ps == cs;
                let proof = eligible.then_some(Dormant {
                    cs,
                    ps,
                    binding: w.binding,
                    owner_epoch: w.owner_epoch,
                    event: w.event,
                    boot_ns: w.boot_ns,
                    monotonic_ns: w.monotonic_ns,
                    enabled,
                });
                self.phase = Phase::Complete(proof);
                Ok(Step::Complete(proof))
            }
            Receipt::Acknowledged { .. } => Err(Error::Protocol),
        }
    }

    pub fn abort(&mut self) {
        self.phase = Phase::Closed;
    }

    /// The observed setting, including a confirmed zero, even when the two
    /// registrations were not both negative. This is not a freshness proof.
    pub fn enabled(&self) -> Option<bool> {
        if matches!(self.phase, Phase::Complete(_)) {
            self.state.facility()
        } else {
            None
        }
    }

    /// Consume the completed inspection, including a non-dormant result.
    /// No intermediate, aborted or partial response may populate the view.
    pub fn into_facility(self) -> Option<Facility> {
        Some(Facility {
            binding: self.last.binding,
            owner_epoch: self.last.owner_epoch,
            last: Some(self.last.event),
            enabled: self.enabled()?,
            display: DisplayReceipt::completed(&self),
        })
    }

    /// Recheck immediately before using the observation. The owner retires
    /// this instance on loss of its binding, policy or confirmed card.
    pub fn proof(&self, w: Witness) -> Option<Dormant> {
        let Phase::Complete(Some(p)) = self.phase else {
            return None;
        };
        self.next_clocks(w)?;
        (w.boot_ns - p.boot_ns < MAX_AGE_NS && w.monotonic_ns - p.monotonic_ns < MAX_AGE_NS)
            .then_some(p)
    }

    pub fn wake_ns(&self) -> Option<u64> {
        match self.phase {
            Phase::First | Phase::Next { .. } => Some(self.last.boot_ns),
            Phase::Issued(q) | Phase::Reading(q) => Some(q.deadline_ns),
            Phase::Waiting(_, at) => Some(at),
            Phase::Complete(_) | Phase::Closed => None,
        }
    }
}
