//! Single-owner MM radio adapter. No transport, service, worker or bus.
#![forbid(unsafe_code)]
#![doc = include_str!("../README.uk.md")]

mod completion;
mod owner;
mod types;

pub use a22x_radio_core::{
    events, flight, Binding, DataChange, Error as PolicyError, Ims, Outcome, Power, RadioEvents,
    Reason, Request, Slot, Snapshot,
};
use a22x_radio_core::{Event, Intent, State, Update};
pub use a22x_radio_files::{Error as FileError, Scope};
use a22x_radio_files::{Files, Intent as Marker};
pub use owner::{Callbacks, Histories, Notification, Tile};
use std::fs::File;
pub use types::*;

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy)]
struct Prepared {
    handoff_ns: Option<u64>,
    sample: Snapshot,
}

/// One instance for the lifetime of the unique MM name. No authorization
/// decision is cached. MM owns the durable journal and all external actions.
pub struct Service {
    epoch: u32,
    lost: bool,
    files: Files,
    state: State,
    bound: [Option<Binding>; 2],
    sleeping: bool,
    anchor: Option<Binding>,
    follow: Option<Due>,
    clock_ns: u64,
    request_serial: u64,
    attempt: Option<Attempt>,
    prepared: Option<Prepared>,
    fence: Option<Fence>,
}

impl Service {
    pub fn open(root: File, epoch: u32) -> Result<Self> {
        Self::with_files(epoch, || Files::open(root))
    }

    /// The live R1 admission covers the primary data marker only. It
    /// cannot authorize a power, tray-reselection or mode request.
    pub fn admitted_run(root: File, epoch: u32) -> Result<Self> {
        Self::with_files(epoch, || Files::admitted_run(root))
    }

    pub fn data_only(&self) -> bool {
        self.files.data_only()
    }

    fn with_files(
        epoch: u32,
        open: impl FnOnce() -> std::result::Result<Files, FileError>,
    ) -> Result<Self> {
        if epoch == 0 {
            return Err(Error::Unauthorized);
        }
        Ok(Self {
            epoch,
            lost: false,
            files: open()?,
            state: State::default(),
            bound: [None; 2],
            sleeping: false,
            anchor: None,
            follow: None,
            clock_ns: 0,
            request_serial: 0,
            attempt: None,
            prepared: None,
            fence: None,
        })
    }

    pub fn uncertain(&self) -> Option<Fence> {
        self.fence
    }

    /// Read-only evidence for this poll. The background owner may sample
    /// both slots, but cannot infer a power grant from the result.
    pub fn flight_sample(
        &self,
        owners: [Option<Binding>; 2],
        obs: Observation,
    ) -> Option<Snapshot> {
        if self.lost
            || self.sleeping
            || self.fence.is_some()
            || self.attempt.is_some()
            || self.follow.is_some()
            || self.bound != owners
            || self.clock_ns != obs.boot_ns
        {
            return None;
        }
        self.state.flight_sample(owners, obs.boot_ns).filter(|s| {
            s.monotonic_ns == obs.monotonic_ns && s.blocked == obs.blocked && s.idle == obs.idle
        })
    }
    /// Observed soft block only. None means no current primary observation.
    pub fn blocked(&self) -> Option<bool> {
        if self.lost
            || self.sleeping
            || self.binding(Slot::One).is_none()
            || self.state.needs_generation(Slot::One)
        {
            return None;
        }
        self.state.blocked()
    }

    pub fn pending(&self) -> Option<Attempt> {
        self.attempt
    }

    /// Set only by the confirmed primary FlightChanged event. A deadline
    /// alone is ambiguous because the IMS and tray timers share the scheduler.
    pub fn pending_follow(&self) -> Option<Due> {
        self.follow
    }

    /// A due callback is spent even if fresh authority, a binding or a
    /// driver sample cannot be obtained. Cancellation creates no operation.
    pub fn cancel_follow(&mut self, epoch: u32, due: Due) -> bool {
        if self.epoch != epoch || self.follow != Some(due) {
            return false;
        }
        self.follow = None;
        self.state.cancel_follow(due.edge)
    }

    pub fn binding(&self, slot: Slot) -> Option<Binding> {
        self.bound[slot as usize]
    }
    pub fn deadline_ns(&self) -> Option<u64> {
        if self.lost || self.sleeping || self.fence.is_some() {
            None
        } else {
            self.state.deadline_ns()
        }
    }

    fn authorize(&mut self, auth: Authority) -> Result<()> {
        if auth.epoch != self.epoch {
            return Err(Error::Stale);
        }
        if self.lost {
            return Err(Error::OwnerLost);
        }
        if !auth.owns_name {
            let _ = self.owner_lost();
            return Err(Error::OwnerLost);
        }
        if !auth.authorized {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }

    fn admit(&mut self, auth: Authority) -> Result<()> {
        self.authorize(auth)?;
        if self.fence.is_some() || !auth.journal_clear {
            return Err(Error::Uncertain);
        }
        if self.attempt.is_some() {
            return Err(Error::InProgress);
        }
        if self.sleeping {
            return Err(Error::Suspended);
        }
        Ok(())
    }

    fn current(&self, owner: Binding) -> Result<()> {
        if self.binding(owner.slot) != Some(owner) {
            return Err(Error::Stale);
        }
        Ok(())
    }

    /// Retire the prior generation with interrupt before installing a new one.
    pub fn bind(&mut self, auth: Authority, owner: Binding) -> Result<()> {
        self.authorize(auth)?;
        if self.binding(owner.slot).is_some_and(|old| old != owner) {
            return Err(Error::Stale);
        }
        self.files.bind(owner)?;
        self.bound[owner.slot as usize] = Some(owner);
        Ok(())
    }

    fn effects(&self, mut effects: Effects) -> Effects {
        effects.suspended = self.sleeping;
        effects.deadline_ns = self.deadline_ns();
        effects.uncertain = self.fence;
        effects
    }

    fn record_fence(&mut self, operation: Operation, cause: Cause) {
        self.fence = Some(Fence {
            epoch: self.epoch,
            operation,
            marker: self.files.uncertain(),
            cause,
        });
        self.attempt = None;
        self.prepared = None;
    }

    fn interrupted(&mut self) {
        if let Some(attempt) = self.attempt {
            self.record_fence(Operation::Power(attempt), Cause::Interrupted);
        }
    }

    pub fn interrupt(&mut self, owner: Binding) -> Result<Effects> {
        self.current(owner)?;
        // A newly bound line may disappear before the first policy
        // sample. No earlier flight callback may cross that replacement.
        if self.follow.take().is_some() && self.state.needs_generation(owner.slot) {
            self.state.owner_lost();
            self.interrupted();
            let mut effects = Effects::default();
            self.retire(&mut effects)?;
            return Ok(self.effects(effects));
        }
        if !self.state.needs_generation(owner.slot) {
            self.state.interrupt(owner)?;
        }
        self.files.interrupt(owner)?;
        self.bound[owner.slot as usize] = None;
        if self.attempt.is_some_and(|a| a.owner == owner) {
            self.interrupted();
        }
        let mut effects = Effects::default();
        effects.retire[owner.slot as usize] = Some(owner);
        effects.boundary();
        Ok(self.effects(effects))
    }

    pub fn owner_lost(&mut self) -> Effects {
        self.lost = true;
        self.follow = None;
        self.files.owner_lost();
        self.state.owner_lost();
        if let Some(attempt) = self.attempt {
            self.record_fence(Operation::Power(attempt), Cause::OwnerLost);
        }
        let mut effects = Effects {
            retire: std::mem::take(&mut self.bound),
            ..Effects::default()
        };
        effects.boundary();
        effects.rescan = false;
        self.effects(effects)
    }

    fn read(&mut self, obs: Observation, change: DataChange) -> Result<Snapshot> {
        if self.sleeping {
            return Err(Error::Suspended);
        }
        if obs.boot_ns < self.clock_ns || obs.monotonic_ns > obs.boot_ns {
            return Err(Error::Clock);
        }
        self.clock_ns = obs.boot_ns;
        self.files
            .snapshot(obs.boot_ns, obs.monotonic_ns, obs.blocked, obs.idle, change)
            .map_err(Error::File)
    }

    fn ingest(
        &mut self,
        owner: Binding,
        obs: Observation,
        snapshot: Snapshot,
        effects: &mut Effects,
    ) -> Result<()> {
        self.current(owner)?;
        let update = self
            .state
            .observe(owner, obs.boot_ns, Event::Sample(snapshot))?;
        // An intervening switch change supersedes the original flight
        // decision even if the switches revert before the verdict arrives.
        if self.attempt.is_some_and(|a| a.reason == Reason::Flight)
            && self.prepared.is_some_and(|p| {
                p.sample.data_off != snapshot.data_off
                    || p.sample.radio != snapshot.radio
                    || p.sample.blocked != snapshot.blocked
            })
        {
            self.prepared = None;
        }
        effects.snapshot = Some(snapshot);
        if matches!(update, Update::Observed { resumed: true, .. }) {
            effects.boundary();
            effects.resumed = true;
            self.follow = None;
            self.interrupted();
        }
        Ok(())
    }

    fn capture(&mut self, owner: Binding, obs: Observation) -> Result<Effects> {
        self.current(owner)?;
        let sample = self.read(obs, DataChange::None)?;
        let mut effects = Effects::default();
        self.ingest(owner, obs, sample, &mut effects)?;
        Ok(effects)
    }

    pub fn sample(&mut self, auth: Authority, owner: Binding, obs: Observation) -> Result<Effects> {
        self.authorize(auth)?;
        let effects = self.capture(owner, obs)?;
        Ok(self.effects(effects))
    }

    /// Evaluate only the quiet, health and idle prerequisites on a fresh
    /// secondary sample. This is not permission for any transport action.
    pub fn can_probe(
        &mut self,
        auth: Authority,
        owner: Binding,
        boot_ns: u64,
        run_ns: u64,
        port_ready: bool,
    ) -> Result<bool> {
        self.admit(auth)?;
        self.current(owner)?;
        Ok(self.state.can_probe(owner, boot_ns, run_ns, port_ready)?)
    }

    pub fn suspend(&mut self, auth: Authority, boot_ns: u64) -> Result<Effects> {
        self.authorize(auth)?;
        if boot_ns < self.clock_ns {
            return Err(Error::Clock);
        }
        if self.sleeping {
            return Err(Error::Suspended);
        }
        self.anchor = self
            .bound
            .iter()
            .flatten()
            .copied()
            .find(|b| !self.state.needs_generation(b.slot));
        if let Some(anchor) = self.anchor {
            self.state.observe(anchor, boot_ns, Event::Suspend)?;
        } else {
            // A confirmed flight can retire both lines before its follow
            // callback. No callback from before sleep may be delivered.
            self.state.owner_lost();
        }
        self.clock_ns = boot_ns;
        self.sleeping = true;
        self.follow = None;
        self.interrupted();
        let mut effects = Effects::default();
        effects.boundary();
        effects.rescan = false;
        Ok(self.effects(effects))
    }

    pub fn resume(&mut self, auth: Authority, obs: Observation) -> Result<Effects> {
        self.authorize(auth)?;
        if !self.sleeping {
            return Err(Error::Conflict);
        }
        if obs.boot_ns < self.clock_ns || obs.monotonic_ns > obs.boot_ns {
            return Err(Error::Clock);
        }
        let snapshot = self.files.snapshot(
            obs.boot_ns,
            obs.monotonic_ns,
            obs.blocked,
            obs.idle,
            DataChange::None,
        )?;
        if let Some(anchor) = self.anchor.filter(|a| self.binding(a.slot) == Some(*a)) {
            self.state.observe(anchor, obs.boot_ns, Event::Resume)?;
        } else {
            self.state.owner_lost();
        }
        self.anchor = None;
        self.sleeping = false;
        self.clock_ns = obs.boot_ns;
        let mut effects = Effects {
            resumed: true,
            snapshot: Some(snapshot),
            ..Effects::default()
        };
        if let Some(owner) = self.binding(Slot::One) {
            self.ingest(owner, obs, snapshot, &mut effects)?;
        }
        effects.boundary();
        Ok(self.effects(effects))
    }

    /// A data switch only updates local data policy. Even if this completes
    /// the pair of switches, Flight must be evaluated separately by MM.
    pub fn set_data(
        &mut self,
        auth: Authority,
        scope: impl Into<Scope>,
        serial: u64,
        obs: Observation,
        enabled: bool,
    ) -> Result<Effects> {
        // The admitted run directory requires the exact tile proof and
        // ordered callbacks in enable(). A bare method value is insufficient.
        if self.data_only() {
            return Err(Error::Unauthorized);
        }
        self.set_data_checked(auth, scope.into(), serial, obs, enabled, || Ok(()))
    }

    fn set_data_checked(
        &mut self,
        auth: Authority,
        scope: Scope,
        serial: u64,
        obs: Observation,
        enabled: bool,
        before_commit: impl FnOnce() -> Result<()>,
    ) -> Result<Effects> {
        self.admit(auth)?;
        if let Scope::Line(owner) = scope {
            self.current(owner)?;
        }
        let before = self.read(obs, DataChange::None)?;
        let mut effects = Effects {
            snapshot: Some(before),
            ..Effects::default()
        };
        // Observe rfkill before the data change so an old block at
        // startup cannot be confused with a simultaneous flight edge.
        if let Some(owner) = self.binding(Slot::One) {
            self.ingest(owner, obs, before, &mut effects)?;
        }
        let change = DataChange::requested(before.data_off, enabled);
        if effects.resumed || change == DataChange::None {
            return Ok(self.effects(effects));
        }
        let operation = Operation::Data {
            scope,
            serial,
            change,
        };
        // D18 forgets recovery before changing the marker. The file layer
        // still checks the exact sampled pair after this callback.
        before_commit()?;
        let result = self
            .files
            .apply(scope, serial, obs.boot_ns, Marker::Data(change))?;
        effects.snapshot = None;
        if result != Outcome::Confirmed {
            self.record_fence(operation, Cause::MarkerUnknown);
        } else {
            let published = self.read(obs, change).and_then(|after| {
                effects.snapshot = Some(after);
                if let Some(owner) = self.binding(Slot::One) {
                    self.ingest(owner, obs, after, &mut effects)?;
                }
                Ok(())
            });
            match published {
                Ok(()) => {
                    effects.data_changed(change);
                    effects.action = Action::DataChanged {
                        scope,
                        serial,
                        change,
                    };
                }
                Err(error) => self.record_fence(operation, Cause::Observation(error)),
            }
        }
        Ok(self.effects(effects))
    }

    /// Return a decision to the sole MM owner. Only Switch starts an
    /// outstanding power transition. No executor is called by this adapter.
    pub fn prepare(
        &mut self,
        auth: Authority,
        owner: Binding,
        serial: u64,
        obs: Observation,
        request: Request,
    ) -> Result<Effects> {
        self.admit(auth)?;
        if self.data_only() {
            return Err(Error::Unauthorized);
        }
        if serial <= self.request_serial {
            return Err(Error::Stale);
        }
        let mut effects = self.capture(owner, obs)?;
        self.request_serial = serial;
        if effects.resumed {
            return Ok(self.effects(effects));
        }
        let intent = self.state.prepare(owner, serial, obs.boot_ns, request);
        if let Request::Follow { edge, .. } = request {
            if self.follow.is_some_and(|due| due.edge == edge)
                && matches!(
                    intent,
                    Ok(Intent::Switch { .. }) | Err(PolicyError::Timeout | PolicyError::WrongState)
                )
            {
                self.follow = None;
            }
        }
        effects.action = match intent? {
            Intent::Idle => Action::None,
            Intent::Wait {
                owner,
                serial,
                until_ns,
            } => Action::Wait {
                owner,
                serial,
                until_ns,
            },
            Intent::StopIms {
                owner,
                serial,
                until_ns,
            } => Action::StopIms {
                owner,
                serial,
                until_ns,
            },
            Intent::Switch {
                owner,
                serial,
                power,
                reason,
            } => {
                let attempt = Attempt {
                    epoch: self.epoch,
                    owner,
                    serial,
                    power,
                    reason,
                };
                self.attempt = Some(attempt);
                self.prepared = effects.snapshot.map(|sample| Prepared {
                    handoff_ns: Some(obs.boot_ns),
                    sample,
                });
                Action::Switch(attempt)
            }
        };
        Ok(self.effects(effects))
    }

    /// Validate one outstanding power decision immediately before its sole
    /// handoff. Consume this witness even on a failed check. The owner must
    /// settle a refusal via complete, never repeat a submission.
    pub fn check_handoff(
        &mut self,
        auth: Authority,
        attempt: Attempt,
        obs: Observation,
    ) -> Result<()> {
        self.authorize(auth)?;
        if self.attempt != Some(attempt) {
            return Err(Error::Stale);
        }
        let Some(Prepared {
            handoff_ns: Some(boot),
            sample: old,
        }) = self.prepared
        else {
            return Err(Error::Stale);
        };
        self.prepared = None;
        self.current(attempt.owner)?;
        if self.fence.is_some() || !auth.journal_clear {
            return Err(Error::Uncertain);
        }
        let fresh = self.read(obs, DataChange::None)?;
        let slept =
            (boot - old.monotonic_ns).abs_diff(obs.boot_ns - obs.monotonic_ns) >= flight::SLEEP_NS;
        if slept
            || fresh.data_off != old.data_off
            || fresh.radio != old.radio
            || fresh.blocked != old.blocked
            || fresh.idle != old.idle
        {
            return Err(Error::Stale);
        }
        // Keep only the switch witness. A second handoff is never valid.
        self.prepared = Some(Prepared {
            handoff_ns: None,
            sample: old,
        });
        Ok(())
    }
}
