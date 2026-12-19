//! SIM1 interface setup and cleanup of a stranded standalone registration.
//! Input is a coherent snapshot from the owner. This module owns no helper,
//! files or clock. Only a definite failure starts a setup retry timer.
use super::{Binding, Error, Outcome, Slot, S};

const FIRST: u64 = 5 * S;
const MAX_SETUP: u64 = 300 * S;
const FIRST_CLEAN: u64 = 60 * S;
const MAX_CLEAN: u64 = 1800 * S;
const REG_LIFE: u64 = 7800 * S;

#[derive(Default)]
struct Delay<const FIRST_NS: u64, const MAX_NS: u64> {
    until: Option<u64>,
    previous: u64,
}

impl<const FIRST_NS: u64, const MAX_NS: u64> Delay<FIRST_NS, MAX_NS> {
    fn defer(&mut self, now: u64) {
        self.previous = (2 * self.previous).clamp(FIRST_NS, MAX_NS);
        self.until = Some(now.saturating_add(self.previous));
    }

    fn waiting(&self, now: u64) -> bool {
        self.until.is_some_and(|at| now < at)
    }
}

type SetupDelay = Delay<FIRST, MAX_SETUP>;

/// Reasons a read-only check of the persistent installation could not
/// produce a fresh worker and network pair. None is a helper receipt.
pub enum Unavailable {
    Busy,
    Dependency,
    Reconcile,
}

/// Identity relative to the most recent usable snapshot. A gap must
/// withdraw readiness without bypassing a delay on that same interface.
pub enum Snapshot {
    Missing,
    Same,
    Changed,
}

/// The service owns both network setup and recovery. MM only schedules
/// observations. Keeping this API separate from Primary prevents a local
/// address, an elapsed timer or a new generation from completing an intent.
#[derive(Default)]
pub struct Persistent {
    generation: u64,
    now: u64,
    setup: SetupDelay,
    recovery: Delay<FIRST_CLEAN, MAX_CLEAN>,
}

impl Persistent {
    /// Called on a fresh, selected SIM1 observation. The value comes
    /// exclusively from this turn's verification and is never cached.
    /// A registration marker belongs to the slot, not the current alias
    /// or generation. It must still be checked after any replacement.
    pub fn verify<T>(
        &mut self,
        binding: Binding,
        now_ns: u64,
        snapshot: Snapshot,
        check: impl FnOnce() -> Result<T, Unavailable>,
    ) -> Result<Option<T>, Error> {
        if binding.slot != Slot::One || matches!(binding.generation, 0 | u64::MAX) {
            return Err(Error::InvalidArgs);
        }
        if now_ns < self.now || binding.generation < self.generation {
            return Err(Error::Stale);
        }
        self.now = now_ns;
        if matches!(snapshot, Snapshot::Changed) || binding.generation != self.generation {
            self.generation = binding.generation;
            self.setup = SetupDelay::default();
        }
        if matches!(snapshot, Snapshot::Missing)
            || self.recovery.waiting(now_ns)
            || self.setup.waiting(now_ns)
        {
            return Ok(None);
        }
        match check() {
            Ok(pair) => {
                self.setup = SetupDelay::default();
                self.recovery = Delay::default();
                return Ok(Some(pair));
            }
            Err(Unavailable::Busy) => (),
            Err(Unavailable::Dependency) => self.setup.defer(now_ns),
            Err(Unavailable::Reconcile) => self.recovery.defer(now_ns),
        }
        Ok(None)
    }
}

/// Scope and interface are fields four and six. An incomplete row that would
/// have required a missing field invalidates the read up to that point.
pub fn volte_address(if_inet6: Option<&str>) -> bool {
    let Some(text) = if_inet6 else { return false };
    for row in text.lines() {
        let mut fields = row.split_whitespace();
        let Some(scope) = fields.nth(3) else {
            return false;
        };
        if scope == "00" {
            match fields.nth(1) {
                Some("a22x1") => return true,
                Some(_) => (),
                None => return false,
            }
        }
    }
    false
}

#[derive(Clone, Copy)]
pub struct Setup<'a> {
    /// None denotes a failed read. An off switch does not require an alias.
    pub switch: Option<&'a str>,
    pub alias: Option<&'a str>,
    pub owns_voice: bool,
    pub pending_end: bool,
    pub current_call: bool,
}

#[derive(Clone, Copy)]
pub enum Mark {
    Absent,
    Unreadable,
    Present { modified_ns: u64 },
}

#[derive(Clone, Copy)]
pub struct Cleanup<'a> {
    pub worker: bool,
    pub persistent_service: bool,
    pub standalone_running: bool,
    pub mark: Mark,
    pub if_inet6: Option<&'a str>,
    pub wall_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    FlushGlobal,
    Configure,
    Deregister { modified_ns: u64 },
    ExpireMark { modified_ns: u64 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[must_use]
pub struct Intent {
    pub binding: Binding,
    pub serial: u64,
    pub action: Action,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[must_use]
pub enum Decision {
    Idle,
    Until(u64),
    Blocked,
    Submit(Intent),
}

type Alias = [Box<str>; 3];

fn parse(raw: &str) -> Option<Alias> {
    let mut fields = raw.split_whitespace();
    let triple = [fields.next()?, fields.next()?, fields.next()?];
    if fields.next().is_some() || triple.iter().any(|s| s.len() > 255) {
        return None;
    }
    Some(triple.map(Box::from))
}

pub struct Primary {
    binding: Binding,
    now: u64,
    serial: u64,
    alias: Option<Alias>,
    retry: SetupDelay,
    clean_at: Option<u64>,
    clean_tries: u8,
    pending: Option<Intent>,
    unknown: bool,
    stopped: bool,
}

impl Primary {
    pub fn new(binding: Binding) -> Result<Self, Error> {
        if binding.slot != Slot::One || binding.generation == 0 {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            binding,
            now: 0,
            serial: 0,
            alias: None,
            retry: SetupDelay::default(),
            clean_at: None,
            clean_tries: 0,
            pending: None,
            unknown: false,
            stopped: false,
        })
    }

    fn advance(&mut self, binding: Binding, now_ns: u64) -> Result<(), Error> {
        if binding != self.binding || now_ns < self.now {
            return Err(Error::Stale);
        }
        self.now = now_ns;
        Ok(())
    }

    fn submit(&mut self, action: Action) -> Result<Decision, Error> {
        self.serial = self.serial.checked_add(1).ok_or(Error::WrongState)?;
        let intent = Intent {
            binding: self.binding,
            serial: self.serial,
            action,
        };
        self.pending = Some(intent);
        Ok(Decision::Submit(intent))
    }

    fn reset_retry(&mut self) {
        self.retry = SetupDelay::default();
    }

    fn volte_iface_failed(&mut self) {
        self.retry.defer(self.now);
    }

    /// Issue at most one action. A completed flush still needs a fresh
    /// eligible snapshot before configuration can be issued.
    pub fn volte_iface(
        &mut self,
        binding: Binding,
        now_ns: u64,
        s: Setup<'_>,
    ) -> Result<Decision, Error> {
        self.advance(binding, now_ns)?;
        if self.stopped || self.pending.is_some() {
            return Ok(Decision::Blocked);
        }
        let raw = match (s.switch.map(str::trim), s.alias) {
            (Some("on"), Some(raw)) => raw,
            (None, _) | (Some("on"), None) => {
                self.alias = None;
                return Ok(Decision::Idle);
            }
            _ => return Ok(Decision::Idle),
        };
        let Some(next) = parse(raw) else {
            return Ok(Decision::Idle);
        };
        let changed = self.alias.as_ref() != Some(&next);
        if !changed {
            match self.retry.until {
                None => return Ok(Decision::Idle),
                Some(at) if self.now < at => return Ok(Decision::Until(at)),
                _ => (),
            }
        }
        if s.owns_voice || s.pending_end || s.current_call {
            return Ok(Decision::Idle);
        }
        let flush = self.alias.as_ref().is_some_and(|prev| prev[0] != next[0]);
        if changed {
            self.alias = Some(next);
            self.reset_retry();
        }
        self.submit(if flush {
            Action::FlushGlobal
        } else {
            Action::Configure
        })
    }

    /// A persistent installation owns the journal even between workers.
    /// Check expiration against wall time, and throttle attempts by BOOTTIME.
    pub fn volte_cleanup(
        &mut self,
        binding: Binding,
        now_ns: u64,
        s: Cleanup<'_>,
    ) -> Result<Decision, Error> {
        self.advance(binding, now_ns)?;
        if self.stopped || self.pending.is_some() {
            return Ok(Decision::Blocked);
        }
        if s.worker || s.persistent_service {
            return Ok(Decision::Idle);
        }
        let modified_ns = match s.mark {
            Mark::Absent => {
                self.clean_tries = 0;
                return Ok(Decision::Idle);
            }
            Mark::Unreadable => return Ok(Decision::Idle),
            Mark::Present { modified_ns } => modified_ns,
        };
        if s.standalone_running || !volte_address(s.if_inet6) {
            return Ok(Decision::Idle);
        }
        if s.wall_ns.saturating_sub(modified_ns) > REG_LIFE {
            self.clean_tries = 0;
            return self.submit(Action::ExpireMark { modified_ns });
        }
        let wait = (FIRST_CLEAN << self.clean_tries).min(MAX_CLEAN);
        if let Some(at) = self
            .clean_at
            .map(|t| t.saturating_add(wait))
            .filter(|&t| self.now < t)
        {
            return Ok(Decision::Until(at));
        }
        self.clean_at = Some(self.now);
        self.clean_tries = (self.clean_tries + 1).min(5);
        self.submit(Action::Deregister { modified_ns })
    }

    pub fn complete(&mut self, intent: Intent, now_ns: u64, outcome: Outcome) -> Result<(), Error> {
        if self.pending != Some(intent) || self.unknown {
            return Err(Error::Stale);
        }
        self.advance(intent.binding, now_ns)?;
        if outcome == Outcome::Unknown {
            self.unknown = true;
            return Ok(());
        }
        self.pending = None;
        match intent.action {
            // The original helper proceeds to configure after a known flush
            // exit, even with non-zero status. Never repeat the flush itself.
            Action::FlushGlobal => self.retry.until = Some(self.now),
            Action::Configure if outcome == Outcome::Confirmed => self.reset_retry(),
            Action::Configure => self.volte_iface_failed(),
            Action::ExpireMark { .. } | Action::Deregister { .. } => (),
        }
        Ok(())
    }

    pub fn uncertain(&self) -> Option<Intent> {
        self.pending.filter(|_| self.unknown)
    }

    pub fn interrupt(&mut self, binding: Binding) -> Result<(), Error> {
        if self.binding != binding {
            return Err(Error::Stale);
        }
        self.stopped = true;
        self.unknown = self.pending.is_some();
        Ok(())
    }

    /// A lost result cannot authorize another action on this generation.
    pub fn reconcile(&mut self, intent: Intent, outcome: Outcome) -> Result<(), Error> {
        if self.uncertain() != Some(intent) {
            return Err(Error::Stale);
        }
        if outcome == Outcome::Unknown {
            return Err(Error::InvalidArgs);
        }
        self.unknown = false;
        self.pending = None;
        self.stopped = true;
        Ok(())
    }

    pub fn rebind(&mut self, binding: Binding) -> Result<(), Error> {
        if !self.stopped || self.pending.is_some() {
            return Err(Error::InProgress);
        }
        if binding.slot != Slot::One || binding.generation <= self.binding.generation {
            return Err(Error::Stale);
        }
        *self = Self {
            now: self.now,
            serial: self.serial,
            ..Self::new(binding)?
        };
        Ok(())
    }
}

#[cfg(test)]
#[path = "primary_tests.rs"]
mod tests;
