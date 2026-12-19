//! AutomaticSecond.advance admission, independent of the primary scheduler.
//! The existing profile-service owns the registration and profile state.
use super::{Clocks, Error};
pub use a22x_profile_auto::QUIET_NS;
use a22x_profile_auto::{Status, MAX_CLOCK_DRIFT_NS};
pub use a22x_profile_service::{CardKey, Observation, Snapshot};

pub mod normal;

/// The module finishes its start commands 5.2 s after the modem's start. It
/// takes no request for SIM2 before. D18 waited 16 s, and SIM2 stays without
/// a radio until then.
pub const BOOT_NS: u64 = 5_500_000_000;
const DORMANT_NS: u64 = 8_000_000_000;
const RESAMPLE_NS: u64 = 24_000_000;

/// Short-lived view of the same, bounded STATE read that passed the MM
/// owner's native healthy_run check. No counters survive the caller's turn.
pub struct StatusRecord<'a>(&'a str);

/// The automatic line uses the smaller D18 limit, even when the shared
/// health parser would accept a larger record. Delegate grammar, duplicate
/// keys and full run validation to the existing native parser.
pub fn status<E>(
    raw: &[u8],
    run_ns: u64,
    healthy_run: impl FnOnce(&[u8], u32) -> Result<u64, E>,
) -> Result<StatusRecord<'_>, Error> {
    if raw.len() > 4096 {
        return Err(Error::Protocol);
    }
    StatusRecord::from_health(raw, run_ns, healthy_run)
}

impl<'a> StatusRecord<'a> {
    /// The ordinary profile sample uses the native parser's own size bound.
    /// Only the separate automatic status recheck uses the 4096-byte limit.
    pub fn from_health<E>(
        raw: &'a [u8],
        run_ns: u64,
        healthy_run: impl FnOnce(&[u8], u32) -> Result<u64, E>,
    ) -> Result<Self, Error> {
        let first = (run_ns / 1_000_000) as u32;
        if first == 0 || run_ns == u64::MAX || healthy_run(raw, first).ok() != Some(run_ns) {
            return Err(Error::Stale);
        }
        Ok(Self(std::str::from_utf8(raw).map_err(|_| Error::Protocol)?))
    }

    fn value(&self, name: &str) -> Option<&str> {
        self.0.split_ascii_whitespace().find_map(|s| {
            let (field, value) = s.split_once('=')?;
            (field == name).then_some(value)
        })
    }

    /// Only decimal counters already used by the owner are admissible.
    /// Unknown, signed, overflowing or absent counters never imply zero.
    pub fn number(&self, name: &str) -> Option<u32> {
        self.value(name)?.parse().ok()
    }

    /// The separate flight observer historically allows negative status
    /// and hexadecimal fields accepted by healthy_run. This conversion is
    /// never used for the stricter initial registration counters.
    pub fn flight_value(&self, name: &str) -> Option<i64> {
        let word = self.value(name)?;
        match word.strip_prefix("0x") {
            Some(hex) => i64::from_str_radix(hex, 16).ok(),
            None => word.parse().ok(),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Initial {
    pub op: u8,
    pub enabled: Option<u8>,
    pub unfenced: bool,
    pub domains_current: bool,
    pub cs: Option<(u8, u8)>,
    pub ps: Option<(u8, u8)>,
    pub mode: Option<u8>,
    pub open: bool,
    pub query_idle: bool,
}

/// Evaluate AutomaticCard.initial using the pre-confirmation negative
/// domain replies and the post-confirmation state of this same line.
impl Initial {
    pub fn dormant(self, last: Observation, now: Clocks) -> Option<Dormant> {
        let sample = last.sample();
        (self.op == 1
            && matches!(self.enabled, Some(0 | 1))
            && self.unfenced
            && self.domains_current
            && self.cs == Some((1, 255))
            && self.ps == self.cs
            && sample.cs().is_none()
            && sample.ps().is_none()
            && sample.status() == Status::Ready
            && self.open
            && self.query_idle
            && matches!(self.mode, Some(0 | 1)))
        .then_some(Dormant {
            last,
            at: now.boottime_ns,
        })
    }
}

#[derive(Clone, Copy)]
pub struct Dormant {
    last: Observation,
    at: u64,
}

/// The owner retains the single line object and any active unlock callback.
#[derive(Clone, Copy)]
pub struct Line {
    pub selection: CardKey,
    pub last: Option<Observation>,
    pub spent: bool,
    pub closed: bool,
    pub contact: bool,
    pub dormant: Option<Dormant>,
}

/// One passive comparison when the second producer read is deferred or
/// overtakes MM. The first read cannot advance a registration.
#[must_use]
pub struct DomainChange {
    expected: Observation,
    seen: Clocks,
    due: u64,
    first: bool,
}

impl DomainChange {
    fn healthy(s: Snapshot) -> bool {
        let e = s.evidence;
        let first = (s.current.key().run_ns / 1_000_000) as u32;
        first != 0
            && e.observed_generation == Some(first)
            && e.line_generation == Some(first)
            && e.current_line
            && e.same_bus_owned
            && e.no_flight
            && e.awake
            && e.query_idle
            && e.objects
            && e.idle
            && e.mms_idle
            && e.port_ready
            && e.registration_count.is_some()
            && e.lost == Some(0)
    }

    pub fn begin(now: Clocks, s: Snapshot, line: Line, publication_ns: u64) -> Option<Self> {
        let expected = s.evidence.crosscheck?;
        let old = s.current.sample();
        let new = expected.sample();
        if expected.key() != line.selection
            || !new.follows(old)
            || !(new.cs().is_some() && new.cs() != old.cs()
                || new.ps().is_some() && new.ps() != old.ps())
        {
            return None;
        }
        // A data timer cannot itself advance the MM owner's periodic sample.
        Self::hold(now, s, line, expected, publication_ns.max(RESAMPLE_NS))
    }

    /// Only for an explicit EAGAIN from the passive secondary snapshot.
    /// Neither a missing MM line nor a failed submission is a deferred read.
    pub fn deferred(now: Clocks, s: Snapshot, line: Line) -> Option<Self> {
        if s.evidence.crosscheck.is_some() {
            return None;
        }
        Self::hold(now, s, line, s.current, RESAMPLE_NS)
    }

    /// EAGAIN before the first agreed observation. There is no selected
    /// line or quiet interval yet. Only the successful reread may start one.
    pub fn first(now: Clocks, s: Snapshot) -> Option<Self> {
        let current = s.current.sample();
        if s.evidence.crosscheck.is_some()
            || s.evidence.registration_count != Some(0)
            || current.cs().is_some()
            || current.ps().is_some()
        {
            return None;
        }
        Self::schedule(now, s, s.current, RESAMPLE_NS, true)
    }

    fn hold(
        now: Clocks,
        s: Snapshot,
        line: Line,
        expected: Observation,
        delay: u64,
    ) -> Option<Self> {
        // SettingsSlot2.poll still observes registration after it closes
        // the settings exchange. Only an observed same-card successor from
        // begin can take that path. A missing read or a fenced new line cannot.
        let registration_only = line.contact && s.evidence.crosscheck == Some(expected);
        if line.selection != s.current.key()
            || line.last != Some(s.current)
            || line.closed && !registration_only
            || line.spent
            || line.dormant.is_some()
        {
            return None;
        }
        Self::schedule(now, s, expected, delay, false)
    }

    fn schedule(
        now: Clocks,
        s: Snapshot,
        expected: Observation,
        delay: u64,
        first: bool,
    ) -> Option<Self> {
        if !Self::healthy(s)
            || now.monotonic_ns < s.current.key().run_ns
            || now.monotonic_ns > now.boottime_ns
            || expected.sample().status() != Status::Ready
        {
            return None;
        }
        Some(Self {
            expected,
            seen: now,
            due: now.boottime_ns.checked_add(delay)?,
            first,
        })
    }

    pub fn deadline_ns(&self) -> u64 {
        self.due
    }

    /// Require both rereads to agree exactly. Do not start an inspection
    /// or HOME lookup on this turn, even if the new report is positive.
    pub fn confirm(self, now: Clocks, mut s: Snapshot) -> Option<Snapshot> {
        let boot = now.boottime_ns.checked_sub(self.seen.boottime_ns)?;
        let elapsed = now.monotonic_ns.checked_sub(self.seen.monotonic_ns)?;
        if now.boottime_ns < self.due
            || now.boottime_ns < now.monotonic_ns
            || boot.abs_diff(elapsed) >= MAX_CLOCK_DRIFT_NS
            || !Self::healthy(s)
            || self.first && s.evidence.registration_count != Some(0)
            || s.current != self.expected
            || s.evidence.crosscheck != Some(self.expected)
        {
            return None;
        }
        s.evidence.idle = false;
        s.evidence.query_idle = false;
        Some(s)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Default)]
pub enum Poll {
    #[default]
    Wait,
    /// LocalSlot2.poll only, without starting a control query.
    Passive,
    Settings,
}

#[derive(Clone, Copy, Default)]
#[must_use]
pub struct Plan {
    pub detach: bool,
    pub interrupt_registration: bool,
    pub create: Option<CardKey>,
    pub closed: bool,
    pub preserve_unlock: bool,
    pub poll: Poll,
}

#[derive(Default)]
#[must_use]
pub struct After {
    pub detach: bool,
    pub clear_dormant: bool,
    /// Ask the radio owner to assess the dormant observation separately.
    /// No permission to transmit or consume a radio claim.
    pub assess_dormant: bool,
    pub track: Option<Snapshot>,
}

#[derive(Default)]
pub struct AutomaticSecond {
    last: Option<Observation>,
    generation: Option<u32>,
    candidate: Option<CardKey>,
    selection: Option<CardKey>,
    fence: Option<(u64, u64)>,
    quiet: u64,
    wake: i64,
    clocks: Clocks,
    deadline: Option<u64>,
    resample: Option<u64>,
    polling: Option<Observation>,
}

impl AutomaticSecond {
    pub fn deadline_ns(&self) -> Option<u64> {
        self.resample.or(self.deadline)
    }
    pub(crate) fn resampling(&self) -> bool {
        self.resample.is_some()
    }
    pub fn interrupt(&mut self) -> Plan {
        self.candidate = None;
        self.selection = None;
        self.deadline = None;
        self.resample = None;
        self.polling = None;
        Plan {
            detach: true,
            interrupt_registration: true,
            ..Plan::default()
        }
    }

    /// One passive resample on producer EAGAIN. A second failure closes the
    /// line. No sleep, producer callback or write occurs in this reducer.
    pub fn deferred(&mut self, now: Clocks) -> Plan {
        if now.boottime_ns < self.clocks.boottime_ns || now.monotonic_ns < self.clocks.monotonic_ns
        {
            return self.interrupt();
        }
        self.clocks = now;
        self.polling = None;
        if let Some(at) = self.resample {
            if now.boottime_ns >= at {
                return self.interrupt();
            }
        } else {
            self.resample = now.boottime_ns.checked_add(RESAMPLE_NS);
            if self.resample.is_none() {
                return self.interrupt();
            }
        }
        Plan::default()
    }

    /// First half of advance, before the owner polls the selected line.
    /// The caller sets same_bus_owned for its current bus even before a line
    /// exists. crosscheck must be the independent, stable producer sample.
    pub fn advance(&mut self, now: Clocks, s: Snapshot, line: Option<Line>) -> Plan {
        let e = s.evidence;
        let current = s.current;
        let key = current.key();
        let mark = i128::from(now.boottime_ns) - i128::from(now.monotonic_ns);
        let Ok(mark) = i64::try_from(mark) else {
            return self.interrupt();
        };
        if !e.same_bus_owned
            || matches!(e.observed_generation, None | Some(0))
            || e.observed_generation != e.line_generation
            || !e.no_flight
            || !e.awake
            || now.monotonic_ns < self.clocks.monotonic_ns
            || now.boottime_ns < self.clocks.boottime_ns
        {
            return self.interrupt();
        }
        if self.resample.is_some_and(|at| now.boottime_ns < at) {
            return Plan::default();
        }
        self.resample = None;
        // The first observation starts the quiet period before a line
        // exists. Two internally consistent but different generations must
        // never combine into one initial settings admission. Keep the floor
        // across interruptions just like the last immutable record.
        if e.crosscheck != Some(current)
            || self.last.is_some_and(|old| {
                key.run_ns < old.key().run_ns
                    || key.run_ns == old.key().run_ns
                        && (self.generation != e.observed_generation
                            || !current.sample().follows(old.sample()))
            })
        {
            return self.interrupt();
        }
        self.clocks = now;
        self.polling = None;
        self.last = Some(current);
        self.generation = e.observed_generation;
        self.deadline = None;
        let mut plan = Plan::default();
        let mut line = line;
        if line.is_some_and(|l| !e.current_line || self.selection != Some(l.selection)) {
            plan = self.interrupt();
            line = None;
        }
        if self.candidate != Some(key) {
            let local = line.is_some_and(|l| {
                l.spent
                    && !l.closed
                    && !l.contact
                    && l.selection.run_ns == key.run_ns
                    && l.selection.epoch.checked_add(1) == Some(key.epoch)
                    && current.sample().status() == Status::Ready
                    && key.card_event == current.boundary()
                    && l.last
                        .is_some_and(|old| current.sample().follows(old.sample()))
            });
            if local {
                self.fence = Some((key.run_ns, key.epoch));
                plan.preserve_unlock = true;
            } else {
                plan.detach |= line.is_some() || self.candidate.is_some();
                line = None;
                self.selection = None;
            }
            self.candidate = Some(key);
            self.quiet = now.monotonic_ns;
            self.wake = mark;
        }
        if self.wake.abs_diff(mark) >= MAX_CLOCK_DRIFT_NS {
            plan.interrupt_registration = true;
            self.quiet = now.monotonic_ns;
            self.wake = mark;
        }
        let quiet_at = self.quiet.saturating_add(QUIET_NS);
        let clock = now.monotonic_ns;
        if clock < quiet_at {
            self.deadline = now.boottime_ns.checked_add(quiet_at - clock);
            if line.is_none() {
                return plan;
            }
        }
        if line.is_none() {
            let pair = (key.run_ns, key.epoch);
            plan.create = Some(key);
            self.selection = Some(key);
            plan.closed = self.fence == Some(pair);
            self.fence = Some(pair);
        }
        let boot_at = key.run_ns.saturating_add(BOOT_NS);
        let passive = match line {
            Some(l) if l.contact => l.closed,
            _ => !e.port_ready || !e.idle || clock < boot_at || clock < quiet_at,
        };
        if passive && clock < boot_at && self.deadline.is_none() {
            self.deadline = now.boottime_ns.checked_add(boot_at - clock);
        }
        plan.poll = if passive {
            Poll::Passive
        } else {
            Poll::Settings
        };
        self.polling = Some(current);
        plan
    }

    /// Second half, consuming exactly one scheduled poll. Supply the actual
    /// resulting line after any detach/create and its fresh owner evidence.
    pub fn finish(&mut self, now: Clocks, mut s: Snapshot, line: Line) -> After {
        let e = &mut s.evidence;
        let key = s.current.key();
        if self.polling.take() != Some(s.current)
            || self.candidate != Some(key)
            || self.selection != Some(line.selection)
            || !line.last.is_some_and(|last| last.key() == key)
            || !e.objects
            || !e.current_line
            || !e.same_bus_owned
            || !e.awake
            || !e.no_flight
            || e.observed_generation.is_none()
            || now.boottime_ns < self.clocks.boottime_ns
            || now.monotonic_ns < self.clocks.monotonic_ns
        {
            let _ = self.interrupt();
            return After {
                detach: true,
                ..After::default()
            };
        }
        self.clocks = now;
        let mut out = After::default();
        if let Some(d) = line.dormant {
            let age = now.boottime_ns.checked_sub(d.at);
            let fresh = age.is_some_and(|t| t < DORMANT_NS);
            if !e.idle || !e.port_ready {
                out.clear_dormant = !fresh;
                if fresh {
                    let due = d.at.saturating_add(DORMANT_NS);
                    self.deadline = Some(self.deadline.map_or(due, |at| at.min(due)));
                }
                return out;
            }
            out.clear_dormant = true;
            // A line callback can outlive the sample that scheduled it. Only
            // refer a still-current negative domain observation to the radio
            // owner. That owner retains all claim and dispatch checks.
            let mark = i128::from(now.boottime_ns) - i128::from(now.monotonic_ns);
            out.assess_dormant = fresh
                && !line.closed
                && line.contact
                && e.query_idle
                && e.registration_count == Some(0)
                && e.observed_generation == self.generation
                && e.observed_generation == e.line_generation
                && d.last == s.current
                && line.last == Some(s.current)
                && e.crosscheck == Some(s.current)
                && mark.abs_diff(i128::from(self.wake)) < u128::from(MAX_CLOCK_DRIFT_NS);
        }
        e.wake_offset_ns = Some(self.wake);
        e.quiet_since_monotonic_ns = Some(self.quiet);
        if line.last != Some(s.current) {
            e.crosscheck = None
        }
        out.track = Some(s);
        out
    }
}
