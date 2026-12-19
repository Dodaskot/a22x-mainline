//! Pure scheduling decisions for the existing MM owner. No service loop,
//! timer thread, transport, sleeping or automatic operation retries.
#![forbid(unsafe_code)]
#![doc = include_str!("../README.uk.md")]
pub mod cycle;
mod deadlines;
pub mod launch;
mod lifecycle;
mod poll;

pub use a22x_telephony::{
    subscription::{Binding, Slot},
    Error,
};
use deadlines::Queue;
pub use deadlines::{Alarm, Engine, Scope};
pub use lifecycle::{
    Claim, Cleanup, Config, Exit, NetworkEvent, NetworkPlan, Shutdown, Start, Startup, CLAIM_ORDER,
};
pub use poll::{Facts, Step};
use std::time::Duration;

const MS: u64 = 1_000_000;
pub const GENERAL_NS: u64 = 2_000 * MS;
pub const INITIAL_NS: u64 = 250 * MS;
pub const RADIO_NS: u64 = 150 * MS;
pub const SMS_NS: u64 = 1_000 * MS;
pub const PENDING_NS: u64 = 12 * MS;
pub const WRITER_NS: u64 = 6 * MS;
pub const SLEEP_NS: u64 = 100 * MS;
pub const WWAN_TIMEOUT_MS: u32 = 3000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clock {
    pub boot_ns: u64,
    pub monotonic_ns: u64,
}

impl Clock {
    fn check(self, previous: Self) -> Result<u64, Error> {
        if self.boot_ns < previous.boot_ns || self.monotonic_ns < previous.monotonic_ns {
            return Err(Error::Stale);
        }
        if self.boot_ns > u64::MAX - GENERAL_NS {
            return Err(Error::TooMany);
        }
        self.boot_ns
            .checked_sub(self.monotonic_ns)
            .ok_or(Error::InvalidArgs)
    }
}

/// Update after the owner's progress work. Repeating an unchanged condition
/// must not move any existing deadline later.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    pub pending: bool,
    pub inbox_busy: bool,
    /// Mirrors RadioEvents::timer_armed, including probing and fallback.
    pub radio_timer: bool,
}

impl Activity {
    fn interval(self) -> Option<u64> {
        if self.inbox_busy {
            Some(WRITER_NS)
        } else if self.pending {
            Some(PENDING_NS)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Input {
    /// Presence from the current sample. If the fast poll changes this,
    /// supply its final result to Scheduler::finish_initial.
    pub present: bool,
    pub sensitive: bool,
    pub mutating: bool,
    pub radio_ready: bool,
    pub source_ready: bool,
    pub progress_ready: bool,
    pub resumed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timer {
    General,
    Initial,
    Radio,
    Sms,
}

#[must_use]
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Verify a sensitive caller before refreshing or serving it.
    pub verify_before: bool,
    pub confirm_profile: bool,
    pub refresh_before: bool,
    /// Invoke Manager::poll once before accept, even on coinciding timers.
    pub progress_before: bool,
    /// A mutation needs its own post-accept progress turn.
    pub progress_after: bool,
    /// Full ordered Python poll. Initial and general timers coalesce.
    pub poll: bool,
    pub general: bool,
    pub initial: bool,
    pub timed_radio: bool,
    pub radio: bool,
    pub sms: bool,
    pub resumed: bool,
    /// Drain histories first. Recheck current() after any owner update.
    pub due: Vec<Alarm>,
}

impl Plan {
    /// Source registration order when several Python timers become ready at
    /// once. The existing native manager still receives one progress turn.
    pub fn timers(&self) -> impl Iterator<Item = Timer> {
        [
            self.general.then_some(Timer::General),
            self.initial.then_some(Timer::Initial),
            self.timed_radio.then_some(Timer::Radio),
            self.sms.then_some(Timer::Sms),
        ]
        .into_iter()
        .flatten()
    }
}

#[derive(Default)]
pub struct Scheduler {
    config: Config,
    epoch: u32,
    stopped: bool,
    polling: bool,
    failed: bool,
    clock: Clock,
    mark: u64,
    general: u64,
    initial: Option<u64>,
    initial_dispatched: bool,
    radio: Option<u64>,
    sms: u64,
    source: Option<u64>,
    progress: Option<u64>,
    activity: Activity,
    queue: Queue,
}

impl Scheduler {
    /// Prepare for CLAIM_ORDER. With no secondary cleanup on a pre-claim
    /// failure the caller may equivalently use Scheduler::default().
    pub fn claiming(config: Config) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    fn owned(&self) -> Result<(), Error> {
        if self.epoch == 0 || self.stopped || self.failed {
            Err(Error::WrongState)
        } else {
            Ok(())
        }
    }

    /// Call exactly once after the existing owner has claimed its name.
    /// The returned startup order includes one immediate poll.
    pub fn start_owned(
        &mut self,
        epoch: u32,
        now: Clock,
        config: Config,
    ) -> Result<Startup, Error> {
        if self.stopped || self.epoch != 0 {
            return Err(Error::WrongState);
        }
        if epoch == 0 {
            return Err(Error::InvalidArgs);
        }
        self.mark = now.check(self.clock)?;
        self.clock = now;
        self.epoch = epoch;
        self.config = config;
        let mono = now.monotonic_ns;
        self.general = mono + GENERAL_NS;
        self.initial = Some(mono + INITIAL_NS);
        self.radio = Some(mono + RADIO_NS);
        self.activity.radio_timer = true;
        self.sms = mono + SMS_NS;
        self.source = config.native_source.then_some(mono + RADIO_NS);
        Ok(Startup { epoch, config })
    }

    pub fn shutdown(&mut self, exit: Exit) -> Option<Shutdown> {
        if self.stopped {
            return None;
        }
        self.stopped = true;
        self.queue = Queue::default();
        Some(Shutdown {
            request_quit: !matches!(exit, Exit::Terminate) || self.failed,
            code: match exit {
                Exit::Terminate if !self.failed => 0,
                Exit::NameLost { bus_open: true } if self.epoch == 0 => 73,
                _ => 1,
            },
            cancel: matches!(exit, Exit::NameLost { .. }) && self.config.secondary_data,
            stop_radio: self.epoch != 0 && self.config.radio_events,
        })
    }

    pub fn network(&self, epoch: u32, event: NetworkEvent) -> Result<NetworkPlan, Error> {
        self.owned()?;
        if epoch != self.epoch {
            return Err(Error::Stale);
        }
        Ok(self.config.network(event))
    }

    pub fn bind(&mut self, owner: Binding) -> Result<(), Error> {
        self.owned()?;
        self.queue.bind(owner)
    }
    pub fn interrupt(&mut self, owner: Binding) -> Result<(), Error> {
        self.owned()?;
        self.queue.interrupt(owner)
    }
    pub fn binding(&self, slot: Slot) -> Option<Binding> {
        self.queue.binding(slot)
    }

    /// Allocate a new strictly increasing alarm token per engine and
    /// generation when its next absolute BOOTTIME deadline changes.
    pub fn schedule(
        &mut self,
        scope: impl Into<Scope>,
        engine: Engine,
        token: u64,
        boot_ns: u64,
    ) -> Result<(), Error> {
        self.owned()?;
        self.queue
            .schedule(self.epoch, scope.into(), engine, token, boot_ns)
    }

    pub fn cancel(
        &mut self,
        scope: impl Into<Scope>,
        engine: Engine,
        token: u64,
    ) -> Result<(), Error> {
        self.owned()?;
        self.queue.cancel(scope.into(), engine, token)
    }

    pub fn current(&self, alarm: &Alarm) -> bool {
        !self.stopped && !self.failed && self.epoch == alarm.epoch && self.queue.current(alarm)
    }

    /// Optional correction after a fast poll changes presence. Call before
    /// the next turn. General polls cannot rearm a retired fast timer.
    pub fn finish_initial(&mut self, present: bool) -> Result<(), Error> {
        self.owned()?;
        if !self.initial_dispatched {
            return Err(Error::WrongState);
        }
        self.initial_dispatched = false;
        self.initial = (!present).then_some(self.clock.monotonic_ns + INITIAL_NS);
        Ok(())
    }

    pub fn activity(&mut self, now: Clock, activity: Activity) -> Result<(), Error> {
        self.owned()?;
        now.check(self.clock)?;
        self.clock = now;
        if self.config.radio_events && self.activity.radio_timer != activity.radio_timer {
            self.radio = activity.radio_timer.then_some(now.monotonic_ns + RADIO_NS);
        }
        if self.activity.interval() != activity.interval() {
            self.progress = activity.interval().map(|delay| {
                let next = now.boot_ns + delay;
                self.progress.map_or(next, |earlier| earlier.min(next))
            });
        }
        self.activity = activity;
        Ok(())
    }

    /// Convert MONOTONIC timers at the point of waiting. A resume must
    /// force a fresh generation observation before any service deadlines.
    pub fn deadline_ns(&self, now: Clock) -> Result<Option<u64>, Error> {
        if self.stopped || self.failed || self.epoch == 0 {
            return Ok(None);
        }
        let mark = now.check(self.clock)?;
        if self.mark.abs_diff(mark) >= SLEEP_NS {
            return Ok(Some(now.boot_ns));
        }
        let mono = [
            Some(self.general),
            self.initial,
            self.radio,
            Some(self.sms),
            self.source,
        ]
        .into_iter()
        .flatten()
        .min()
        .ok_or(Error::Protocol)?;
        let periodic = now.boot_ns + mono.saturating_sub(now.monotonic_ns);
        Ok([Some(periodic), self.progress, self.queue.next()]
            .into_iter()
            .flatten()
            .min())
    }

    /// The bus wait is never zero. A caller that already has work can call
    /// turn directly. Waiting is always delegated to the existing owner loop.
    pub fn wait(&self, now: Clock) -> Result<Option<Duration>, Error> {
        Ok(self
            .deadline_ns(now)?
            .map(|deadline| Duration::from_nanos(deadline.saturating_sub(now.boot_ns).max(MS))))
    }

    /// Trigger each overdue timer at most once. Rebase on dispatch instead
    /// of replaying every missed interval after a slow callback or suspend.
    pub fn turn(&mut self, now: Clock, input: Input) -> Result<Plan, Error> {
        if self.polling {
            return Err(Error::InProgress);
        }
        self.owned()?;
        let mark = now.check(self.clock)?;
        self.clock = now;
        let resumed = input.resumed || self.mark.abs_diff(mark) >= SLEEP_NS;
        if resumed {
            self.mark = mark;
        }
        let mono = now.monotonic_ns;
        let general = mono >= self.general;
        if general {
            self.general = mono + GENERAL_NS;
        }
        let initial = self.initial.is_some_and(|at| mono >= at);
        self.initial_dispatched = initial;
        if initial {
            self.initial = (!input.present).then_some(mono + INITIAL_NS);
        }
        let timed_radio = self.radio.is_some_and(|at| mono >= at);
        if timed_radio {
            self.radio = Some(mono + RADIO_NS);
        }
        let radio = timed_radio || input.radio_ready || resumed;
        let sms = mono >= self.sms;
        if sms {
            self.sms = mono + SMS_NS;
        }
        let source = self.source.is_some_and(|at| mono >= at);
        if source || (self.config.native_source && input.sensitive) {
            self.source = Some(mono + RADIO_NS);
        }
        let progress = self.progress.is_some_and(|at| now.boot_ns >= at);
        if progress {
            self.progress = self.activity.interval().map(|delay| now.boot_ns + delay);
        }
        let due = self.queue.take(now.boot_ns);
        let poll = general || initial;
        let refresh = poll
            || resumed
            || input.source_ready
            || source
            || due.iter().any(|a| a.engine == Engine::Source);
        Ok(Plan {
            verify_before: input.sensitive,
            confirm_profile: !input.sensitive && refresh,
            refresh_before: refresh || input.sensitive,
            progress_before: progress
                || refresh
                || input.sensitive
                || radio
                || sms
                || input.progress_ready
                || !due.is_empty(),
            progress_after: input.mutating,
            poll,
            general,
            initial,
            timed_radio,
            radio,
            sms,
            resumed,
            due,
        })
    }
}

impl Scheduler {
    /// Mirror the existing profile owner's next absolute BOOTTIME deadline.
    /// The owner alone evaluates initial_check and its journal. An expired
    /// value cannot arm another pass. None withdraws only this line's alarm.
    /// Use either this function or manual Profile tokens for one binding.
    pub fn profile_deadline(
        &mut self,
        owner: Binding,
        next: Option<u64>,
    ) -> Result<Option<u64>, Error> {
        self.owned()?;
        if self.binding(owner.slot) != Some(owner) {
            return Err(Error::Stale);
        }
        if next.is_some_and(|at| at <= self.clock.boot_ns) {
            return Err(Error::Stale);
        }
        self.queue.profile_deadline(self.epoch, owner, next)
    }
}
