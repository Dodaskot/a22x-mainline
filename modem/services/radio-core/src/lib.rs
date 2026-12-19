//! Pure single-writer policy. Caller owns clocks, event sources, bus names,
//! driver generations, durable claims, marker updates and all dispatch.
#![forbid(unsafe_code)]
#![doc = include_str!("../README.uk.md")]

pub mod access;
pub mod events;
pub mod modes;
pub use a22x_telephony::{
    backend::Outcome,
    subscription::{Binding, Slot},
    Error,
};
pub use events::RadioEvents;
pub mod flight;
pub use flight::{DataChange, Ims, Power, Snapshot};
pub type Sample = Snapshot;
use flight::{Switches, FOLLOW_MAX_AGE_NS, FOLLOW_NS, IMS_GRACE_NS, RESELECT_NS, SLEEP_NS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Flight {
        ims: Ims,
        automatic_second: bool,
    },
    /// Delayed SIM2 callback for the specified confirmed SIM1 edge.
    /// Recheck owner, generation, port and switch evidence at dispatch.
    Follow {
        edge: u64,
        owns_name: bool,
        port_ready: bool,
    },
    /// Only a confirmed absent -> present tray edge, including a locked card.
    Inserted,
    Restore {
        edge: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Flight,
    Follow,
    Reselect,
    Restore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Idle,
    Wait {
        owner: Binding,
        serial: u64,
        until_ns: u64,
    },
    StopIms {
        owner: Binding,
        serial: u64,
        until_ns: u64,
    },
    Switch {
        owner: Binding,
        serial: u64,
        power: Power,
        reason: Reason,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Sample(Sample),
    Suspend,
    Resume,
    /// For Flight, Confirmed requires both the primary transition and
    /// its corresponding marker change. Use Unknown on an ambiguous result.
    Result {
        serial: u64,
        outcome: Outcome,
    },
    /// Independent evidence after an uncertain operation. A late reply alone
    /// cannot authorize this event. Requires a fresh sample for the same slot.
    Reconciled {
        serial: u64,
        actual: Power,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Update {
    /// On resume discard prior registration evidence, including UI supplements.
    Observed {
        awake: bool,
        resumed: bool,
    },
    Interrupted,
    Confirmed {
        owner: Binding,
        serial: u64,
    },
    /// Interrupt the secondary profile and receivers immediately, even
    /// when a second primary edge arrives before the delayed callback.
    FlightChanged {
        owner: Binding,
        serial: u64,
        power: Power,
        follow_ns: Option<u64>,
    },
    RestoreDue {
        owner: Binding,
        serial: u64,
        at_ns: u64,
    },
    Rejected {
        owner: Binding,
        serial: u64,
    },
    Uncertain {
        owner: Binding,
        serial: u64,
    },
    Reconciled {
        owner: Binding,
        serial: u64,
        matched: bool,
    },
}

#[derive(Default)]
struct Line {
    generation: u64,
    retired: bool,
    sample: Option<(u64, Sample)>,
    inserted: bool,
    quiet_mono: Option<u64>,
}

impl Line {
    fn accepts(&self, binding: Binding) -> bool {
        binding.generation != 0 && binding.generation == self.generation && !self.retired
    }
}

struct Operation {
    owner: Binding,
    serial: u64,
    power: Power,
    reason: Reason,
    automatic_second: bool,
    uncertain: bool,
}

struct Follow {
    edge: u64,
    power: Power,
    start_ns: u64,
    at_ns: u64,
}

struct Restore {
    edge: u64,
    at_ns: u64,
    due_mono: u64,
}

/// One state per bus owner. Both physical slots have independent binding
/// high-water marks. A single dispatch can be outstanding across the pair.
#[derive(Default)]
pub struct State {
    lines: [Line; 2],
    switches: Switches,
    serial: u64,
    last_ns: u64,
    last_mono: u64,
    sleep_mark: Option<u64>,
    suspended: bool,
    stop_at_mono: Option<u64>,
    grace_ns: Option<u64>,
    pending: Option<Operation>,
    follow: Option<Follow>,
    restore: Option<Restore>,
}

impl State {
    /// Last primary soft-block state. Absence of a sample is unknown.
    pub fn blocked(&self) -> Option<bool> {
        self.switches.blocked
    }

    /// Return the passive switch readback from one complete observation.
    /// A data-write receipt or a previous sample of the other line cannot
    /// establish that both current owners are ready after a flight boundary.
    pub fn flight_sample(&self, owners: [Option<Binding>; 2], boot_ns: u64) -> Option<Snapshot> {
        if self.suspended
            || self.pending.is_some()
            || self.follow.is_some()
            || self.restore.is_some()
            || self.grace_ns.is_some()
        {
            return None;
        }
        let primary = owners[0]?;
        let sample = self.fresh(primary, boot_ns).ok()?;
        if primary.slot != Slot::One || sample.change != DataChange::None {
            return None;
        }
        match owners[1] {
            Some(peer)
                if peer.slot == Slot::Two && self.fresh(peer, boot_ns).ok() == Some(sample) => {}
            None if self.needs_generation(Slot::Two) => {}
            _ => return None,
        }
        Some(sample)
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    /// Drop exactly one undelivered SIM2 timer, including when a fresh
    /// binding is unavailable. Never disturb a newer edge or an attempt.
    pub fn cancel_follow(&mut self, edge: u64) -> bool {
        self.follow.take_if(|f| f.edge == edge).is_some()
    }

    pub fn needs_generation(&self, slot: Slot) -> bool {
        let line = &self.lines[slot as usize];
        line.generation == 0 || line.retired
    }

    /// The caller validates the immutable card witness separately and must
    /// replace the binding when it changes. The driver run uses MONOTONIC.
    pub fn can_probe(
        &self,
        binding: Binding,
        now_ns: u64,
        run_ns: u64,
        port_ready: bool,
    ) -> Result<bool, Error> {
        if binding.slot != Slot::Two || run_ns == 0 {
            return Err(Error::InvalidArgs);
        }
        let sample = self.fresh(binding, now_ns)?;
        let quiet = self.line(binding)?.quiet_mono.ok_or(Error::WrongState)?;
        Ok(self.follow.is_none()
            && !self.busy()
            && self.switches.awake(sample)
            && sample.idle
            && port_ready
            && sample.monotonic_ns.saturating_sub(quiet) >= 2_000_000_000
            && sample.monotonic_ns.saturating_sub(run_ns) >= 16_000_000_000)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        if self.suspended || self.pending.is_some() {
            return None;
        }
        [
            self.grace_ns,
            self.follow.as_ref().map(|f| f.at_ns),
            self.restore
                .as_ref()
                .filter(|_| self.sleep_mark.is_some())
                .map(|r| r.at_ns),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// The owner must retain this fence across its own restart.
    pub fn uncertain(&self) -> Option<(Binding, u64)> {
        self.pending
            .as_ref()
            .filter(|p| p.uncertain)
            .map(|p| (p.owner, p.serial))
    }

    fn line(&self, binding: Binding) -> Result<&Line, Error> {
        let line = &self.lines[binding.slot as usize];
        if !line.accepts(binding) {
            return Err(Error::Stale);
        }
        Ok(line)
    }

    fn fresh(&self, binding: Binding, now_ns: u64) -> Result<Sample, Error> {
        let (at, sample) = self.line(binding)?.sample.ok_or(Error::WrongState)?;
        if now_ns != at || now_ns != self.last_ns {
            return Err(Error::Stale);
        }
        Ok(sample)
    }

    /// Retire the binding. An interrupted submission stays fenced until
    /// independently reconciled, including across a slot replacement.
    pub fn interrupt(&mut self, binding: Binding) -> Result<(), Error> {
        self.line(binding)?;
        let line = &mut self.lines[binding.slot as usize];
        line.retired = true;
        line.sample = None;
        if let Some(p) = self.pending.as_mut().filter(|p| p.owner == binding) {
            p.uncertain = true;
        }
        self.follow = None;
        if binding.slot == Slot::One {
            self.restore = None;
            self.grace_ns = None;
            self.stop_at_mono = None;
        }
        Ok(())
    }

    fn retire_all(&mut self) {
        for line in &mut self.lines {
            line.retired = true;
            line.sample = None;
        }
        self.restore = None;
        self.grace_ns = None;
        self.stop_at_mono = None;
    }

    /// Invalidate both generations and callbacks before a bus owner change.
    /// Any ambiguous operation is retained even after a new binding arrives.
    pub fn owner_lost(&mut self) {
        self.retire_all();
        self.sleep_boundary();
        self.suspended = false;
        self.switches = Switches::default();
    }

    fn sleep_boundary(&mut self) {
        for line in &mut self.lines {
            line.quiet_mono = None;
            line.sample = None;
        }
        if let Some(p) = &mut self.pending {
            p.uncertain = true;
        }
        self.grace_ns = None;
        self.follow = None;
        self.sleep_mark = None;
    }

    fn sample(&mut self, binding: Binding, now_ns: u64, sample: Sample) -> Result<Update, Error> {
        if self.suspended {
            return Err(Error::WrongState);
        }
        let mark = now_ns
            .checked_sub(sample.monotonic_ns)
            .ok_or(Error::InvalidArgs)?;
        if sample.monotonic_ns < self.last_mono {
            return Err(Error::Stale);
        }
        if sample.change != DataChange::None
            && (binding.slot != Slot::One
                || sample.data_off != (sample.change == DataChange::Disable))
        {
            return Err(Error::InvalidArgs);
        }
        let idx = binding.slot as usize;
        let old = &self.lines[idx];
        if !old.accepts(binding) {
            if binding.generation <= old.generation {
                return Err(Error::Stale);
            }
            if old.generation != 0 && !old.retired {
                self.interrupt(Binding {
                    slot: binding.slot,
                    generation: old.generation,
                })?;
            }
            self.lines[idx] = Line {
                generation: binding.generation,
                ..Line::default()
            };
        }
        let resumed = self
            .sleep_mark
            .is_some_and(|last| mark.abs_diff(last) >= SLEEP_NS);
        if resumed {
            self.sleep_boundary();
        }
        // GLib scheduled the hot-swap delay on MONOTONIC. Do not spend
        // that interval while asleep. Expose its rebased BOOTTIME target.
        if let Some(restore) = &mut self.restore {
            restore.at_ns = restore.due_mono.saturating_add(mark);
        }
        self.sleep_mark.get_or_insert(mark);
        self.last_mono = sample.monotonic_ns;
        self.lines[idx].sample = Some((now_ns, sample));
        self.lines[idx]
            .quiet_mono
            .get_or_insert(sample.monotonic_ns);
        if binding.slot == Slot::One {
            self.switches.observe(sample);
            // A data reversal can end the IMS grace before its timer
            // fires, including in the first primary sample after sleep.
            if sample.radio == Power::Off || self.switches.desired(sample) == Power::On {
                self.grace_ns = None;
                self.stop_at_mono = None;
            }
        }
        Ok(Update::Observed {
            awake: self.switches.awake(sample),
            resumed,
        })
    }

    pub fn observe(
        &mut self,
        binding: Binding,
        now_ns: u64,
        event: Event,
    ) -> Result<Update, Error> {
        if now_ns < self.last_ns {
            return Err(Error::Stale);
        }
        let update = match event {
            Event::Sample(sample) => self.sample(binding, now_ns, sample)?,
            Event::Suspend | Event::Resume => {
                self.line(binding)?;
                self.suspended = event == Event::Suspend;
                self.sleep_boundary();
                Update::Interrupted
            }
            Event::Result { serial, outcome } => self.complete(binding, now_ns, serial, outcome)?,
            Event::Reconciled { serial, actual } => {
                let sample = self.fresh(binding, now_ns)?;
                let action = self.pending.as_ref().ok_or(Error::Stale)?;
                if !action.uncertain || action.serial != serial || action.owner.slot != binding.slot
                {
                    return Err(Error::Stale);
                }
                if action.reason == Reason::Flight && actual != sample.radio {
                    return Err(Error::WrongState);
                }
                let owner = action.owner;
                let matched = action.power == actual;
                if action.reason == Reason::Flight && action.owner == binding {
                    self.retire_all();
                }
                self.pending = None;
                self.lines[binding.slot as usize].sample = None;
                Update::Reconciled {
                    owner,
                    serial,
                    matched,
                }
            }
        };
        self.last_ns = now_ns;
        Ok(update)
    }

    fn complete(
        &mut self,
        binding: Binding,
        now_ns: u64,
        serial: u64,
        outcome: Outcome,
    ) -> Result<Update, Error> {
        self.line(binding)?;
        let p = self.pending.as_mut().ok_or(Error::Stale)?;
        if p.owner != binding || p.serial != serial || p.uncertain {
            return Err(Error::Stale);
        }
        let update = match outcome {
            Outcome::Unknown => {
                p.uncertain = true;
                if p.reason == Reason::Flight {
                    self.retire_all();
                    self.follow = None;
                }
                return Ok(Update::Uncertain {
                    owner: binding,
                    serial,
                });
            }
            Outcome::Rejected => Update::Rejected {
                owner: binding,
                serial,
            },
            Outcome::Confirmed => match p.reason {
                Reason::Flight => {
                    let follow_ns = if p.automatic_second {
                        let at_ns = now_ns.checked_add(FOLLOW_NS).ok_or(Error::InvalidArgs)?;
                        self.follow = Some(Follow {
                            edge: serial,
                            power: p.power,
                            start_ns: now_ns,
                            at_ns,
                        });
                        Some(at_ns)
                    } else {
                        self.follow = None;
                        None
                    };
                    let power = p.power;
                    self.retire_all();
                    Update::FlightChanged {
                        owner: binding,
                        serial,
                        power,
                        follow_ns,
                    }
                }
                Reason::Reselect => {
                    let at_ns = now_ns.checked_add(RESELECT_NS).ok_or(Error::InvalidArgs)?;
                    self.restore = Some(Restore {
                        edge: serial,
                        at_ns,
                        due_mono: at_ns - self.sleep_mark.ok_or(Error::WrongState)?,
                    });
                    Update::RestoreDue {
                        owner: binding,
                        serial,
                        at_ns,
                    }
                }
                Reason::Follow | Reason::Restore => Update::Confirmed {
                    owner: binding,
                    serial,
                },
            },
        };
        self.pending = None;
        self.lines[binding.slot as usize].sample = None;
        Ok(update)
    }

    /// Use the same BOOTTIME timestamp as the independently checked sample.
    /// Only Switch consumes a dispatch serial. No bytes are formed here.
    pub fn prepare(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        request: Request,
    ) -> Result<Intent, Error> {
        if serial <= self.serial {
            return Err(Error::Stale);
        }
        if self.pending.is_some() {
            return Err(Error::InProgress);
        }
        let sample = self.fresh(binding, now_ns)?;
        let mut automatic_second = false;
        let (power, reason) = match (binding.slot, request) {
            (
                Slot::One,
                Request::Flight {
                    ims,
                    automatic_second: enabled,
                },
            ) => {
                let desired = self.switches.desired(sample);
                if desired == sample.radio || desired == Power::On || ims == Ims::Down {
                    self.grace_ns = None;
                    self.stop_at_mono = None;
                    if desired == sample.radio {
                        return Ok(Intent::Idle);
                    }
                } else {
                    let (at, stop) = match ims {
                        Ims::Stopping { since_monotonic_ns } => (since_monotonic_ns, false),
                        Ims::Running => (
                            self.stop_at_mono.unwrap_or(sample.monotonic_ns),
                            self.stop_at_mono.is_none(),
                        ),
                        Ims::Down => unreachable!(),
                    };
                    let elapsed = sample
                        .monotonic_ns
                        .checked_sub(at)
                        .ok_or(Error::InvalidArgs)?;
                    if elapsed < IMS_GRACE_NS {
                        let until_ns = now_ns
                            .checked_add(IMS_GRACE_NS - elapsed)
                            .ok_or(Error::InvalidArgs)?;
                        self.stop_at_mono = Some(at);
                        self.grace_ns = Some(until_ns);
                        return Ok(if stop {
                            Intent::StopIms {
                                owner: binding,
                                serial,
                                until_ns,
                            }
                        } else {
                            Intent::Wait {
                                owner: binding,
                                serial,
                                until_ns,
                            }
                        });
                    }
                    self.grace_ns = None;
                }
                automatic_second = enabled;
                (desired, Reason::Flight)
            }
            (
                Slot::Two,
                Request::Follow {
                    edge,
                    owns_name,
                    port_ready,
                },
            ) => {
                let f = self
                    .follow
                    .as_ref()
                    .filter(|f| f.edge == edge)
                    .ok_or(Error::Stale)?;
                if now_ns < f.at_ns {
                    return Ok(Intent::Wait {
                        owner: binding,
                        serial,
                        until_ns: f.at_ns,
                    });
                }
                let (start, power) = (f.start_ns, f.power);
                self.follow = None;
                if now_ns - start >= FOLLOW_MAX_AGE_NS {
                    return Err(Error::Timeout);
                }
                if !owns_name
                    || !port_ready
                    || sample.radio != power
                    || (power == Power::On && !self.switches.awake(sample))
                {
                    return Err(Error::WrongState);
                }
                (power, Reason::Follow)
            }
            (Slot::One, Request::Inserted) => {
                let line = &mut self.lines[Slot::One as usize];
                if line.inserted {
                    return Err(Error::Stale);
                }
                line.inserted = true;
                if !self.switches.awake(sample) {
                    return Ok(Intent::Idle);
                }
                (Power::Off, Reason::Reselect)
            }
            (Slot::One, Request::Restore { edge }) => {
                let r = self
                    .restore
                    .as_ref()
                    .filter(|r| r.edge == edge)
                    .ok_or(Error::Stale)?;
                if sample.monotonic_ns < r.due_mono {
                    return Ok(Intent::Wait {
                        owner: binding,
                        serial,
                        until_ns: r.at_ns,
                    });
                }
                self.restore = None;
                if !self.switches.awake(sample) {
                    return Err(Error::WrongState);
                }
                (Power::On, Reason::Restore)
            }
            _ => return Err(Error::InvalidArgs),
        };
        self.serial = serial;
        self.lines[binding.slot as usize].sample = None;
        self.pending = Some(Operation {
            owner: binding,
            serial,
            power,
            reason,
            automatic_second,
            uncertain: false,
        });
        Ok(Intent::Switch {
            owner: binding,
            serial,
            power,
            reason,
        })
    }
}
