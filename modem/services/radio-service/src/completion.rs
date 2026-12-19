use super::*;

impl Service {
    pub(super) fn retire(&mut self, effects: &mut Effects) -> Result<()> {
        self.follow = None;
        for owner in self.bound.into_iter().flatten() {
            if !self.state.needs_generation(owner.slot) {
                self.state.interrupt(owner)?;
            }
            self.files.interrupt(owner)?;
            effects.retire[owner.slot as usize] = Some(owner);
        }
        self.bound = [None; 2];
        effects.boundary();
        Ok(())
    }

    fn unknown(&mut self, attempt: Attempt, cause: Cause, mut effects: Effects) -> Result<Effects> {
        self.record_fence(Operation::Power(attempt), cause);
        if self.state.uncertain().is_none() {
            self.state.observe(
                attempt.owner,
                self.clock_ns,
                Event::Result {
                    serial: attempt.serial,
                    outcome: Outcome::Unknown,
                },
            )?;
        }
        if attempt.reason == Reason::Flight {
            self.retire(&mut effects)?;
        }
        effects.snapshot = None;
        effects.rescan = true;
        Ok(self.effects(effects))
    }

    /// The caller attests the physical result independently. A successful
    /// queue submission alone is not confirmation. The local marker serial
    /// is used only for a confirmed primary Flight.
    pub fn complete(
        &mut self,
        auth: Authority,
        attempt: Attempt,
        obs: Observation,
        outcome: Outcome,
        marker_serial: u64,
    ) -> Result<Effects> {
        self.authorize(auth)?;
        if self.fence.is_some() {
            return Err(Error::Uncertain);
        }
        if self.attempt != Some(attempt) {
            return Err(Error::Stale);
        }
        self.current(attempt.owner)?;
        let mut effects = match self.capture(attempt.owner, obs) {
            Ok(view) => view,
            Err(error) => {
                return self.unknown(attempt, Cause::Observation(error), Effects::default())
            }
        };
        if self.fence.is_some() {
            return Ok(self.effects(effects));
        }
        if outcome == Outcome::Unknown || (outcome == Outcome::Confirmed && !auth.journal_clear) {
            return self.unknown(attempt, Cause::Unknown, effects);
        }
        if outcome == Outcome::Confirmed && attempt.reason == Reason::Flight {
            let Some(basis) = self.prepared else {
                return self.unknown(attempt, Cause::MarkerChanged, effects);
            };
            if matches!(marker_serial, 0 | u64::MAX) {
                return self.unknown(attempt, Cause::MarkerUnknown, effects);
            }
            if effects.snapshot.is_some_and(|s| s.radio == attempt.power) {
                return self.unknown(attempt, Cause::MarkerChanged, effects);
            }
            let intent = Marker::Flight(attempt.power);
            match self
                .files
                .apply(attempt.owner, marker_serial, obs.boot_ns, intent)
            {
                Ok(Outcome::Confirmed) => {}
                Ok(_) => return self.unknown(attempt, Cause::MarkerUnknown, effects),
                Err(error) => return self.unknown(attempt, Cause::Marker(error), effects),
            }
            effects.snapshot = match self.read(obs, DataChange::None) {
                Ok(snapshot)
                    if snapshot.radio == attempt.power
                        && snapshot.data_off == basis.sample.data_off =>
                {
                    Some(snapshot)
                }
                Ok(_) => return self.unknown(attempt, Cause::MarkerChanged, effects),
                Err(error) => return self.unknown(attempt, Cause::Observation(error), effects),
            };
        }
        let event = Event::Result {
            serial: attempt.serial,
            outcome,
        };
        let update = match self.state.observe(attempt.owner, obs.boot_ns, event) {
            Ok(update) => update,
            Err(error) => return self.unknown(attempt, Cause::Observation(error.into()), effects),
        };
        self.attempt = None;
        self.prepared = None;
        effects.action = Action::Settled { attempt, outcome };
        match update {
            Update::FlightChanged {
                serial,
                power,
                follow_ns,
                ..
            } => {
                self.retire(&mut effects)?;
                effects.disconnect_data = power == Power::Off;
                effects.follow = follow_ns.map(|at_ns| Due {
                    edge: serial,
                    at_ns,
                });
                self.follow = effects.follow;
            }
            Update::RestoreDue { serial, at_ns, .. } => {
                effects.clear_registration = true;
                effects.restore = Some(Due {
                    edge: serial,
                    at_ns,
                });
            }
            Update::Confirmed { .. } => {
                effects.rescan = true;
                effects.clear_registration = true;
            }
            Update::Rejected { .. } => {}
            _ => return Err(Error::Conflict),
        }
        Ok(self.effects(effects))
    }

    fn reconcile_marker(&mut self, fence: Fence, verdict: Option<Outcome>) -> Result<()> {
        match (fence.marker, verdict) {
            (None, None) => Ok(()),
            (Some((scope, serial)), Some(outcome)) if outcome != Outcome::Unknown => {
                self.files.reconcile(scope, serial, outcome)?;
                // Do not request the same verdict twice, even if the
                // subsequent observation or policy check fails.
                self.fence = Some(Fence {
                    marker: None,
                    ..fence
                });
                Ok(())
            }
            _ => Err(Error::Conflict),
        }
    }

    /// Only an independent verdict for the exact unresolved token is valid.
    /// No path here emits Switch, starts an IMS worker or replays a callback.
    pub fn reconcile(
        &mut self,
        auth: Authority,
        fence: Fence,
        obs: Observation,
        evidence: Evidence,
    ) -> Result<Effects> {
        self.authorize(auth)?;
        if self.fence != Some(fence) {
            return Err(Error::Stale);
        }
        if self.sleeping {
            return Err(Error::Suspended);
        }
        // Reject stale clocks or an unusable root before consuming a
        // subordinate marker receipt. Re-read after the independent verdict.
        self.read(obs, DataChange::None)?;
        let mut effects = Effects::default();
        let matched = match (fence.operation, evidence) {
            (Operation::Data { change, .. }, Evidence::Data(outcome))
                if outcome != Outcome::Unknown =>
            {
                self.reconcile_marker(fence, fence.marker.map(|_| outcome))?;
                let sample = self.read(obs, DataChange::None)?;
                let matched = sample.data_off == (change == DataChange::Disable);
                if matched != (outcome == Outcome::Confirmed) {
                    return Err(Error::Conflict);
                }
                effects.snapshot = Some(sample);
                if let Some(owner) = self.binding(Slot::One) {
                    self.ingest(owner, obs, sample, &mut effects)?;
                }
                if matched {
                    effects.data_changed(change);
                }
                matched
            }
            (
                Operation::Power(attempt),
                Evidence::Power {
                    actual,
                    marker,
                    repair_serial,
                },
            ) => {
                let owner = self.binding(attempt.owner.slot).ok_or(Error::Stale)?;
                self.reconcile_marker(fence, marker)?;
                let mut sample = self.read(obs, DataChange::None)?;
                if attempt.reason == Reason::Flight && actual != sample.radio {
                    // This is a separate, explicit local correction following
                    // independent proof. Never repeat an unresolved file IO.
                    let serial = repair_serial.ok_or(Error::Conflict)?;
                    if !auth.journal_clear {
                        return Err(Error::Uncertain);
                    }
                    if self
                        .files
                        .apply(owner, serial, obs.boot_ns, Marker::Flight(actual))?
                        != Outcome::Confirmed
                    {
                        self.record_fence(fence.operation, Cause::MarkerUnknown);
                        return Ok(self.effects(effects));
                    }
                    sample = self.read(obs, DataChange::None)?;
                } else if repair_serial.is_some() {
                    return Err(Error::Conflict);
                }
                self.ingest(owner, obs, sample, &mut effects)?;
                let event = Event::Reconciled {
                    serial: attempt.serial,
                    actual,
                };
                let Update::Reconciled { matched, .. } =
                    self.state.observe(owner, obs.boot_ns, event)?
                else {
                    return Err(Error::Conflict);
                };
                if attempt.reason == Reason::Flight {
                    self.retire(&mut effects)?;
                    effects.disconnect_data = actual == Power::Off;
                }
                effects.clear_registration = true;
                matched
            }
            _ => return Err(Error::Conflict),
        };
        self.fence = None;
        effects.action = Action::Reconciled {
            operation: fence.operation,
            matched,
        };
        effects.rescan = true;
        Ok(self.effects(effects))
    }
}
