use crate::{
    core, Action, ActionKey, Attempt, Binding, Clock, Error, Event, Failure, Intent, Outcome,
    Pending, Properties, Reason, Request, Result, Route, Slot, Uncertain, Update, UssiEvent,
};

/// Result of checking the sole pending request or established dialogue.
#[must_use]
pub enum Ownership {
    /// There is no invocation, menu or prepared write to validate.
    Idle,
    Current(Binding),
    /// The old binding was withdrawn. Deliver the update only to it.
    Withdrawn {
        owner: Binding,
        update: Update,
    },
}

/// One instance for both slots throughout the lifetime of the owning MM.
/// A pending write and a previously accepted dialogue can coexist during
/// Respond or Cancel. Preserve both identities until the write is resolved.
#[derive(Default)]
pub struct State {
    pub(crate) core: core::State,
    pub(crate) bindings: [Option<Binding>; 2],
    pub(crate) pending: Option<Pending>,
    pub(crate) active: Option<Attempt>,
    pub(crate) cleanup: Option<Attempt>,
    pub(crate) dialog: Option<(u64, u64)>,
    pub(crate) pipe_floor: u64,
    pub(crate) fence: Option<Attempt>,
    pub(crate) epoch: Option<u64>,
    pub(crate) previous_epoch: u64,
    pub(crate) next_io_floor: u64,
    pub(crate) now: Clock,
    pub(crate) seen: Option<u32>,
    pub(crate) cut: Option<(Binding, u32)>,
    pub(crate) slot_floor: [Option<u32>; 2],
}

impl State {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn bind(&mut self, owner: Binding) -> Result<()> {
        self.core.bind(owner)?;
        if self.binding(owner.slot).is_none() {
            self.slot_floor[owner.slot as usize] = self.seen;
        }
        self.bindings[owner.slot as usize] = Some(owner);
        Ok(())
    }

    pub fn binding(&self, slot: Slot) -> Option<Binding> {
        self.bindings[slot as usize]
    }

    pub(crate) fn require(&self, owner: Binding) -> Result<()> {
        if self.binding(owner.slot) != Some(owner) {
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub(crate) fn sample(&mut self, now: Clock) -> Result<()> {
        if now.boot_ns < self.now.boot_ns || now.monotonic_ns < self.now.monotonic_ns {
            return Err(Error::Protocol);
        }
        self.now = now;
        Ok(())
    }

    pub fn owner(&self) -> Option<Binding> {
        self.core.owner()
    }
    /// Check once at the queue boundary, including the instant between
    /// preparation and a write. No generation lookup is needed when idle.
    /// A missing or replaced card revokes its pending work locally, without
    /// issuing Cancel against the new binding. A withdrawal after entering
    /// a write still requires reconciliation of that exact attempt.
    pub fn current_at(
        &mut self,
        now: Clock,
        observe: impl FnOnce(Slot) -> Option<Binding>,
    ) -> Result<Ownership> {
        self.sample(now)?;
        let Some(owner) = self.owner() else {
            return Ok(Ownership::Idle);
        };
        if observe(owner.slot) == Some(owner) {
            return Ok(Ownership::Current(owner));
        }
        let update = self.interrupt_at(owner, now)?;
        Ok(Ownership::Withdrawn { owner, update })
    }

    pub fn bound(&self, owner: Binding) -> bool {
        self.core.bound(owner)
    }
    pub fn properties(&self, slot: Slot) -> &Properties {
        self.core.properties(slot)
    }
    pub fn cursor(&self) -> Option<u32> {
        self.seen
    }
    pub fn deadline_ns(&self) -> Option<u64> {
        self.core.deadline_ns()
    }
    pub fn ussi_selected(&self) -> bool {
        self.core.ussi_selected()
    }
    pub fn active(&self) -> Option<Attempt> {
        self.active
    }
    pub fn pending(&self) -> Option<Attempt> {
        self.pending.map(|p| p.attempt)
    }
    pub fn fence(&self) -> Option<Attempt> {
        self.fence
    }
    pub fn uncertain(&self) -> Option<Uncertain> {
        self.core
            .uncertain()
            .or_else(|| self.fence.map(Attempt::identity))
    }

    /// Tagged submissions require the exact IO and pipe identities, even
    /// when a terminal cleanup shares the original MM operation serial.
    pub fn reconcile_attempt(&mut self, attempt: Attempt, outcome: Outcome) -> Result<()> {
        if self.fence != Some(attempt) {
            return Err(Error::Stale);
        }
        self.clear(attempt.identity(), outcome)
    }

    /// Manual dispatch has no IO tag here. The MM owner verifies the
    /// durable journal and all lower-layer barriers before calling this.
    pub fn reconcile(&mut self, ticket: Uncertain, outcome: Outcome) -> Result<()> {
        if self.fence.is_some_and(|a| a.io_serial.is_some()) {
            return Err(Error::Stale);
        }
        self.clear(ticket, outcome)
    }

    fn clear(&mut self, ticket: Uncertain, outcome: Outcome) -> Result<()> {
        if self.uncertain() != Some(ticket) {
            return Err(Error::Stale);
        }
        if outcome == Outcome::Unknown {
            return Err(Error::Timeout);
        }
        if self.core.uncertain().is_some() {
            self.core.reconcile(ticket, outcome)?;
        }
        self.fence = None;
        Ok(())
    }

    /// A valid SEC cut is needed only for a CS Initiate or Respond. IMS
    /// and idle Cancel must not depend on the presence of the SEC source.
    pub fn needs_boundary(&self, owner: Binding, request: &Request<'_>) -> bool {
        match request {
            Request::Cancel => false,
            Request::Initiate(_) => {
                self.owner().is_none() && !(owner.slot == Slot::One && self.ussi_selected())
            }
            Request::Respond(_) => self
                .active
                .is_some_and(|a| a.owner == owner && matches!(a.route, Route::Cs { .. })),
        }
    }

    /// MM validates the full SEC head and all other independent floors
    /// before this call. monotonic_ms is the low u32 of CLOCK_MONOTONIC ms.
    pub fn boundary(&mut self, owner: Binding, sequence: u32, monotonic_ms: u32) -> Result<()> {
        self.require(owner)?;
        self.cut = None;
        if self.fence.is_some() || self.cleanup.is_some() {
            return Err(Error::InProgress);
        }
        if self.seen.is_some_and(|n| sequence < n)
            || self.slot_floor[owner.slot as usize].is_some_and(|n| sequence < n)
        {
            return Err(Error::Stale);
        }
        self.core.boundary(owner, sequence, monotonic_ms)?;
        self.cut = Some((owner, sequence));
        self.seen = Some(sequence);
        Ok(())
    }

    /// The owner provides one fresh random token after a qualified pair.
    pub fn ussi_token(&mut self, owner: Binding, token: u64) -> Result<()> {
        self.require(owner)?;
        if self.epoch.is_none() {
            return Err(Error::WrongState);
        }
        self.core.ussi_token(owner, token)
    }

    /// Authority1 Invoke requires a real owned dialogue for Respond/Cancel.
    /// A direct MM Cancel on an idle line remains a local no-op.
    pub fn prepare_mm<'a>(
        &mut self,
        owner: Binding,
        serial: u64,
        now: Clock,
        request: Request<'a>,
        wrapped: bool,
        registered: bool,
    ) -> Result<Intent<'a>> {
        self.require(owner)?;
        if !registered
            || (wrapped && !matches!(request, Request::Initiate(_)) && !self.bound(owner))
        {
            return Err(Error::WrongState);
        }
        self.prepare_at(owner, serial, now, request)
    }

    pub fn prepare_at<'a>(
        &mut self,
        owner: Binding,
        serial: u64,
        now: Clock,
        request: Request<'a>,
    ) -> Result<Intent<'a>> {
        self.require(owner)?;
        self.sample(now)?;
        if self.pending.is_some() || self.cleanup.is_some() || self.fence.is_some() {
            return Err(Error::InProgress);
        }
        let cancel = matches!(request, Request::Cancel);
        let cut = self.cut.take().filter(|(o, _)| *o == owner).map(|(_, n)| n);
        if !cancel
            && self.needs_boundary(owner, &request)
            && cut.is_none()
            && self.owner().is_none_or(|o| o == owner)
        {
            if self.owner().is_some() && self.properties(owner.slot).state == core::Phase::Active {
                return Err(Error::InProgress);
            }
            return Err(Error::WrongState);
        }
        let intent = self.core.prepare_at(owner, serial, now, request)?;
        let route = match intent.action {
            Action::Noop => return Ok(intent),
            Action::Cs(_) => Route::Cs {
                cut: if cancel { None } else { cut },
            },
            Action::Ussi(_) => Route::Ussi {
                epoch: self.epoch.ok_or(Error::WrongState)?,
            },
        };
        let attempt = Attempt {
            owner,
            serial,
            route,
            io_serial: None,
            pipe_serial: None,
        };
        self.pending = Some(Pending {
            key: ActionKey::of(&intent.action),
            attempt,
            deadline_ns: intent.deadline_ns,
            issued: false,
            cancel,
        });
        Ok(intent)
    }

    /// Compatibility with the existing MM engine. Use submit_at for
    /// journal-bound attempt correlation and automatic receipt validation.
    pub fn check_dispatch(&mut self, owner: Binding, serial: u64, now_ns: u64) -> Result<()> {
        self.require(owner)?;
        let pending = self
            .pending
            .as_mut()
            .filter(|p| p.attempt.matches(owner, serial))
            .ok_or(Error::Stale)?;
        if now_ns < self.now.boot_ns {
            return Err(Error::Protocol);
        }
        if matches!(pending.attempt.route, Route::Cs { cut: Some(cut) } if self.seen != Some(cut)) {
            return Err(Error::Stale);
        }
        if let Route::Ussi { epoch } = pending.attempt.route {
            if Some(epoch) != self.epoch {
                return Err(Error::Stale);
            }
        }
        self.core.check_dispatch(owner, serial, now_ns)?;
        self.now.boot_ns = now_ns;
        pending.issued = true;
        Ok(())
    }

    /// Correlation is checked before observing a worker notice or a tagged
    /// n084 receipt. Raw Dispatch here uses the original MM operation serial.
    pub fn observe_at(&mut self, owner: Binding, now: Clock, event: Event<'_>) -> Result<Update> {
        // Tagged transports enter through receipt_at and ims_notice_at.
        match &event {
            Event::Dispatch { .. } if self.pending().is_some_and(|a| a.io_serial.is_some()) => {
                return Err(Error::Stale)
            }
            Event::Ussi(_) if self.active.is_some_and(|a| a.io_serial.is_some()) => {
                return Err(Error::Stale)
            }
            _ => (),
        }
        self.apply(owner, now, event)
    }

    pub(crate) fn apply(&mut self, owner: Binding, now: Clock, event: Event<'_>) -> Result<Update> {
        self.require(owner)?;
        self.sample(now)?;
        let prior = self.active;
        let mut submitted = None;
        let mut sequence = None;
        let mut reset = false;
        match &event {
            Event::Dispatch { serial, outcome } => {
                let p = self
                    .pending
                    .filter(|p| p.attempt.matches(owner, *serial))
                    .ok_or(Error::Stale)?;
                submitted = Some((p, *outcome));
            }
            Event::Sec { sequence: n, .. } => {
                if *n == u32::MAX
                    || self.seen.is_none_or(|seen| *n <= seen)
                    || self.slot_floor[owner.slot as usize].is_some_and(|floor| *n <= floor)
                {
                    return Err(Error::Stale);
                }
                sequence = Some(*n);
            }
            Event::Ussi(event) => {
                if self.epoch.is_none() {
                    return Err(Error::Stale);
                }
                if !matches!(event, UssiEvent::Ready { .. })
                    && !self.active.is_some_and(|a| {
                        a.owner == owner
                            && matches!(a.route, Route::Ussi{epoch} if Some(epoch)==self.epoch)
                    })
                {
                    return Err(Error::Stale);
                }
            }
            Event::RegistrationEnded => reset = true,
            Event::Tick => (),
        }
        let result = self.core.observe_at(owner, now, event);
        if let Some(n) = sequence.filter(|n| self.core.cursor() == Some(*n)) {
            self.seen = Some(n);
            self.cut = None;
        }
        let mut update = result?;
        // A prepared Cancel and an accepted request have separate callers.
        // RegistrationEnded rejects the unsent Cancel locally. The original
        // waiter lost its registration, even when both close in this turn.
        // An issued write still has an unknown outcome and keeps its fence.
        if reset
            && self.pending.is_some_and(|p| {
                p.cancel
                    && !p.issued
                    && p.attempt.owner == owner
                    && matches!(p.attempt.route, Route::Ussi { epoch } if Some(epoch) == self.epoch)
            })
        {
            if let Some(waiter) = update.completed.as_mut().filter(|c| {
                prior.is_some_and(|a| a.matches(c.owner, c.serial) && a.owner == owner)
                    && c.result == Err(Failure::ControlUnavailable)
            }) {
                waiter.result = Err(Failure::Ims(Reason::Lost));
            }
        }
        if let Some((p, outcome)) = submitted {
            self.pending = None;
            if outcome == Outcome::Confirmed && !p.cancel && self.core.bound(owner) {
                self.active = Some(p.attempt);
                self.dialog = p.key.dialog();
            }
            if self.core.uncertain().is_some() {
                self.fence = Some(p.attempt);
            }
        } else if let Some(p) = self.pending.filter(|p| p.attempt.owner == owner) {
            if self.core.uncertain().is_some()
                || update.completed.is_some()
                || update.cancel_reply.is_some()
            {
                self.pending = None;
                if self.core.uncertain().is_some() {
                    self.fence = Some(p.attempt);
                }
            }
        }
        if update.cleanup.is_some() {
            self.cleanup = prior;
        }
        if self.active.is_some_and(|a| !self.core.bound(a.owner)) {
            self.active = None;
        }
        if reset {
            self.epoch = None;
            self.pipe_floor = 0;
            self.cleanup = None;
        }
        if self.active.is_none() && self.cleanup.is_none() {
            self.dialog = None;
        }
        Ok(update)
    }

    pub fn interrupt_at(&mut self, owner: Binding, now: Clock) -> Result<Update> {
        self.require(owner)?;
        self.sample(now)?;
        let update = self.core.interrupt_at(owner, now)?;
        if let Some(p) = self.pending.filter(|p| p.attempt.owner == owner) {
            if p.issued {
                self.fence = Some(p.attempt);
            }
            self.pending = None;
        }
        if self.active.is_some_and(|a| a.owner == owner) {
            self.active = None;
        }
        if self.cleanup.is_some_and(|a| a.owner == owner) {
            self.cleanup = None;
        }
        if self.cut.is_some_and(|(o, _)| o == owner) {
            self.cut = None;
        }
        self.bindings[owner.slot as usize] = None;
        if owner.slot == Slot::One {
            self.epoch = None;
            self.pipe_floor = 0;
            self.dialog = None;
            self.previous_epoch = 0;
        }
        Ok(update)
    }

    pub fn interrupt(&mut self, owner: Binding) -> Result<Update> {
        self.interrupt_at(owner, self.now)
    }
}
