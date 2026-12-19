//! One-shot admission for a dormant secondary line. The MM owner supplies
//! both observations and owns the exclusive per-run marker and all I/O.
use super::{CardKey, Dormant, Line, Snapshot, DORMANT_NS, MAX_CLOCK_DRIFT_NS};
use crate::{Binding, Clocks, Slot};
use a22x_profile_auto::Status;

/// A separate sample is required at each gate. The source must have checked
/// the same contact, line and bus, including the complete idle and port
/// predicates. Preserve the wake offset established by the line owner.
#[derive(Clone, Copy)]
pub struct Check {
    pub now: Clocks,
    pub snapshot: Snapshot,
    pub binding: Binding,
    pub owner_epoch: u32,
    pub ready_key: Option<CardKey>,
    /// Affirmative evidence that this line has made no settings attempt.
    pub unattempted: bool,
    pub interrupted: bool,
    /// No earlier flight transition on this run. An unknown history is false.
    pub flight_run_clear: bool,
}

/// Retain this for the owner's entire lifetime, including line replacement.
/// The owner's exclusive marker is additionally required across restarts.
#[derive(Default)]
pub struct Normal {
    consumed: Option<(u64, u64)>,
    spent_run: u64,
}

/// Request for an exclusive marker only. Dropping this value spends the run.
#[must_use]
pub struct Claim {
    before: Check,
    item: Dormant,
    selection: CardKey,
    spent: bool,
}

/// Consume immediately on the same MM owner. No delivery is implied.
#[must_use]
#[non_exhaustive]
pub struct Grant {
    pub binding: Binding,
    pub owner_epoch: u32,
    pub key: CardKey,
    pub generation: u32,
    pub observed_at_ns: u64,
}

impl Check {
    fn valid(self, line: Line, item: Dormant) -> Option<u32> {
        let current = self.snapshot.current;
        let key = current.key();
        let sample = current.sample();
        let e = self.snapshot.evidence;
        let generation = e.observed_generation?;
        let wake = e.wake_offset_ns?;
        let age = self.now.boottime_ns.checked_sub(item.at)?;
        let offset = i128::from(self.now.boottime_ns) - i128::from(self.now.monotonic_ns);
        // Only the already preserved local transition may cross a single
        // epoch. The previous selection cannot be recycled for another card.
        let local = line.spent
            && line.selection.run_ns == key.run_ns
            && line.selection.epoch.checked_add(1) == Some(key.epoch)
            && line.selection.card_event < key.card_event
            && current.boundary() == key.card_event;
        (self.binding.slot == Slot::Two
            && self.binding.generation != 0
            && self.owner_epoch != 0
            && self.unattempted
            && self.flight_run_clear
            && !line.closed
            && line.contact
            && line.selection.epoch != 0
            && line.selection.card_event != 0
            && (local || !self.interrupted && line.selection == key)
            && self.ready_key == Some(key)
            && item.last == current
            && line.last == Some(current)
            && sample.status() == Status::Ready
            && sample.cs().is_none()
            && sample.ps().is_none()
            && e.current_line
            && e.same_bus_owned
            && e.objects
            && e.port_ready
            && e.idle
            && e.mms_idle
            && e.no_flight
            && e.awake
            && e.query_idle
            && generation != 0
            && e.line_generation == Some(generation)
            && e.registration_count == Some(0)
            && e.crosscheck == Some(current)
            && item.at != 0
            && age < DORMANT_NS
            && offset.abs_diff(i128::from(wake)) < u128::from(MAX_CLOCK_DRIFT_NS))
        .then_some(generation)
    }
}

impl Normal {
    /// Call once when the scheduler refers a dormant observation. Even an
    /// unavailable first check consumes the item. A copy cannot revive it.
    pub fn enable(&mut self, line: &mut Line, check: Check) -> Option<Claim> {
        let item = line.dormant.take()?;
        let run = item.last.key().run_ns;
        let stamp = (run, item.at);
        if run <= self.spent_run || self.consumed.is_some_and(|prior| stamp <= prior) {
            return None;
        }
        self.consumed = Some(stamp);
        check.valid(*line, item)?;
        self.spent_run = run;
        Some(Claim {
            before: check,
            item,
            selection: line.selection,
            spent: line.spent,
        })
    }
}

impl Claim {
    pub fn run_ns(&self) -> u64 {
        self.item.last.key().run_ns
    }

    /// Only confirmed exclusive creation for this run can advance. The
    /// owner must freshly sample the complete gate immediately before use.
    pub fn confirm(self, created_exclusively: bool, line: Line, fresh: Check) -> Option<Grant> {
        if !created_exclusively
            || line.dormant.is_some()
            || line.selection != self.selection
            || line.spent != self.spent
            || fresh.binding != self.before.binding
            || fresh.owner_epoch != self.before.owner_epoch
            || fresh.interrupted != self.before.interrupted
            || fresh.now.boottime_ns < self.before.now.boottime_ns
            || fresh.now.monotonic_ns < self.before.now.monotonic_ns
            || fresh.snapshot.evidence.wake_offset_ns
                != self.before.snapshot.evidence.wake_offset_ns
        {
            return None;
        }
        let generation = fresh.valid(line, self.item)?;
        if Some(generation) != self.before.snapshot.evidence.observed_generation {
            return None;
        }
        Some(Grant {
            binding: fresh.binding,
            owner_epoch: fresh.owner_epoch,
            key: self.item.last.key(),
            generation,
            observed_at_ns: fresh.now.boottime_ns,
        })
    }
}
