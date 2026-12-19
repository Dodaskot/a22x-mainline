//! Shared profile state for one MM owner. Profile-home and mm-sim-state own
//! identity acquisition, including the ring and durable attempt receipts.
use crate::{
    secondary::{AutomaticSecond, Line, Poll},
    Binding, Clocks, Error, Home, Idle, Legacy, Service, Slot, Snapshot, Update,
};
pub use a22x_profile_auto::Status;
use a22x_profile_service as second;

#[cfg(test)]
mod tests;

/// Projection of the current identity controller. Unknown delivery must
/// remain Uncertain until its independent receipt has been reconciled.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Lookup {
    Idle,
    Inspecting,
    Reading,
    Resolved(Option<Home>),
    Held,
    Uncertain,
}

#[derive(Clone, Copy)]
pub struct Primary {
    pub owner: Binding,
    pub run_ns: u64,
    pub card_event: u32,
    pub status: Status,
    pub unlocked: bool,
    pub exposed: bool,
    pub packet_registered: bool,
    pub ussd_waiting: bool,
    pub radio_on: bool,
    pub lookup: Lookup,
    pub session: bool,
    pub idle: Idle,
    pub legacy: Option<Legacy>,
}

impl Primary {
    pub fn snapshot(self) -> Snapshot {
        let home = match self.lookup {
            Lookup::Resolved(home) => home,
            _ => None,
        };
        Snapshot {
            run_ns: self.run_ns,
            card_event: self.card_event,
            ready: self.status == Status::Ready && self.unlocked && self.exposed,
            received: matches!(self.lookup, Lookup::Resolved(_)),
            home,
            session: self.session,
            idle: self.idle,
            legacy: self.legacy,
        }
    }
}

/// A request to advance the existing identity controller. These values
/// have no transport permissions. Drain may run during a pending USSD.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Query {
    Start,
    Continue,
    Drain,
}

#[must_use]
#[derive(Default)]
pub struct PrimaryUpdate {
    pub profile: Update,
    pub query: Option<Query>,
    pub home: second::HomeChange,
    pub retired: Option<Binding>,
    pub clear_initial: bool,
    pub forget_network: bool,
    pub reset_services: bool,
    pub clear_alerts: bool,
    pub request_reselection: bool,
}

/// Ordered local intents for the existing MM, radio, messaging and
/// identity owners. Complete withdrawal before the next profile ticket.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Change {
    ClearInitial,
    ResetServices,
    ForgetNetwork,
    RequestReselection,
    Home(second::HomeChange),
    ClearAlerts,
    Query(Query),
}
impl PrimaryUpdate {
    pub fn changes(&self) -> impl Iterator<Item = Change> {
        [
            self.clear_initial.then_some(Change::ClearInitial),
            self.reset_services.then_some(Change::ResetServices),
            self.forget_network.then_some(Change::ForgetNetwork),
            self.request_reselection
                .then_some(Change::RequestReselection),
            (self.home != second::HomeChange::None).then_some(Change::Home(self.home)),
            self.clear_alerts.then_some(Change::ClearAlerts),
            self.query.map(Change::Query),
        ]
        .into_iter()
        .flatten()
    }
}

/// The MM owner performs a real line poll through the callback. A missing
/// result represents a failed line observation and withdraws the binding.
#[must_use]
#[derive(Default)]
pub struct SecondaryUpdate {
    pub plan: crate::secondary::Plan,
    pub after: crate::secondary::After,
    pub profile: second::Update,
}

/// Source of the cross-SIM guards. An absent SIM1 is an explicit observation,
/// distinct from an unknown SIM1 state at startup.
#[derive(Default)]
pub struct PrimaryState {
    last: Option<Primary>,
    missing: bool,
    retired: bool,
    query_requested: bool,
    clocks: Clocks,
}

impl PrimaryState {
    fn validate(&self, now: Clocks, frame: Primary) -> Result<(), Error> {
        if frame.owner.slot != Slot::One
            || matches!(frame.owner.generation, 0 | u64::MAX)
            || matches!(frame.run_ns, 0 | u64::MAX)
            || matches!(frame.card_event, 0 | u32::MAX)
            || frame.run_ns > now.monotonic_ns
            || now.monotonic_ns > now.boottime_ns
            || now.boottime_ns < self.clocks.boottime_ns
            || now.monotonic_ns < self.clocks.monotonic_ns
        {
            return Err(Error::Stale);
        }
        if let Some(old) = self.last {
            if old.run_ns != frame.run_ns
                || frame.owner.generation < old.owner.generation
                || frame.card_event < old.card_event
                || (old.owner == frame.owner
                    && (old.card_event != frame.card_event || old.status != frame.status))
                || (self.retired && old.owner == frame.owner)
                || (old.owner != frame.owner
                    && old.card_event == frame.card_event
                    && (!self.retired || old.status != frame.status))
            {
                return Err(Error::Stale);
            }
            if old.owner == frame.owner
                && matches!(old.lookup, Lookup::Resolved(_))
                && old.lookup != frame.lookup
            {
                return Err(Error::Stale);
            }
        }
        Ok(())
    }

    /// Consume explicit owner withdrawal even if the driver has not emitted
    /// another card event. Only a strictly newer binding can re-expose it.
    pub fn interrupt(
        &mut self,
        primary: &mut Service,
        binding: Binding,
    ) -> Result<PrimaryUpdate, Error> {
        let p = self
            .last
            .filter(|p| p.owner == binding && !self.retired)
            .ok_or(Error::Stale)?;
        let profile = primary.interrupt(binding)?;
        self.retired = true;
        self.query_requested = false;
        Ok(PrimaryUpdate {
            profile,
            retired: Some(binding),
            home: if p.snapshot().ready && p.snapshot().home.is_some() {
                second::HomeChange::Clear
            } else {
                second::HomeChange::None
            },
            clear_initial: true,
            reset_services: true,
            forget_network: true,
            clear_alerts: true,
            ..Default::default()
        })
    }

    /// Handle the profile part of Modemd.sim_identity. A view includes the
    /// identity result and witness from one controller, never a serving PLMN.
    pub fn sim_identity(
        &mut self,
        primary: &mut Service,
        secondary: &second::Service,
        now: Clocks,
        frame: Primary,
    ) -> Result<PrimaryUpdate, Error> {
        self.validate(now, frame)?;
        let mut out = PrimaryUpdate::default();
        let prior = self.last.filter(|_| !self.retired);
        let switched = prior.is_some_and(|p| p.owner != frame.owner);
        // A READY token can outlive the export or unlocking evidence. Retire
        // its published identity once, even without a new card event.
        let s = frame.snapshot();
        let lost = prior.is_some_and(|p| p.snapshot().ready) && (switched || !s.ready);
        let absent = matches!(frame.status, Status::Absent | Status::Error);
        let inserted = matches!(
            frame.status,
            Status::Ready | Status::Pin | Status::Puk | Status::Locked | Status::Blocked
        );
        let was_missing = self.missing;
        let changed = primary.bind(frame.owner, frame.run_ns, frame.card_event)?;
        if switched {
            out.retired = prior.map(|p| p.owner);
        }
        if lost && prior.is_some_and(|p| p.snapshot().home.is_some()) {
            out.home = second::HomeChange::Clear;
        }
        out.clear_initial = frame.status != Status::Ready || switched || lost;
        out.forget_network = absent || lost;
        out.reset_services = lost;
        out.clear_alerts = absent || lost;
        out.request_reselection = was_missing && inserted && frame.radio_on;
        if inserted || absent {
            self.missing = absent
        }
        self.clocks = now;
        self.retired = false;
        self.last = Some(frame);
        if s.ready
            && s.received
            && (switched || prior.is_none_or(|p| !p.snapshot().ready || p.lookup != frame.lookup))
        {
            if let Some(home) = s.home {
                out.home = second::HomeChange::Publish(home)
            }
        }
        if s.ready
            && frame.radio_on
            && frame.packet_registered
            && !out.request_reselection
            && !secondary.reading_home()
            && !primary.uncertain()
        {
            out.query = match frame.lookup {
                Lookup::Reading => Some(Query::Drain),
                Lookup::Idle if !frame.ussd_waiting => Some(Query::Start),
                Lookup::Inspecting if !frame.ussd_waiting => Some(Query::Continue),
                _ => None,
            };
        }
        self.query_requested = out.query.is_some();
        let busy =
            secondary.pending().is_some_and(|t| t.effect().mutating()) || secondary.reading_home();
        if !busy || !s.ready || !s.received {
            out.profile = primary.observe(frame.owner, now, s)?;
        }
        out.profile.cancel = out.profile.cancel.or(changed.cancel);
        Ok(out)
    }

    /// Project the independently verified primary owner gates. Never infer
    /// an allowed LTE mode from the current RAT. Keep a negative external
    /// guard negative even if this controller is idle.
    pub fn project(&self, primary: &Service, mut s: second::Snapshot) -> second::Snapshot {
        let e = &mut s.evidence;
        let current = self.last.filter(|p| {
            !self.retired
                && p.run_ns == s.current.key().run_ns
                && primary.binding() == Some(p.owner)
                && (p.status != Status::Ready || p.snapshot().ready)
        });
        let query_idle = current.is_some_and(|p| {
            !matches!(
                p.lookup,
                Lookup::Inspecting | Lookup::Reading | Lookup::Uncertain
            )
        });
        let initial_idle = !primary.initial_pending()
            && !primary.uncertain()
            && primary
                .pending()
                .is_none_or(|t| t.effect() == crate::Effect::Build);
        e.primary_query_done &= query_idle && !self.query_requested;
        e.idle &= !primary.uncertain()
            && primary
                .pending()
                .is_none_or(|t| t.effect() == crate::Effect::Build);
        e.legacy.no_initial_pending &= initial_idle;
        if let Some(p) = current {
            e.legacy.allowed_modes &= p.idle.allowed_modes;
            e.legacy.ims_unregistered &= p.idle.ims_unregistered;
        } else {
            e.legacy.allowed_modes = 0;
            e.legacy.ims_unregistered = false;
        }
        s
    }
}

/// Schedule the complete secondary line transition, then pass the qualified
/// observation to the one existing secondary profile machine.
#[derive(Default)]
pub struct SecondaryState {
    automatic: AutomaticSecond,
    line: Option<Line>,
    owner: Option<Binding>,
    settings: Option<second::Observation>,
}

/// Notification from the existing read-only settings exchange. No phase
/// grants a control operation or carries a new SIM or radio observation.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Settings {
    Started,
    Complete,
    Failed,
    /// Nothing was learned and nothing was sent: the same line may be read
    /// again by a new contact.
    Postponed,
}

impl SecondaryState {
    pub fn deadline_ns(&self) -> Option<u64> {
        self.automatic.deadline_ns()
    }
    pub fn line(&self) -> Option<Line> {
        self.line
    }

    /// Only the current owner may see a selected, polled line. Its objects
    /// can outlive a closed settings query. No previous generation's line
    /// can be used while a new sample is deferred.
    pub fn objects(&self, service: &second::Service) -> Option<Line> {
        let line = self.line?;
        (self.owner.is_some()
            && self.owner == service.binding()
            && !self.automatic.resampling()
            && line.last.is_some())
        .then_some(line)
    }

    /// Mirror the actual contact held by the asynchronous settings reader
    /// into the selected line. Never copy a callback's whole Line back over
    /// the current one. A late or duplicated completion has no effect.
    pub fn settings(
        &mut self,
        service: &second::Service,
        binding: Binding,
        current: second::Observation,
        phase: Settings,
    ) -> Result<(), Error> {
        let mut line = self.objects(service).ok_or(Error::Stale)?;
        if self.owner != Some(binding)
            || line.selection != current.key()
            || line.last != Some(current)
            || line.closed
            || line.spent
            || current.sample().status() != Status::Ready
        {
            return Err(Error::Stale);
        }
        match phase {
            Settings::Started => {
                if self.settings.is_some() || line.contact || line.dormant.is_some() {
                    return Err(Error::Stale);
                }
                self.settings = Some(current);
                line.contact = true;
            }
            Settings::Complete | Settings::Failed | Settings::Postponed => {
                if self.settings != Some(current) || !line.contact {
                    return Err(Error::Stale);
                }
                self.settings = None;
                if phase == Settings::Failed {
                    line.closed = true;
                    line.dormant = None;
                }
                if phase == Settings::Postponed {
                    line.contact = false;
                    line.dormant = None;
                }
            }
        }
        self.line = Some(line);
        Ok(())
    }

    fn withdraw(&mut self) {
        self.line = None;
        self.owner = None;
        self.settings = None;
    }

    fn select_owner(&mut self, service: &second::Service, binding: Binding) -> Result<(), Error> {
        if service.binding() != Some(binding) {
            return Err(Error::Stale);
        }
        if self.owner.is_some_and(|owner| owner != binding) {
            self.withdraw();
            let _ = self.automatic.interrupt();
        }
        self.owner = Some(binding);
        Ok(())
    }

    pub fn detach(
        &mut self,
        service: &mut second::Service,
        binding: Binding,
    ) -> Result<second::Update, Error> {
        if service.binding() != Some(binding) {
            return Err(Error::Stale);
        }
        // Drop the contact even if teardown later reports an error. Keep
        // the automatic fence and the service's uncertain-delivery barrier.
        self.withdraw();
        let _ = self.automatic.interrupt();
        service.interrupt(binding)
    }

    /// MM already obtained the independent, stable observation. A missing
    /// sample withdraws the line. Only explicit producer EAGAIN uses deferred.
    pub fn poll(
        &mut self,
        service: &mut second::Service,
        binding: Binding,
        now: Clocks,
        sample: Option<second::Snapshot>,
    ) -> Result<SecondaryUpdate, Error> {
        let Some(sample) = sample.filter(|s| {
            let e = s.evidence;
            e.current_line
                && e.observed_generation
                    .is_some_and(|generation| generation != 0)
                && e.observed_generation == e.line_generation
        }) else {
            let mut out = SecondaryUpdate::default();
            out.plan.detach = true;
            out.profile = self.detach(service, binding)?;
            return Ok(out);
        };
        self.advance(service, binding, now, sample, |_, mut line| {
            line.last = Some(sample.current);
            Some((line, sample))
        })
    }

    /// One delayed producer recheck for EAGAIN. Use deadline_ns for the
    /// next passive snapshot. A second failure closes the existing line.
    pub fn deferred(
        &mut self,
        service: &mut second::Service,
        binding: Binding,
        now: Clocks,
    ) -> Result<SecondaryUpdate, Error> {
        self.select_owner(service, binding)?;
        let plan = self.automatic.deferred(now);
        let mut out = SecondaryUpdate {
            plan,
            ..Default::default()
        };
        if plan.detach {
            out.profile = self.detach(service, binding)?;
        }
        Ok(out)
    }

    pub fn advance(
        &mut self,
        service: &mut second::Service,
        binding: Binding,
        now: Clocks,
        s: second::Snapshot,
        poll: impl FnOnce(Poll, Line) -> Option<(Line, second::Snapshot)>,
    ) -> Result<SecondaryUpdate, Error> {
        self.select_owner(service, binding)?;
        let plan = self.automatic.advance(now, s, self.line);
        let mut out = SecondaryUpdate {
            plan,
            ..Default::default()
        };
        if plan.detach {
            // advance has already withdrawn the old selection. Preserve the
            // quiet interval it may have started for a newly observed card.
            self.withdraw();
            out.profile = service.interrupt(binding)?;
            return Ok(out);
        }
        if plan.interrupt_registration {
            service.interrupt_registration(binding)?
        }
        if let Some(selection) = plan.create {
            self.line = Some(Line {
                selection,
                last: None,
                spent: false,
                closed: plan.closed,
                contact: false,
                dormant: None,
            });
        }
        if plan.poll == Poll::Wait {
            return Ok(out);
        }
        if self.settings.is_some_and(|active| active != s.current) {
            // A newer event cannot inherit the pending settings exchange.
            self.settings = None;
            if let Some(line) = &mut self.line {
                line.closed = true;
                line.dormant = None;
            }
        }
        let before = self.line.ok_or(Error::Stale)?;
        let Some((mut line, mut after)) = poll(plan.poll, before) else {
            out.after.detach = true;
            out.profile = self.detach(service, binding)?;
            return Ok(out);
        };
        // A newly selected line has no prior service observation to compare
        // against. Require the generation to survive that first poll too.
        if before.closed && !line.closed
            || before.spent && !line.spent
            || before.contact && !line.contact
            || after.evidence.observed_generation != s.evidence.observed_generation
            || after.evidence.line_generation.is_some()
                && after.evidence.observed_generation != after.evidence.line_generation
        {
            out.after.detach = true;
            out.profile = self.detach(service, binding)?;
            return Ok(out);
        }
        // A callback cannot erase the shared owner's pre-poll blockers.
        after.evidence.primary_query_done &= s.evidence.primary_query_done;
        after.evidence.idle &= s.evidence.idle;
        after.evidence.query_idle &= s.evidence.query_idle && self.settings.is_none();
        after.evidence.mms_idle &= s.evidence.mms_idle;
        after.evidence.legacy.no_initial_pending &= s.evidence.legacy.no_initial_pending;
        after.evidence.legacy.ims_unregistered &= s.evidence.legacy.ims_unregistered;
        after.evidence.legacy.allowed_modes &= s.evidence.legacy.allowed_modes;
        out.after = self.automatic.finish(now, after, line);
        if out.after.detach {
            out.profile = self.detach(service, binding)?;
            return Ok(out);
        }
        if out.after.clear_dormant {
            line.dormant = None
        }
        self.line = Some(line);
        if let Some(snapshot) = out.after.track {
            out.profile = match service.observe(binding, now, snapshot) {
                Ok(update) => update,
                Err(Error::Stale | Error::Protocol) if service.binding() == Some(binding) => {
                    self.detach(service, binding)?
                }
                Err(error) => {
                    self.withdraw();
                    let _ = self.automatic.interrupt();
                    return Err(error);
                }
            };
            // A fresh line generation can retire the binding inside observe.
            // Retire that line and its dormant request in the same step.
            if service.binding() != Some(binding) {
                self.withdraw();
                let _ = self.automatic.interrupt();
                out.after = crate::secondary::After {
                    detach: true,
                    ..Default::default()
                };
            }
        }
        Ok(out)
    }
}

/// Extra blockers for AutomaticSecond.idle. The general call, IMS, USSD and
/// message gates come from the same observation as the primary profile.
#[derive(Clone, Copy, Default)]
pub struct Activity {
    pub no_pending_ims_end: bool,
    pub cs_open: bool,
    pub no_ussi_probe: bool,
    pub no_cs_query: bool,
    pub no_cs_action: bool,
    pub no_cb_pending: bool,
}

impl Activity {
    pub fn idle(self, shared: Idle) -> bool {
        shared.owns_bus_name
            && shared.no_call
            && shared.ims_voice_free
            && shared.ims_not_stopping
            && self.no_pending_ims_end
            && shared.voice_idle
            && shared.outbox_empty
            && shared.mms_idle
            && self.cs_open
            && shared.no_ussd
            && shared.no_ussi
            && self.no_ussi_probe
            && self.no_cs_query
            && self.no_cs_action
            && self.no_cb_pending
            && shared.ussd_state == 1
    }
}
