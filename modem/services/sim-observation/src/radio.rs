// SPDX-License-Identifier: MIT
use super::{
    drift_mark, Binding, Clocks, Error, Generation, LineState, Quality, Readiness, Services, Slot,
    Snapshot, Status, MAX_CLOCK_DRIFT_NS,
};
use a22x_profile_native::{Input, Profile, View};
use a22x_signal_core::{self as signal, Evidence, TTL_MS, TTL_NS};

pub struct Lane<'a> {
    pub raw: &'a [u8],
    pub read_monotonic_ms: u64,
}

/// Both snapshots bracket every supplied measurement. The owner has checked
/// independent health, run and card ownership around the whole read.
pub struct Pair<'a> {
    pub before: Snapshot,
    pub after: Snapshot,
    pub expected_run_ns: u64,
    pub clocks: Clocks,
    pub services: Services,
    pub signal: Option<&'a [u8]>,
    pub lane: Option<Lane<'a>>,
}

/// This type is exclusively for the secondary source. Primary card counters
/// and secondary driver generations are never interchangeable.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Radio {
    pub owner: Generation,
    pub status: LineState,
    pub unlock: u32,
    pub registration: u32,
    pub access: u32,
    pub packet: u32,
    pub circuit: bool,
    pub quality: (u32, bool),
    pub modem_state: Option<i32>,
    pub ps_code: Option<i32>,
    pub cs_code: Option<i32>,
    pub current: Snapshot,
    /// Projection at observation time. For a service lookup use State::services
    /// with the current MM binding, never a cached Radio.
    pub ready: Readiness,
}
impl Radio {
    fn project(current: Snapshot, v: View) -> Option<Self> {
        let owner = v.generation?;
        let status = match (v.status, v.registration) {
            (Status::Ready, 1) => LineState::Home,
            (Status::Ready, 5) => LineState::Roaming,
            (Status::Ready, _) => LineState::Searching,
            (Status::Puk, _) => LineState::Puk,
            (Status::Pin | Status::Blocked | Status::Locked, _) => LineState::Pin,
            _ => return None,
        };
        let card = current.key().card_event;
        let cs = current.cs().filter(|d| d.event > card && d.registered());
        let ps = current.ps().filter(|d| d.event > card);
        Some(Self {
            owner,
            status,
            unlock: v.unlock_required,
            registration: v.registration,
            access: v.access_technologies,
            packet: ps.map_or(0, |p| if p.registered() { 2 } else { 1 }),
            circuit: cs.is_some(),
            quality: Quality::UNKNOWN.as_tuple(),
            modem_state: Some(v.modem_state),
            ps_code: ps.filter(|p| p.registered()).map(|p| i32::from(p.code)),
            cs_code: cs.map(|c| i32::from(c.code)),
            current,
            ready: v.ready,
        })
    }
}

// signal-core validates grammar, freshness, family and provenance. Retain
// only the expiry instant, never the source bytes or the raw measurements.
fn measurement(pair: &Pair<'_>, radio: Radio) -> Option<(Quality, u64)> {
    let e = Evidence {
        slot: Slot::Two,
        state: radio.status,
        confirmed: radio.owner.card,
        before: pair.before,
        after: pair.after,
    };
    let now = pair.clocks.boottime_ns;
    if let Some(raw) = pair.signal {
        let q = signal::secondary(&e, raw, now);
        if q.recent {
            let observed = std::str::from_utf8(raw)
                .ok()?
                .split_once(" observed_boot_ns=")?
                .1
                .split_once(' ')?
                .0
                .parse::<u64>()
                .ok()?;
            return Some((q, observed.checked_add(TTL_NS)?));
        }
    }
    let lane = pair.lane.as_ref()?;
    let mono = pair.clocks.monotonic_ns;
    let q = signal::from_lane(&e, lane.raw, lane.read_monotonic_ms, mono / 1_000_000);
    if !q.recent {
        return None;
    }
    let age = std::str::from_utf8(lane.raw)
        .ok()?
        .split_ascii_whitespace()
        .find_map(|s| s.strip_prefix("sig2="))?
        .rsplit_once('/')?
        .1
        .parse::<u64>()
        .ok()?;
    let lifetime = (TTL_MS.checked_sub(age)?).checked_mul(1_000_000)?;
    let elapsed = mono.checked_sub(lane.read_monotonic_ms.checked_mul(1_000_000)?)?;
    Some((q, now.checked_add(lifetime.checked_sub(elapsed)?)?))
}

/// One state per verified driver run. MM allocates each public binding and
/// hands it back after publication. An interrupted or replaced generation
/// cannot regain access by presenting the same binding.
#[derive(Default)]
pub struct State {
    profile: Profile,
    current: Option<Radio>,
    bound: Option<Binding>,
    high: u64,
    run: Option<u64>,
    last_clock: Option<Clocks>,
    deadline: Option<u64>,
}
impl State {
    pub fn interrupt(&mut self) -> Option<Binding> {
        self.profile.interrupt();
        self.current = None;
        self.deadline = None;
        self.bound.take()
    }
    /// The caller withdraws the previous binding on None, errors or a new
    /// owner, even if the displayed modem state has not changed.
    pub fn observe(&mut self, pair: Pair<'_>) -> Result<Option<Radio>, Error> {
        let result = self.checked(pair);
        if !matches!(result, Ok(Some(_))) {
            self.interrupt();
        }
        result
    }
    fn checked(&mut self, pair: Pair<'_>) -> Result<Option<Radio>, Error> {
        let a = pair.before;
        let b = pair.after;
        let now = pair.clocks;
        if a.key() != b.key()
            || a.key().run_ns != pair.expected_run_ns
            || self.run.is_some_and(|run| run != pair.expected_run_ns)
        {
            return Err(Error::Stale);
        }
        if let Some(prev) = self.last_clock {
            if now.boottime_ns < prev.boottime_ns || now.monotonic_ns < prev.monotonic_ns {
                return Err(Error::Stale);
            }
            if (drift_mark(now) - drift_mark(prev)).abs() >= i128::from(MAX_CLOCK_DRIFT_NS) {
                self.interrupt();
            }
        }
        self.last_clock = Some(now);
        self.run = Some(pair.expected_run_ns);
        let mut observe = |record: Snapshot, other: Snapshot| {
            self.profile
                .observe_snapshot(Input {
                    monotonic_ns: now.monotonic_ns,
                    record,
                    expected_run_ns: pair.expected_run_ns,
                    confirmed: Some(other.key()),
                    services: pair.services,
                })
                .map_err(|_| Error::Stale)
        };
        observe(a, b)?;
        let view = observe(b, a)?;
        let Some(mut radio) = Radio::project(b, view) else {
            return Ok(None);
        };
        if self
            .current
            .is_none_or(|previous| previous.owner != radio.owner)
        {
            self.bound = None;
        }
        self.deadline = None;
        if let Some((quality, deadline)) = measurement(&pair, radio) {
            radio.quality = quality.as_tuple();
            self.deadline = Some(deadline);
        }
        self.current = Some(radio);
        Ok(Some(radio))
    }

    pub fn bind(&mut self, binding: Binding, owner: Generation) -> Result<(), Error> {
        if binding.slot != Slot::Two
            || binding.generation == 0
            || !self.profile.current(owner)
            || self.current.is_none_or(|radio| radio.owner != owner)
        {
            return Err(Error::Stale);
        }
        if self.bound == Some(binding) {
            return Ok(());
        }
        if binding.generation <= self.high {
            return Err(Error::Stale);
        }
        self.high = binding.generation;
        self.bound = Some(binding);
        Ok(())
    }
    pub fn current(&self, binding: Binding) -> Option<Radio> {
        self.current
            .filter(|r| self.bound == Some(binding) && self.profile.current(r.owner))
    }
    pub fn services(&self, binding: Binding) -> Option<Readiness> {
        self.current(binding).map(|r| r.ready)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.deadline
    }
    /// Call on the timer before exposing the current quality. The result is
    /// a display revision only, never a request to resample or transmit.
    pub fn expire(&mut self, boottime_ns: u64) -> Option<Radio> {
        if !self.deadline.is_some_and(|d| boottime_ns >= d) {
            return None;
        }
        self.deadline = None;
        let radio = self.current.as_mut()?;
        radio.quality = Quality::UNKNOWN.as_tuple();
        Some(*radio)
    }
}
