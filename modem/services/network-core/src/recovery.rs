use crate::{
    data_owner, need,
    nm::{Bound, Link, Modem, Read},
    primary::card_events,
    snapshot::{checked_pair, Policy},
    within, Binding, Error, Event, FinalRead, Lane, Operation, Outcome, Slot, Status, IFACE,
    MODEMS, PORTS, SEC,
};

const SIM: &str = "/org/freedesktop/ModemManager1/SIM/0";
const BEARER: &str = "/org/freedesktop/ModemManager1/Bearer/0";
const BUDGET: u64 = 2 * SEC;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Watch,
    Up,
    Down,
}

#[derive(Clone, Copy)]
pub struct OtherModem<'a> {
    pub port: &'a str,
    pub has_bearers: bool,
    pub simple: bool,
}

#[derive(Clone, Copy)]
pub struct Plane {
    pub lane: Lane,
    pub selected: Option<Slot>,
    pub connected: bool,
}

/// Local MM and packet state sampled independently at each end of the NM
/// walk. addresses is an exact canonical token for the full alias, including
/// resolvers. It lives only for an Up check.
#[derive(Clone, Copy)]
pub struct Evidence<'a> {
    pub revision: u64,
    pub owns_name: bool,
    pub present: bool,
    pub internet_held: bool,
    pub ready: bool,
    pub data_off: bool,
    pub radio_off: bool,
    pub session: bool,
    pub connected: bool,
    pub other: Option<OtherModem<'a>>,
    pub plane: Option<Plane>,
    pub modem: Modem<'a>,
    pub sim: &'a str,
    pub sim_slots: &'a [&'a str],
    pub primary_slot: u32,
    pub primary_port: &'a str,
    pub unlocked: bool,
    pub active_sim: bool,
    pub bearer_interface: &'a str,
    pub bearers: &'a [&'a str],
    pub mms_busy: bool,
    pub cards: &'a str,
    pub status: Status,
    pub alias_exists: bool,
    pub addresses: &'a [u8],
}

#[derive(PartialEq, Eq)]
struct Scope {
    first: u64,
    events: u32,
    device: Box<str>,
    per_sim: bool,
}

#[derive(PartialEq, Eq)]
struct Stamp {
    scope: Scope,
    revision: u64,
    status: Status,
    addresses: Box<[u8]>,
}

/// SIM1 in the first holder. The modem may list the second holder as well,
/// always empty here: that SIM belongs to the other modem.
fn own_holder(slots: &[&str]) -> bool {
    matches!(slots, [SIM] | [SIM, "/"])
}

impl Evidence<'_> {
    fn stamp(self, mode: Mode) -> Result<Stamp, Error> {
        need(
            self.owns_name
                && self.present
                && !self.internet_held
                && self.ready
                && !self.data_off
                && !self.radio_off
                && self.session == (mode != Mode::Down)
                && self.connected == (mode == Mode::Watch),
        )?;
        let per_sim = self.plane.is_some();
        if let Some(other) = self.other {
            need(
                !other.has_bearers
                    && if per_sim {
                        other.port == PORTS[1]
                    } else {
                        other.port.is_empty() && !other.simple
                    },
            )?;
        }
        if let Some(plane) = self.plane {
            need(
                plane.lane.slot == Slot::One
                    && plane.lane.want == 0
                    && !plane.connected
                    && (mode == Mode::Down
                        || data_owner(Some(plane.lane), plane.selected) == Some(Slot::One)),
            )?;
        }
        need(
            self.sim == SIM
                && own_holder(self.sim_slots)
                && self.primary_slot == 1
                && self.primary_port == if per_sim { PORTS[0] } else { IFACE }
                && self.modem.matches_slot(Slot::One)
                && self.unlocked
                && self.active_sim,
        )?;
        if mode == Mode::Watch {
            need(self.bearer_interface == IFACE && self.bearers.contains(&BEARER))?;
        } else {
            need(!self.mms_busy)?;
        }
        let events = card_events(self.cards)?;
        let first = self.status.stamps_ms[0].ok_or(Error::Protocol)?;
        let pdn = self.status.pdn.ok_or(Error::Protocol)?;
        need(
            first > 0
                && first <= u64::from(u32::MAX)
                && (pdn == 5) == (mode != Mode::Down)
                && self.status.healthy()
                && self.status.state.is_some(),
        )?;
        if mode != Mode::Down {
            need(self.status.registered() && self.alias_exists)?;
        }
        let addresses = if mode == Mode::Up {
            need(!self.addresses.is_empty())?;
            self.addresses.into()
        } else {
            Box::default()
        };
        Ok(Stamp {
            scope: Scope {
                first,
                events,
                device: self.modem.device_id.into(),
                per_sim,
            },
            revision: self.revision,
            status: self.status,
            addresses,
        })
    }
}

/// A pair of independently read snapshots and the final directed checks.
pub struct Survey<'a> {
    pub owner: &'a str,
    pub first: Read<'a>,
    pub second: Read<'a>,
    pub end: FinalRead<'a>,
    pub fresh: Evidence<'a>,
}

pub enum Action<'a> {
    Remembered,
    Activate {
        owner: &'a str,
        path: &'a str,
        device: &'a str,
    },
    Deactivate {
        owner: &'a str,
        active: &'a str,
    },
}

pub struct Directed<'a> {
    pub op: Operation,
    pub action: Action<'a>,
}

struct Lease {
    binding: Binding,
    scope: Scope,
    revision: u64,
    saved: Bound,
    sent: bool,
    released_until: Option<u64>,
    ack_revision: Option<u64>,
}

#[derive(Clone, Copy)]
struct Watch {
    binding: Binding,
    revision: u64,
    left: u8,
}

struct Flight {
    op: Operation,
    mode: Mode,
    start: u64,
    stage: Stage,
}

// There is exactly one outstanding read. Keeping its small counter array
// inline avoids a heap allocation on each recovery poll.
#[allow(clippy::large_enum_variant)]
enum Stage {
    Reading(Stamp),
    Activating,
    Deactivating,
}

/// SIM1 recovery is allowed only after observing an active NM link on a
/// published bearer. The transport must watch NM name loss even when the
/// same unique sender may subsequently reacquire the well-known name.
#[derive(Default)]
pub struct Recovery {
    lease: Option<Lease>,
    watch: Option<Watch>,
    flight: Option<Flight>,
    uncertain: Option<Operation>,
    last_serial: u64,
    retired: u64,
}

impl Recovery {
    pub fn prepare(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        mode: Mode,
        evidence: Evidence<'_>,
    ) -> Result<Operation, Error> {
        if binding.slot != Slot::One
            || binding.generation <= self.retired
            || serial <= self.last_serial
        {
            return Err(Error::Stale);
        }
        if self.flight.is_some() || self.uncertain.is_some() {
            return Err(Error::InProgress);
        }
        self.last_serial = serial;
        self.retired = binding.generation - 1;
        if mode == Mode::Watch {
            if !self
                .watch
                .is_some_and(|w| w.binding == binding && w.revision == evidence.revision)
            {
                self.lease = None;
                self.watch = Some(Watch {
                    binding,
                    revision: evidence.revision,
                    left: 3,
                });
            }
            let w = self.watch.as_mut().ok_or(Error::WrongState)?;
            w.left = w.left.checked_sub(1).ok_or(Error::WrongState)?;
        } else if !self.lease.as_ref().is_some_and(|l| l.binding == binding) {
            return Err(Error::WrongState);
        }
        let stamp = evidence.stamp(mode)?;
        if mode != Mode::Watch {
            let lease = self.lease.as_ref().ok_or(Error::WrongState)?;
            let resumed = lease.released_until.is_some_and(|t| now_ns < t);
            if stamp.scope != lease.scope
                || lease.sent && !resumed
                || !(lease.revision.checked_add(1) == Some(stamp.revision)
                    || resumed && lease.ack_revision == Some(stamp.revision))
            {
                return Err(Error::Stale);
            }
        }
        let op = Operation { binding, serial };
        self.flight = Some(Flight {
            op,
            mode,
            start: now_ns,
            stage: Stage::Reading(stamp),
        });
        Ok(op)
    }

    fn verify<'a>(
        &self,
        now_ns: u64,
        mode: Mode,
        stamp: &Stamp,
        survey: Survey<'a>,
    ) -> Result<Link<'a>, Error> {
        let owner = survey.owner;
        let previous = self.lease.as_ref().map(|l| l.saved.link());
        if let Some(saved) = previous {
            need(saved.owner == owner)?;
        }
        let resumed = self
            .lease
            .as_ref()
            .and_then(|l| l.released_until)
            .is_some_and(|t| now_ns < t);
        if self.lease.as_ref().is_some_and(|l| l.sent && !resumed) {
            return Err(Error::Stale);
        }
        let policy = Policy {
            owner,
            slot: Slot::One,
            mode,
            modem: survey.fresh.modem,
            roaming: stamp.status.state == Some(6),
            per_sim: stamp.scope.per_sim,
            previous,
            resumed,
        };
        let link = checked_pair(policy, survey.first, survey.second, survey.end)?;
        need(survey.fresh.stamp(mode)? == *stamp)?;
        Ok(link)
    }

    pub fn checked<'a>(
        &mut self,
        op: Operation,
        now_ns: u64,
        survey: Survey<'a>,
    ) -> Result<Directed<'a>, Error> {
        let flight = self
            .flight
            .as_ref()
            .filter(|f| f.op == op)
            .ok_or(Error::Stale)?;
        let Stage::Reading(stamp) = &flight.stage else {
            return Err(Error::Stale);
        };
        let (mode, start) = (flight.mode, flight.start);
        let result =
            within(start, now_ns, BUDGET).and_then(|_| self.verify(now_ns, mode, stamp, survey));
        let link = match result {
            Ok(link) => link,
            Err(error) => {
                self.failed(op, error)?;
                return Err(error);
            }
        };
        let flight = self.flight.take().ok_or(Error::Stale)?;
        let Stage::Reading(stamp) = flight.stage else {
            return Err(Error::Stale);
        };
        let action = if mode == Mode::Watch {
            self.lease = Some(Lease {
                binding: op.binding,
                scope: stamp.scope,
                revision: stamp.revision,
                saved: Bound::store(link),
                sent: false,
                released_until: None,
                ack_revision: None,
            });
            if let Some(w) = &mut self.watch {
                w.left = 0;
            }
            Action::Remembered
        } else if link.active == "/" {
            // Spend the lease before dispatch, including on timeout.
            self.lease = None;
            self.watch = None;
            self.flight = Some(Flight {
                op,
                mode,
                start,
                stage: Stage::Activating,
            });
            Action::Activate {
                owner: link.owner,
                path: link.profile.path,
                device: link.device,
            }
        } else {
            let lease = self.lease.as_mut().ok_or(Error::WrongState)?;
            if lease.sent {
                return Err(Error::Stale);
            }
            lease.sent = true;
            lease.ack_revision = None;
            self.flight = Some(Flight {
                op,
                mode,
                start,
                stage: Stage::Deactivating,
            });
            Action::Deactivate {
                owner: link.owner,
                active: link.active,
            }
        };
        Ok(Directed { op, action })
    }

    /// The caller reports read errors before any directed action. Rejection
    /// or a service error stops the watch or invalidates the previous lease.
    pub fn failed(&mut self, op: Operation, error: Error) -> Result<(), Error> {
        let f = self
            .flight
            .as_ref()
            .filter(|f| f.op == op && matches!(f.stage, Stage::Reading(_)))
            .ok_or(Error::Stale)?;
        if matches!(error, Error::Rejected | Error::Aborted) {
            if f.mode == Mode::Watch {
                if let Some(w) = &mut self.watch {
                    w.left = 0;
                }
            } else {
                self.lease = None;
                self.watch = None;
            }
        }
        self.flight = None;
        Ok(())
    }

    /// A successful deactivation during Up shortens the normal 20 s poll
    /// interval to 2 s. It never directly authorizes a new activation.
    pub fn observe(
        &mut self,
        binding: Binding,
        now_ns: u64,
        event: Event,
    ) -> Result<RecoveryUpdate, Error> {
        let op = Operation {
            binding,
            serial: event.serial,
        };
        let f = self
            .flight
            .as_ref()
            .filter(|f| f.op == op && !matches!(f.stage, Stage::Reading(_)))
            .ok_or(Error::Stale)?;
        if now_ns < f.start {
            return Err(Error::Stale);
        }
        let f = self.flight.take().ok_or(Error::Stale)?;
        let outcome = if within(f.start, now_ns, BUDGET).is_err() {
            Outcome::Unknown
        } else {
            event.outcome
        };
        let mut poll_after_ns = None;
        if outcome != Outcome::Confirmed {
            self.lease = None;
            self.watch = None;
            if outcome == Outcome::Unknown {
                self.uncertain = Some(op);
            }
        } else if matches!(f.stage, Stage::Deactivating) {
            let lease = self.lease.as_mut().ok_or(Error::Stale)?;
            lease.released_until = Some(now_ns.saturating_add(60 * SEC));
            if f.mode == Mode::Up {
                poll_after_ns = Some(2 * SEC);
            }
        }
        Ok(RecoveryUpdate {
            op,
            outcome,
            poll_after_ns,
        })
    }

    /// Called only on an MM close request. A manual/independent disconnect
    /// must never become an automatic activation on a later neutral reason.
    pub fn note_close(&mut self, close: Close<'_>) -> bool {
        if let Some(lease) = &mut self.lease {
            if lease.sent
                && lease.saved.link().owner == close.sender
                && !close.connected
                && close.path == MODEMS[0]
                && close.interface == "org.freedesktop.ModemManager1.Modem.Simple"
                && close.method == "Disconnect"
                && close.argument == "/"
                && lease.revision.checked_add(1) == Some(close.revision)
            {
                lease.ack_revision = close.revision.checked_add(1);
                return true;
            }
        }
        self.forget();
        false
    }

    /// On owner loss, explicit connect/disconnect, flight or lease invalidation.
    pub fn forget(&mut self) {
        if let Some(f) = self.flight.take() {
            if !matches!(f.stage, Stage::Reading(_)) {
                self.uncertain = Some(f.op);
            }
        }
        self.watch = None;
        self.lease = None;
    }

    pub fn interrupt(&mut self, binding: Binding) {
        if binding.slot == Slot::One {
            self.retired = self.retired.max(binding.generation);
            if self
                .watch
                .is_some_and(|w| w.binding.generation <= self.retired)
                || self
                    .flight
                    .as_ref()
                    .is_some_and(|f| f.op.binding.generation <= self.retired)
                || self
                    .lease
                    .as_ref()
                    .is_some_and(|l| l.binding.generation <= self.retired)
            {
                self.forget();
            }
        }
    }

    pub fn uncertain(&self) -> Option<Operation> {
        self.uncertain
    }

    /// A new active watch is required after independent reconciliation.
    pub fn reconciled(&mut self, op: Operation, outcome: Outcome) -> Result<(), Error> {
        if self.uncertain != Some(op) || outcome == Outcome::Unknown {
            return Err(Error::Stale);
        }
        self.uncertain = None;
        Ok(())
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.flight.as_ref().map(|f| f.start.saturating_add(BUDGET))
    }
}

pub struct Close<'a> {
    pub sender: &'a str,
    pub connected: bool,
    pub path: &'a str,
    pub interface: &'a str,
    pub method: &'a str,
    pub argument: &'a str,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecoveryUpdate {
    pub op: Operation,
    pub outcome: Outcome,
    pub poll_after_ns: Option<u64>,
}

#[cfg(test)]
#[path = "../tests/support/recovery_oracle.rs"]
mod recovery_oracle;
