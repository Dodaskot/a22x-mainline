//! Single USSI consumer. The public MM serial, durable transport marker
//! and private worker pipe key are distinct. Receive only the current
//! worker's events and never resubmit a command via another route.
use super::{
    clocks, ims_adapter, ims_pump, ussd, Admission, Backend, Binding, Error, Result, Work,
};
use a22x_ims_runtime as rt;
use a22x_telephony::backend::{CallState, State as Object};
use rt::{EventKind, NoticeKind, Slot};
use ussd::{Clock, Request, UssiCommand, UssiEvent};

#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
#[path = "ims_ussd_poll.rs"]
mod poll;
#[cfg(all(feature = "service", not(feature = "guest")))]
pub(crate) use poll::Observation;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Link {
    owner: Binding,
    worker: u64,
    epoch: u64,
}

impl Link {
    fn new(owner: Binding, worker: u64, epoch: Option<u64>) -> Result<Self> {
        if owner.slot != Slot::One || owner.generation == 0 || worker == 0 {
            return Err(Error::Stale);
        }
        Ok(Self {
            owner,
            worker,
            epoch: epoch.filter(|n| *n != 0).ok_or(Error::Stale)?,
        })
    }

    fn live(controller: &ims_adapter::Controller, owner: Binding) -> Result<Self> {
        if controller.binding(owner.slot) != Some(owner) {
            return Err(Error::Stale);
        }
        Self::new(
            owner,
            controller.worker_epoch(owner).ok_or(Error::Stale)?,
            controller.registration_epoch(owner),
        )
    }

    fn current(self, b: &Backend) -> Result<()> {
        let line = b.line(self.owner.slot);
        if line.owner != self.owner || !line.state.unlocked() {
            return Err(Error::Stale);
        }
        Ok(())
    }
}

/// One external policy sample. An absent sample or unknown act never
/// authorizes a fresh Start or Reply. Both times are CLOCK_BOOTTIME.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Requirements {
    pub(crate) owner: Binding,
    pub(crate) worker_epoch: u64,
    pub(crate) registration_epoch: u64,
    pub(crate) observed_ns: u64,
    pub(crate) valid_until_ns: u64,
    pub(crate) enabled: bool,
    pub(crate) stopping: bool,
    pub(crate) pending_end: bool,
    pub(crate) connected: bool,
    pub(crate) switching: bool,
    pub(crate) act: Option<u32>,
}

impl Requirements {
    fn checked(self, b: &Backend, link: Link, now: Clock, busy: bool) -> Result<ussd::Policy> {
        link.current(b)?;
        if self.owner != link.owner
            || self.worker_epoch != link.worker
            || self.registration_epoch != link.epoch
            || self.observed_ns > now.boot_ns
            || self.valid_until_ns <= now.boot_ns
        {
            return Err(Error::Stale);
        }
        if !self.enabled || self.stopping || self.pending_end || self.act.is_none() {
            return Err(Error::WrongState);
        }
        let in_call = busy || b.objects().any(|o|
            matches!(o.state,Object::Call(state,_) if !matches!(state,CallState::Draft|CallState::Ended)));
        Ok(ussd::Policy {
            present: true,
            enabled: self.enabled,
            stopping: self.stopping,
            pending_end: self.pending_end,
            in_call,
            connected: self.connected,
            switching: self.switching,
            act: self.act,
        })
    }
}

/// The MM request is complete at the confirmed Cancel write. Its worker
/// can still return a terminal line, including a result already queued
/// under the original operation before the Cancel reached the worker.
#[derive(Clone, Copy)]
struct Cancelled {
    link: Link,
    token: u64,
    original: u64,
    submission: u64,
}

/// The scheduler may see Ready before the public registration and a timer
/// may expire outside a turn with a current Backend. Stage each once.
#[derive(Default)]
pub(super) struct Gate {
    /// Single deterministic entropy sample for the isolated D18 replay.
    #[cfg(test)]
    pub(super) test_token: Option<u64>,
    sample: Option<Requirements>,
    latest: Option<(Link, u64)>,
    link: Option<Link>,
    ready: Option<(Link, u64, ussd::Mode)>,
    accepted: Option<(Link, ussd::Mode)>,
    retired: Option<Link>,
    // Stop can precede publication of the first epoch. Neither that
    // publication nor a queued Ready may reopen the draining worker.
    stopped: Option<(Binding, u64)>,
    cleanup: Option<(Link, u64, ussd::Cleanup)>,
    cancelled: Option<Cancelled>,
}

impl Gate {
    /// Retire the public SIM binding and any privately staged registration
    /// belonging to it. Do not send a deferred Cancel on another generation.
    pub(super) fn withdraw_owner(&mut self, owner: Binding) {
        if owner.slot != Slot::One {
            return;
        }
        let links = [
            self.link,
            self.ready.map(|(l, _, _)| l),
            self.accepted.map(|(l, _)| l),
            self.latest.map(|(l, _)| l),
            self.cleanup.as_ref().map(|(l, _, _)| *l),
            self.cancelled.map(|c| c.link),
        ];
        for link in links.into_iter().flatten().filter(|l| l.owner == owner) {
            self.retire(link);
        }
    }

    fn usable(&self, link: Link, current: ussd::Registration) -> bool {
        current.owner == link.owner
            && current.epoch == link.epoch
            && self.link == Some(link)
            && !self.is_retired(link)
            && self
                .accepted
                .is_some_and(|(live, mode)| live == link && current.availability.usable(mode))
    }

    fn is_retired(&self, link: Link) -> bool {
        self.stopped == Some((link.owner, link.worker))
            || self
                .retired
                .is_some_and(|old| old.owner == link.owner && link.epoch <= old.epoch)
    }

    /// Keep a private notice belonging to a newer registration if the
    /// previous public registration is retired in this same worker turn.
    fn retire(&mut self, link: Link) {
        if !self.is_retired(link) {
            self.retired = Some(link);
        }
        if self.link == Some(link) {
            self.link = None;
        }
        if self.ready.is_some_and(|(l, _, _)| l == link) {
            self.ready = None;
        }
        if self.accepted.is_some_and(|(l, _)| l == link) {
            self.accepted = None;
        }
        if self.cleanup.as_ref().is_some_and(|(l, _, _)| *l == link) {
            self.cleanup = None;
        }
        if self.cancelled.is_some_and(|c| c.link == link) {
            self.cancelled = None;
        }
        if self.latest.is_some_and(|(l, _)| l == link) {
            self.latest = None;
        }
        if self.sample.is_some_and(|s| {
            s.owner == link.owner
                && s.worker_epoch == link.worker
                && s.registration_epoch == link.epoch
        }) {
            self.sample = None;
        }
    }

    fn prune(&mut self, current: Option<Link>) {
        if self.ready.is_some_and(|(old, _, _)| Some(old) != current) {
            self.ready = None;
        }
        if self.accepted.is_some_and(|(old, _)| Some(old) != current) {
            self.accepted = None;
        }
        if self.latest.is_some_and(|(old, _)| Some(old) != current) {
            self.latest = None;
            self.sample = None;
        }
    }

    /// The line whose registration serves or served a dialogue.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn line(&self) -> Option<a22x_telephony::subscription::Slot> {
        self.latest.map(|(link, _)| link.owner.slot)
    }

    #[cfg(not(feature = "guest"))]
    pub(super) fn profile_idle(&self, controller: &ims_adapter::Controller) -> bool {
        if self.ready.is_some() || self.cleanup.is_some() {
            return false;
        }
        // A sample is only a veto for its own currently running epoch.
        // A withdrawn registration cannot keep a replacement SIM busy.
        let Some((link, _)) = self.latest else {
            return true;
        };
        if Link::live(controller, link.owner).ok() != Some(link)
            || !controller.readiness(link.owner).worker
        {
            return true;
        }
        self.sample
            .is_some_and(|s| !s.stopping && !s.pending_end && !s.switching)
    }

    /// An incomplete external sample withdraws permission immediately.
    /// Its absence alone is not a USSI request. Only an unexpired inert
    /// mode wait may bridge the next observation of the same registration.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn mode_sample_gap(
        &self,
        controller: &ims_adapter::Controller,
        b: &Backend,
    ) -> bool {
        let Some((link, _)) = self.latest else {
            return false;
        };
        let state = controller.readiness(link.owner);
        state.worker
            && state.registered
            && link.current(b).is_ok()
            && self.gap_for(Link::live(controller, link.owner).ok())
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn gap_for(&self, live: Option<Link>) -> bool {
        let Some((link, _)) = self.latest else {
            return false;
        };
        self.sample.is_none()
            && self.ready.is_none()
            && self.cancelled.is_none()
            && self.cleanup.is_none()
            && live == Some(link)
            && !self.is_retired(link)
            && self.link.is_none_or(|bound| bound == link)
            && self.accepted.is_none_or(|(bound, _)| bound == link)
    }

    #[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
    fn capture(&mut self, sample: Requirements, b: &Backend, link: Link, now: Clock) -> Result<()> {
        if sample.owner != link.owner
            || sample.worker_epoch != link.worker
            || sample.registration_epoch != link.epoch
        {
            return Err(Error::Stale);
        }
        // Remember even a revocation. A delayed observation cannot bring
        // back the eligibility it revoked. A future clock cannot raise
        // this floor past the time of this turn.
        if let Some((old, stamp)) = self.latest {
            if old == link {
                if sample.observed_ns < stamp {
                    return Err(Error::Stale);
                }
                if sample.observed_ns == stamp && self.sample != Some(sample) {
                    self.sample = None;
                    return Err(Error::Stale);
                }
            }
        }
        self.latest = Some((link, sample.observed_ns.min(now.boot_ns)));
        self.sample = None;
        sample.checked(b, link, now, false)?;
        self.sample = Some(sample);
        Ok(())
    }

    fn policy(&self, b: &Backend, link: Link, now: Clock, busy: bool) -> Result<ussd::Policy> {
        self.sample
            .ok_or(Error::WrongState)?
            .checked(b, link, now, busy)
    }

    fn stage(&mut self, link: Link, event: &ims_adapter::Event) -> Result<()> {
        let NoticeKind::Ussi(UssiEvent::Ready { cookie, mode }) = &event.notice.kind else {
            return Err(Error::Protocol);
        };
        if event.route != ims_adapter::Route::Ussi
            || current_event(event)? != link
            || event.notice.serial.is_some()
        {
            return Err(Error::Protocol);
        }
        if self.is_retired(link) || self.ready.is_some_and(|(old, _, _)| old == link) {
            return Err(Error::Stale);
        }
        self.ready = Some((link, *cookie, *mode));
        Ok(())
    }

    fn late_after_timeout_or_cancel(
        &mut self,
        service: &mut ussd::State,
        link: Link,
        serial: Option<u64>,
        event: &UssiEvent,
    ) -> Result<bool> {
        let (token, terminal) = match event {
            UssiEvent::Error { token, .. } | UssiEvent::Result { token, .. } => (*token, true),
            UssiEvent::Need { token, .. } | UssiEvent::Invalid { token } => (*token, false),
            UssiEvent::Ready { .. } => return Ok(false),
        };
        if self.cancelled.is_some_and(|c| {
            c.link == link
                && c.token == token
                && (serial == Some(c.submission) || serial == Some(c.original))
        }) {
            return Ok(true);
        }
        // A worker notice can cross the MM timer between queuing the
        // cleanup and flushing it. Need and Invalid can still leave the
        // worker waiting. Only a terminal result makes cleanup redundant.
        let Some((old, _, pending)) = &self.cleanup else {
            return Ok(false);
        };
        let UssiCommand::Cancel {
            token: expected, ..
        } = pending.command
        else {
            return Err(Error::Protocol);
        };
        if *old != link
            || pending.owner != link.owner
            || serial != Some(pending.serial)
            || expected != token
        {
            return Ok(false);
        }
        if terminal {
            service.discard_cleanup(link.owner, pending.serial)?;
            self.cleanup = None;
        }
        Ok(true)
    }
}

fn current_event(event: &ims_adapter::Event) -> Result<Link> {
    if event.notice.operation.is_some() {
        return Err(Error::Protocol);
    }
    Link::new(
        event.notice.binding,
        event.worker_epoch,
        event.registration_epoch,
    )
}

// This owner borrows the shared event. Copy only bounded USSI text into
// the service that takes ownership. Withdrawal has no subscriber text.
fn delivered(event: &UssiEvent) -> UssiEvent {
    match event {
        UssiEvent::Ready { cookie, mode } => UssiEvent::Ready {
            cookie: *cookie,
            mode: *mode,
        },
        UssiEvent::Need { token, text } | UssiEvent::Result { token, text }
            if text.len() > 2049 =>
        {
            UssiEvent::Invalid { token: *token }
        }
        UssiEvent::Need { token, text } => UssiEvent::Need {
            token: *token,
            text: text.clone(),
        },
        UssiEvent::Result { token, text } => UssiEvent::Result {
            token: *token,
            text: text.clone(),
        },
        UssiEvent::Invalid { token } => UssiEvent::Invalid { token: *token },
        UssiEvent::Error { token, reason } => UssiEvent::Error {
            token: *token,
            reason: *reason,
        },
    }
}

fn consume(
    service: &mut ussd::State,
    gate: &mut Gate,
    link: Link,
    event: &ims_adapter::Event,
    now: Clock,
) -> Result<ussd::Update> {
    if gate.link != Some(link)
        || current_event(event)? != link
        || service.ims_epoch() != Some(link.epoch)
        || service.binding(link.owner.slot) != Some(link.owner)
    {
        return Err(Error::Stale);
    }
    let (serial, kind) = match (event.route, &event.notice.kind) {
        (ims_adapter::Route::Ussi, NoticeKind::Ussi(UssiEvent::Ready { .. })) => {
            return Err(Error::Protocol)
        }
        (ims_adapter::Route::Ussi, NoticeKind::Ussi(value)) => {
            if gate.late_after_timeout_or_cancel(service, link, event.notice.serial, value)? {
                return Ok(ussd::Update::default());
            }
            let active = service
                .active()
                .filter(|a| {
                    a.owner == link.owner
                        && a.route == ussd::Route::Ussi { epoch: link.epoch }
                        && a.pipe_serial.is_some()
                        && event.notice.serial == Some(a.serial)
                })
                .ok_or(Error::Stale)?;
            (
                Some(active.io_serial.ok_or(Error::Protocol)?),
                NoticeKind::Ussi(delivered(value)),
            )
        }
        (ims_adapter::Route::Withdraw, NoticeKind::Withdraw(reason)) => {
            let withdrawn = match reason {
                EventKind::Unregistered(reason) => EventKind::Unregistered(*reason),
                EventKind::Fault(reason) => EventKind::Fault(*reason),
                EventKind::Exited {
                    code,
                    signal,
                    planned,
                } => EventKind::Exited {
                    code: *code,
                    signal: *signal,
                    planned: *planned,
                },
                _ => return Err(Error::Protocol),
            };
            (None, NoticeKind::Withdraw(withdrawn))
        }
        _ => return Err(Error::Protocol),
    };
    let mut update = service.ims_notice_at(
        link.epoch,
        now,
        rt::Notice {
            binding: link.owner,
            serial,
            operation: None,
            kind,
        },
    )?;
    if event.route == ims_adapter::Route::Withdraw {
        gate.retire(link);
    } else if matches!(
        event.notice.kind,
        NoticeKind::Ussi(UssiEvent::Error {
            reason: ussd::Reason::Lost,
            ..
        })
    ) {
        // The deadline still determines the caller's result. The terminal
        // loss, however, cannot authorize a Cancel on the closed channel.
        if let Some(cleanup) = update.cleanup.take() {
            service.discard_cleanup(link.owner, cleanup.serial)?;
        }
    } else if matches!(
        event.notice.kind,
        NoticeKind::Ussi(UssiEvent::Error {
            reason: ussd::Reason::Unsupported,
            ..
        })
    ) {
        gate.accepted = None;
    }
    Ok(update)
}

impl Work {
    /// End the primary IMS dialogue without cancelling a CS request or
    /// releasing its transport marker. Dropping the SIM binding itself
    /// remains the job of Work::interrupt, including the late SEC hold.
    fn end_ussi(&mut self, owner: Binding, worker: Option<u64>, now: Clock) -> Result<()> {
        if self.ussd.ims_epoch().is_some() {
            let update = self.ussd.registration_at(owner, now, None)?;
            self.ussd_update(owner, update);
        }
        self.ims_ussd.withdraw_owner(owner);
        if let Ok(link) = Link::live(&self.ims, owner) {
            self.ims_ussd.retire(link);
        }
        if let Some(worker) = worker {
            self.ims_ussd.stopped = Some((owner, worker));
        }
        Ok(())
    }

    /// Called *before* retiring the old line and any of its transports.
    /// A callback for a replaced generation cannot affect its successor.
    #[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
    pub(crate) fn ims_ussd_line(&mut self, owner: Binding) -> Result<()> {
        if owner.slot != Slot::One || self.ussd.binding(owner.slot).is_none() {
            return Ok(());
        }
        if self.ussd.binding(owner.slot) != Some(owner) {
            return Err(Error::Stale);
        }
        self.end_ussi(owner, self.ims.worker_epoch(owner), clocks()?)
    }

    /// Revoke eligibility at the stop decision, even if the worker has
    /// not reached Registered or the final Withdraw is delayed.
    #[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
    pub(crate) fn ims_ussd_reset(&mut self, owner: Binding, worker: u64) -> Result<()> {
        if owner.slot != Slot::One || self.ussd.binding(owner.slot) != Some(owner) {
            // A revoked process can still be draining after a SIM change.
            return Ok(());
        }
        if worker == 0 || self.ims.worker_epoch(owner) != Some(worker) {
            return Err(Error::Stale);
        }
        self.end_ussi(owner, Some(worker), clocks()?)
    }

    /// Supplied by the owner of the current data/radio observations. No
    /// inference of a connected data bearer from SIM registration alone.
    #[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
    pub(crate) fn ims_ussd_sample(&mut self, b: &Backend, sample: Requirements) -> Result<()> {
        let link = Link::live(&self.ims, sample.owner)?;
        if self.ims_ussd.is_retired(link) {
            return Err(Error::Stale);
        }
        let checked = self.ims_ussd.capture(sample, b, link, clocks()?);
        let refreshed = self.ims_ussd_refresh(b, sample.owner);
        checked.and(refreshed)
    }

    fn ussi_busy(&self) -> bool {
        self.call.is_some()
            || self.active.is_some()
            || self.voice.uncertain().is_some()
            || self.voice.cs().uncertain().is_some()
    }

    /// Reconcile both halves of readiness after each worker turn, even
    /// when the registration and private Ready were published separately.
    pub(crate) fn ims_ussd_refresh(&mut self, b: &Backend, owner: Binding) -> Result<()> {
        if owner.slot != Slot::One {
            return Ok(());
        }
        if b.line(owner.slot).owner != owner || self.ussd.binding(owner.slot) != Some(owner) {
            return Err(Error::Stale);
        }
        let now = clocks()?;
        let link = Link::live(&self.ims, owner)
            .ok()
            .filter(|l| !self.ims_ussd.is_retired(*l));
        self.ims_ussd.prune(link);
        // Keep the worker's epoch for its own replies even if the radio
        // sample is absent. act=None denies new evidence, Start and Reply.
        let registration = link.and_then(|link| {
            let policy = self
                .ims_ussd
                .policy(b, link, now, self.ussi_busy())
                .unwrap_or(ussd::Policy {
                    present: b.line(owner.slot).state.unlocked(),
                    enabled: true,
                    ..Default::default()
                });
            self.ims_ussd_registration(owner, policy)
        });
        if registration.is_none() && self.ussd.ims_epoch().is_none() {
            return Ok(());
        }
        // Never allow a replacement worker to reuse the current epoch.
        if self
            .ims_ussd
            .link
            .is_some_and(|old| Some(old) != link && old.owner == owner)
            && self.ussd.ims_epoch() == registration.map(|r| r.epoch)
            && registration.is_some()
        {
            let update = self.ussd.registration_at(owner, now, None)?;
            self.ussd_update(owner, update);
            if let Some(old) = self.ims_ussd.link {
                self.ims_ussd.retire(old);
            }
            return Err(Error::Stale);
        }
        let update = self.ussd.registration_at(owner, now, registration)?;
        self.ussd_update(owner, update);
        let next = link.filter(|_| registration.is_some());
        if let Some(old) = self.ims_ussd.link.filter(|old| Some(*old) != next) {
            self.ims_ussd.retire(old);
        }
        self.ims_ussd.link = next;
        if let Some((old, cookie, mode)) = self.ims_ussd.ready.take_if(|_| registration.is_some()) {
            if Some(old) == self.ims_ussd.link {
                let update = self.ussd.ims_notice_at(
                    old.epoch,
                    now,
                    rt::Notice {
                        binding: owner,
                        serial: None,
                        operation: None,
                        kind: NoticeKind::Ussi(UssiEvent::Ready { cookie, mode }),
                    },
                )?;
                self.ims_ussd.accepted = Some((old, mode));
                self.ussd_update(owner, update);
            }
        }
        self.flush_ussi_cleanup(b, now)
    }

    /// A borrowed Withdraw belongs to both voice and USSI. Do not query
    /// current registration to relabel a terminal notice after Close.
    pub(crate) fn ims_ussd_event(
        &mut self,
        b: &mut Backend,
        event: &ims_adapter::Event,
    ) -> Result<()> {
        let owner = event.notice.binding;
        if event.route == ims_adapter::Route::Withdraw && owner.slot == Slot::Two {
            return Ok(());
        }
        if b.line(owner.slot).owner != owner
            || self.ussd.binding(owner.slot) != Some(owner)
            || self.ims.worker_epoch(owner) != Some(event.worker_epoch)
        {
            return Err(Error::Stale);
        }
        self.ussi_notice(b, event, clocks()?)
    }

    /// The caller has verified the backend generation and the exact
    /// worker serial. A channel ending revokes that whole worker, even
    /// if its public registration disappeared earlier in the same drain.
    fn ussi_notice(&mut self, b: &Backend, event: &ims_adapter::Event, now: Clock) -> Result<()> {
        let owner = event.notice.binding;
        if owner.slot != Slot::One || event.worker_epoch == 0 || event.registration_epoch == Some(0)
        {
            return Err(Error::Stale);
        }
        if event.notice.operation.is_some() {
            return Err(Error::Protocol);
        }
        if event.route == ims_adapter::Route::Withdraw
            && matches!(
                event.notice.kind,
                NoticeKind::Withdraw(EventKind::Fault(_) | EventKind::Exited { .. })
            )
        {
            return self.end_ussi(owner, Some(event.worker_epoch), now);
        }
        let unregister = event.route == ims_adapter::Route::Withdraw
            && matches!(
                event.notice.kind,
                NoticeKind::Withdraw(EventKind::Unregistered(_))
            );
        // A command receipt cannot stand in for the worker's untagged
        // Unregistered, including while only a private Ready is staged.
        if unregister && event.notice.serial.is_some() {
            return Err(Error::Protocol);
        }
        // The stop callback has already completed the original invocation.
        // Consume late notices of this exact worker without a second reply
        // or a new cookie. A successor must pass all checks independently.
        if self.ims_ussd.stopped == Some((owner, event.worker_epoch))
            && (unregister
                || event.route == ims_adapter::Route::Ussi
                    && matches!(event.notice.kind, NoticeKind::Ussi(_)))
        {
            return Ok(());
        }
        // A repeated withdrawal can follow the controller's replacement
        // of a registration in the same turn. Preserve the successor.
        if unregister
            && self
                .ims_ussd
                .retired
                .is_some_and(|old| current_event(event) == Ok(old))
        {
            return Ok(());
        }
        if unregister
            && self.ims_ussd.link.is_none()
            && self.ims_ussd.ready.is_none()
            && self.ussd.ims_epoch().is_none()
        {
            if let Ok(link) = current_event(event) {
                if self.ims_ussd.latest.is_some_and(|(old, _)| old == link)
                    || Link::live(&self.ims, owner) == Ok(link)
                {
                    self.ims_ussd.retire(link);
                }
            }
            return Ok(());
        }
        let link = current_event(event)?;
        if event.route == ims_adapter::Route::Ussi
            && matches!(event.notice.kind, NoticeKind::Ussi(UssiEvent::Ready { .. }))
        {
            if Link::live(&self.ims, owner)? != link {
                return Err(Error::Stale);
            }
            self.ims_ussd.stage(link, event)?;
            return self.ims_ussd_refresh(b, owner);
        }
        if unregister
            && self.ims_ussd.link.is_none()
            && self.ims_ussd.ready.is_some_and(|(old, _, _)| old == link)
        {
            self.ims_ussd.retire(link);
            return Ok(());
        }
        let mut update = consume(&mut self.ussd, &mut self.ims_ussd, link, event, now)?;
        let cleanup = update.cleanup.take();
        self.ussd_update(owner, update);
        if let Some(cleanup) = cleanup {
            self.ims_ussd_schedule(cleanup, now)?;
            self.flush_ussi_cleanup(b, now)?;
        }
        Ok(())
    }

    /// Expiry can occur between the two SEC rows proving CS refusal.
    /// Suppress selection immediately, even before the next worker turn.
    pub(super) fn ims_ussd_sec(&mut self, owner: Binding, now: Clock) -> Result<()> {
        let Some(link) = self
            .ims_ussd
            .link
            .filter(|l| l.owner == owner && self.ussd.ims_epoch() == Some(l.epoch))
        else {
            return Ok(());
        };
        let current = Link::live(&self.ims, owner) == Ok(link) && !self.ims_ussd.is_retired(link);
        if current
            && self.ims_ussd.sample.is_some_and(|s| {
                s.owner == owner
                    && s.worker_epoch == link.worker
                    && s.registration_epoch == link.epoch
                    && s.observed_ns <= now.boot_ns
                    && now.boot_ns < s.valid_until_ns
            })
            && !self.ussi_busy()
            && self.ims.readiness(owner).ussi
        {
            return Ok(());
        }
        // A missing radio observation can suspend a *live* registration.
        // Never synthesize one if the worker has already gone away.
        let registration = if current {
            self.ims_ussd_registration(
                owner,
                ussd::Policy {
                    present: true,
                    enabled: true,
                    ..Default::default()
                },
            )
        } else {
            None
        };
        let update = self.ussd.registration_at(owner, now, registration)?;
        if registration.is_none() {
            self.ims_ussd.retire(link);
        }
        self.ussd_update(owner, update);
        Ok(())
    }

    pub(super) fn ims_ussd_before(
        &mut self,
        b: &Backend,
        owner: Binding,
        request: &Request<'_>,
    ) -> Result<()> {
        if owner.slot != Slot::One || self.ussd.owner().is_some_and(|o| o != owner) {
            return Ok(());
        }
        let selected = self.ussd.ussi_selected();
        let ims_dialog = self
            .ussd
            .active()
            .is_some_and(|a| matches!(a.route, ussd::Route::Ussi { .. }));
        let had_cleanup = self.ims_ussd.cleanup.is_some();
        self.ims_ussd_refresh(b, owner)?;
        // A terminal cleanup consumes a fresh Work serial. Never submit
        // an already allocated, older request after that write.
        if had_cleanup && self.ims_ussd.cleanup.is_none() {
            return Err(Error::InProgress);
        }
        let now = clocks()?;
        if ims_dialog
            && self
                .ussd
                .deadline_ns()
                .is_some_and(|until| now.boot_ns >= until)
        {
            self.ussd_timer(true)?;
            self.flush_ussi_cleanup(b, now)?;
        }
        if ims_dialog && !self.ussd.bound(owner)
            || selected && matches!(request, Request::Initiate(_)) && !self.ussd.ussi_selected()
        {
            return Err(Error::WrongState);
        }
        if self.ussd.ussi_selected() && matches!(request, Request::Initiate(_)) {
            let link = Link::live(&self.ims, owner)?;
            self.ims_ussd.policy(b, link, now, self.ussi_busy())?;
            #[cfg(test)]
            let token = self
                .ims_ussd
                .test_token
                .take()
                .map_or_else(fresh_token, Ok)?;
            #[cfg(not(test))]
            let token = fresh_token()?;
            self.ussd.ussi_token(owner, token)?;
        }
        Ok(())
    }

    /// Timers have no Backend borrow. Queue only the old dialogue's
    /// terminal cancellation, then consume it on the next checked turn.
    pub(super) fn ims_ussd_schedule(&mut self, cleanup: ussd::Cleanup, now: Clock) -> Result<()> {
        let Some(link) = self
            .ims_ussd
            .link
            .filter(|link| link.owner == cleanup.owner)
        else {
            return self.ussd.discard_cleanup(cleanup.owner, cleanup.serial);
        };
        if self.ims_ussd.cleanup.is_some() {
            return Err(Error::InProgress);
        }
        self.ims_ussd.cleanup = Some((link, now.boot_ns.saturating_add(ussd::WAIT_NS), cleanup));
        Ok(())
    }
}

fn fresh_token() -> Result<u64> {
    use std::io::Read;
    let mut bytes = [0u8; 8];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(|_| Error::Aborted)?;
    Ok(u64::from_ne_bytes(bytes))
}

/// Each attempt has three independently checked identifiers. The daemon
/// submits the MM serial, the service consumes the marker tag, and the
/// worker owns the pipe key. Cleanup uses a fresh MM serial of its own.
#[derive(Clone, Copy)]
struct Ticket {
    link: Link,
    request: u64,
    submission: u64,
    tag: u64,
}

impl Ticket {
    fn permit(self) -> ussd::Permit {
        ussd::Permit {
            owner: self.link.owner,
            serial: self.request,
            io_serial: self.tag,
            route: ussd::Route::Ussi {
                epoch: self.link.epoch,
            },
        }
    }
    fn accepts(self, a: ussd::Attempt) -> bool {
        a.owner == self.link.owner
            && a.serial == self.request
            && a.io_serial == Some(self.tag)
            && a.route
                == ussd::Route::Ussi {
                    epoch: self.link.epoch,
                }
            && a.pipe_serial.is_none()
    }
    fn correlate(self, mut receipt: rt::Receipt) -> rt::Receipt {
        if receipt.key.binding != self.link.owner
            || receipt.serial != Some(self.submission)
            || receipt.key.serial == 0
        {
            // A write might already have happened. Never report Rejected.
            receipt.serial = None;
            receipt.delivery = rt::Delivery::Unknown;
        } else {
            receipt.serial = Some(self.tag);
        }
        receipt
    }
}

struct Pipe<F> {
    ticket: Ticket,
    write: F,
}
impl<F> ussd::Ports for Pipe<F>
where
    F: FnMut(rt::Command<'_>) -> Result<rt::Receipt>,
{
    fn n084(
        &mut self,
        _: ussd::Attempt,
        _: Clock,
        _: u64,
        _: ussd::n084::Command<'_>,
    ) -> Result<ussd::n084::Delivery> {
        Err(Error::Unsupported)
    }
    fn ims(
        &mut self,
        attempt: ussd::Attempt,
        now: Clock,
        deadline_ns: u64,
        command: rt::Command<'_>,
    ) -> Result<rt::Receipt> {
        if !self.ticket.accepts(attempt) || !matches!(command, rt::Command::Ussi(_)) {
            return Err(Error::Stale);
        }
        if now.boot_ns >= deadline_ns {
            return Err(Error::Timeout);
        }
        (self.write)(command).map(|receipt| self.ticket.correlate(receipt))
    }
}

/// A successful local receipt is final only after the journal consumed
/// its matching completion. A rejected submit must prove no pipe write.
fn finish_submission(
    journal: &mut super::ims_journal::Journal,
    submission: u64,
    marker: crate::transport::Attempt,
    result: Result<rt::Receipt>,
) -> Result<rt::Receipt> {
    match result {
        Err(fault) => {
            journal.cancel_unissued(submission, marker)?;
            Err(fault)
        }
        Ok(mut receipt) => {
            if journal.holds(marker.owner) {
                receipt.delivery = rt::Delivery::Unknown;
            }
            Ok(receipt)
        }
    }
}

enum Send<'a> {
    Request(ussd::Intent<'a>),
    Cleanup(ussd::Cleanup),
}

impl Work {
    pub(super) fn ims_ussd_dispatch(
        &mut self,
        b: &Backend,
        intent: ussd::Intent<'_>,
    ) -> Result<Admission> {
        let owner = intent.owner;
        let serial = intent.serial;
        if let Err(fault) = self.send_ussi(b, owner, serial, Send::Request(intent)) {
            if fault != Error::Aborted
                && self.ussd.pending().is_some_and(|p| {
                    p.owner == owner && p.serial == serial && p.io_serial.is_none()
                })
            {
                let update = self.ussd.reject_at(owner, serial, clocks()?)?;
                self.ussd_update(owner, update);
            }
            return Err(fault);
        }
        Ok(Admission::Await(serial))
    }

    fn flush_ussi_cleanup(&mut self, b: &Backend, now: Clock) -> Result<()> {
        let Some((link, until, cleanup)) = self.ims_ussd.cleanup.take() else {
            return Ok(());
        };
        let Some(due) = self.ussd.cleanup_due() else {
            return Ok(());
        };
        if due.owner != link.owner || due.serial != cleanup.serial {
            return Err(Error::Stale);
        }
        if self.ims_ussd.link != Some(link)
            || now.boot_ns >= until
            || Link::live(&self.ims, link.owner) != Ok(link)
            || !self.ims.readiness(link.owner).registered
            || self.ims_ussd.is_retired(link)
            || link.current(b).is_err()
        {
            return self.ussd.discard_cleanup(due.owner, due.serial);
        }
        let result = self
            .next_serial()
            .and_then(|serial| self.send_ussi(b, link.owner, serial, Send::Cleanup(cleanup)));
        if result.is_err() && self.ussd.cleanup_due() == Some(due) {
            self.ussd.discard_cleanup(due.owner, due.serial)?;
        }
        result
    }

    fn send_ussi(
        &mut self,
        b: &Backend,
        owner: Binding,
        submission: u64,
        send: Send<'_>,
    ) -> Result<()> {
        let link = self.ims_ussd.link.ok_or(Error::Stale)?;
        if owner != link.owner
            || self.ussd.binding(owner.slot) != Some(owner)
            || Link::live(&self.ims, owner)? != link
            || self.ussd.ims_epoch() != Some(link.epoch)
        {
            return Err(Error::Stale);
        }
        link.current(b)?;
        let request = match &send {
            Send::Request(intent) => intent.serial,
            Send::Cleanup(cleanup) => cleanup.serial,
        };
        let original = self.ussd.active().map_or(request, |active| active.serial);
        let mut cancelled = None;
        let marker =
            self.io()?
                .reserve_op(owner, submission, 0, crate::transport::OpKind::ImsUssi)?;
        let ticket = Ticket {
            link,
            request,
            submission,
            tag: marker.tag,
        };
        let now = match clocks() {
            Ok(now) => now,
            Err(e) => {
                self.io()?.settle(marker)?;
                return Err(e);
            }
        };
        let busy = self.ussi_busy();
        let ims = &mut self.ims;
        let journal = &mut self.ims_journal;
        let gate = &self.ims_ussd;
        let mut bound = false;
        let write = |command: rt::Command<'_>| -> Result<rt::Receipt> {
            // Check the original witnesses again after the durable reserve.
            link.current(b)?;
            if Link::live(ims, owner)? != link
                || gate.is_retired(link)
                || !ims.readiness(owner).registered
            {
                return Err(Error::Stale);
            }
            if let rt::Command::Ussi(UssiCommand::Cancel { token, .. }) = &command {
                cancelled = Some(Cancelled {
                    link,
                    token: *token,
                    original,
                    submission,
                });
            } else {
                let policy = gate.policy(b, link, now, busy)?;
                if !b.line(owner.slot).state.registered()
                    || !ims
                        .ussd_registration(owner, policy)
                        .is_some_and(|r| gate.usable(link, r))
                {
                    return Err(Error::WrongState);
                }
            }
            journal.bind(submission, marker)?;
            bound = true;
            let receipt = ims_pump::submit(ims, b, owner, submission, command, journal);
            finish_submission(journal, submission, marker, receipt)
        };
        let mut pipe = Pipe { ticket, write };
        let permit = ticket.permit();
        let (unknown, written) = match send {
            Send::Request(intent) => {
                let submitted = self.ussd.submit_at(intent, permit, now, &mut pipe);
                match submitted {
                    Ok(ussd::Submission::Resolved {
                        attempt, update, ..
                    }) if attempt.owner == owner
                        && attempt.serial == request
                        && attempt.io_serial.is_none_or(|tag| tag == marker.tag) =>
                    {
                        self.ussd_update(owner, update);
                        (
                            self.ussd.uncertain().is_some(),
                            attempt.pipe_serial.is_some(),
                        )
                    }
                    _ => {
                        self.io()?.unknown();
                        return Err(Error::Aborted);
                    }
                }
            }
            Send::Cleanup(cleanup) => match self.ussd.cleanup_at(cleanup, permit, now, &mut pipe) {
                Ok(receipt) => (
                    receipt.outcome == rt::Outcome::Unknown,
                    receipt.outcome == rt::Outcome::Confirmed,
                ),
                Err(fault) => {
                    self.io()?.settle(marker)?;
                    return Err(fault);
                }
            },
        };
        if unknown || bound && self.ims_journal.holds(owner) {
            self.io()?.unknown();
            return Ok(());
        }
        if written && cancelled.is_some() {
            self.ims_ussd.cancelled = cancelled;
        }
        if self
            .ussd
            .active()
            .is_some_and(|a| a.owner == owner && a.io_serial == Some(marker.tag))
        {
            if let Some(prior) = self.session.replace(marker) {
                self.io()?.settle(prior)?;
            }
        } else {
            self.io()?.settle(marker)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../../ussd-service/tests/support/mod.rs"]
mod synthetic;

#[cfg(test)]
mod tests {
    use super::synthetic::{at, Memory, A, B, COOKIE, EPOCH, TOKEN};
    use super::*;
    use crate::api::Response;
    use a22x_telephony::subscription::{Line, LineState};
    use std::num::NonZeroU32;

    const LINK: Link = Link {
        owner: A,
        worker: 4,
        epoch: EPOCH,
    };
    const TAG: u64 = (7 << 32) | 102;
    fn backend() -> Backend {
        let mut b = Backend::new(NonZeroU32::new(1).unwrap());
        for owner in [A, B] {
            b.update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap()
        }
        b
    }
    fn sample() -> Requirements {
        Requirements {
            owner: A,
            worker_epoch: LINK.worker,
            registration_epoch: EPOCH,
            observed_ns: at(2).boot_ns,
            valid_until_ns: at(10).boot_ns,
            enabled: true,
            stopping: false,
            pending_end: false,
            connected: true,
            switching: false,
            act: Some(33),
        }
    }
    fn selected() -> Work {
        let mut w = Work::new(None);
        let mut cs = Memory::default();
        w.ussd = synthetic::selected(&mut cs);
        assert!(cs.commands.is_empty() && cs.frames.len() == 1);
        w.ims_ussd.link = Some(LINK);
        w
    }
    fn event(serial: Option<u64>, value: UssiEvent) -> ims_adapter::Event {
        ims_adapter::Event {
            worker_epoch: LINK.worker,
            registration_epoch: Some(EPOCH),
            route: ims_adapter::Route::Ussi,
            notice: synthetic::notice(serial, value),
        }
    }
    fn terminal(serial: u64) -> ims_adapter::Event {
        event(
            Some(serial),
            UssiEvent::Result {
                token: TOKEN,
                text: "done".into(),
            },
        )
    }
    fn lost() -> ims_adapter::Event {
        ims_adapter::Event {
            worker_epoch: LINK.worker,
            registration_epoch: Some(EPOCH),
            route: ims_adapter::Route::Withdraw,
            notice: rt::Notice {
                binding: A,
                serial: None,
                operation: None,
                kind: NoticeKind::Withdraw(EventKind::Fault(rt::client::Fault::ChannelClosed)),
            },
        }
    }
    fn receipt(serial: u64) -> rt::Receipt {
        rt::Receipt {
            key: rt::Key {
                binding: A,
                serial: serial + 100,
            },
            serial: Some(serial),
            delivery: rt::Delivery::Written,
        }
    }
    fn issue(
        w: &mut Work,
        request: Request<'_>,
        serial: u64,
        stamp: u64,
        returned: Result<rt::Receipt>,
    ) -> ussd::Update {
        if matches!(request, Request::Initiate(_)) {
            w.ussd.ussi_token(A, TOKEN).unwrap()
        }
        let intent = w
            .ussd
            .prepare_mm(A, serial, at(stamp), request, false, true)
            .unwrap();
        let ticket = Ticket {
            link: LINK,
            request: serial,
            submission: serial,
            tag: TAG + serial,
        };
        let mut writes = 0;
        let write = |cmd: rt::Command<'_>| {
            writes += 1;
            match cmd {
                rt::Command::Ussi(UssiCommand::Start {
                    cookie: COOKIE,
                    token: TOKEN,
                    text: "*00#",
                    deadline_ms,
                })
                | rt::Command::Ussi(UssiCommand::Reply {
                    cookie: COOKIE,
                    token: TOKEN,
                    text: "1",
                    deadline_ms,
                }) => {
                    assert_eq!(deadline_ms, stamp + 30000)
                }
                rt::Command::Ussi(UssiCommand::Cancel {
                    cookie: COOKIE,
                    token: TOKEN,
                }) => (),
                _ => panic!("wrong command"),
            }
            returned
        };
        let ussd::Submission::Resolved {
            attempt, update, ..
        } = w
            .ussd
            .submit_at(
                intent,
                ticket.permit(),
                at(stamp),
                &mut Pipe { ticket, write },
            )
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(writes, 1);
        assert_eq!(attempt.io_serial, Some(TAG + serial));
        update
    }

    fn active() -> Work {
        let mut w = selected();
        let update = issue(&mut w, Request::Initiate("*00#"), 11, 3, Ok(receipt(11)));
        w.ussd_update(A, update);
        assert!(w.completed.is_empty());
        assert_eq!(w.ussd.active().unwrap().pipe_serial, Some(111));
        w
    }
    fn receive(w: &mut Work, e: &ims_adapter::Event, ms: u64) -> Result<ussd::Update> {
        consume(&mut w.ussd, &mut w.ims_ussd, LINK, e, at(ms))
    }

    #[test]
    fn only_a_current_sample_on_the_same_generation_and_both_epochs_can_enable_ims() {
        let mut b = backend();
        let mut gate = Gate::default();
        assert!(gate.policy(&b, LINK, at(2), false).is_err());
        gate.capture(sample(), &b, LINK, at(3)).unwrap();
        assert!(gate.policy(&b, LINK, at(3), true).unwrap().in_call);
        assert!(gate.policy(&b, LINK, at(10), false).is_err());
        for bad in [
            Requirements {
                owner: B,
                ..sample()
            },
            Requirements {
                worker_epoch: 5,
                ..sample()
            },
            Requirements {
                registration_epoch: 7,
                ..sample()
            },
            Requirements {
                observed_ns: at(4).boot_ns,
                ..sample()
            },
            Requirements {
                valid_until_ns: at(3).boot_ns,
                ..sample()
            },
            Requirements {
                enabled: false,
                ..sample()
            },
            Requirements {
                act: None,
                ..sample()
            },
            Requirements {
                pending_end: true,
                ..sample()
            },
            Requirements {
                stopping: true,
                ..sample()
            },
        ] {
            assert!(bad.checked(&b, LINK, at(3), false).is_err());
        }
        let prior = Requirements {
            observed_ns: 1,
            ..sample()
        };
        assert!(gate.capture(prior, &b, LINK, at(4)).is_err());
        assert_eq!(gate.policy(&b, LINK, at(4), false).unwrap().act, Some(33));
        let unavailable = Requirements {
            observed_ns: at(4).boot_ns,
            act: None,
            ..sample()
        };
        assert_eq!(
            gate.capture(unavailable, &b, LINK, at(4)),
            Err(Error::WrongState)
        );
        assert_eq!(gate.capture(sample(), &b, LINK, at(5)), Err(Error::Stale));
        assert!(gate.policy(&b, LINK, at(5), false).is_err());
        gate.capture(
            Requirements {
                observed_ns: at(5).boot_ns,
                ..sample()
            },
            &b,
            LINK,
            at(5),
        )
        .unwrap();
        b.update_line(Line {
            owner: Binding {
                generation: 10,
                ..A
            },
            state: LineState::Home,
        })
        .unwrap();
        assert!(gate.policy(&b, LINK, at(4), false).is_err());
    }

    #[test]
    fn ready_is_staged_only_once_and_only_without_an_operation() {
        let mut gate = Gate::default();
        let mut ready = event(
            None,
            UssiEvent::Ready {
                cookie: COOKIE,
                mode: ussd::Mode::Online,
            },
        );
        ready.notice.serial = Some(12);
        assert_eq!(gate.stage(LINK, &ready), Err(Error::Protocol));
        ready.notice.serial = None;
        gate.stage(LINK, &ready).unwrap();
        assert_eq!(gate.stage(LINK, &ready), Err(Error::Stale));
        assert!(matches!(
            gate.ready,
            Some((LINK, COOKIE, ussd::Mode::Online))
        ));
        assert!(Link::new(B, 4, Some(3)).is_err());
    }

    #[test]
    fn start_menu_reply_and_result_keep_three_independent_keys() {
        let mut w = active();
        let menu = event(
            Some(11),
            UssiEvent::Need {
                token: TOKEN,
                text: "menu".into(),
            },
        );
        let update = receive(&mut w, &menu, 4).unwrap();
        w.ussd_update(A, update);
        assert_eq!(w.completed.len(), 1);
        assert_eq!(w.completed[0].serial, 11);
        assert!(matches!(&w.completed[0].result,Ok(Response::Text(v)) if v=="menu"));
        assert_eq!(w.ussd.deadline_ns(), Some(at(120004).boot_ns));
        let update = issue(&mut w, Request::Respond("1"), 12, 5, Ok(receipt(12)));
        w.ussd_update(A, update);
        for bad in [11, 112, TAG + 12] {
            assert!(matches!(
                receive(&mut w, &terminal(bad), 6),
                Err(Error::Stale)
            ));
        }
        let end = terminal(12);
        let update = receive(&mut w, &end, 7).unwrap();
        w.ussd_update(A, update);
        assert!(matches!(receive(&mut w, &end, 7), Err(Error::Stale)));
        assert_eq!(w.completed.len(), 2);
        assert!(matches!(&w.completed[1].result,Ok(Response::Text(v)) if v=="done"));
        assert_eq!(w.completed[1].serial, 12);
        assert!(w.ussd.owner().is_none() && w.ussd.uncertain().is_none());
    }

    #[test]
    fn stale_notices_do_not_mutate_the_current_invocation() {
        let mut w = active();
        for change in 0..6 {
            let mut e = terminal(11);
            match change {
                0 => e.worker_epoch += 1,
                1 => e.registration_epoch = Some(EPOCH + 1),
                2 => e.notice.binding.generation += 1,
                3 => e.notice.binding = B,
                4 => e.notice.serial = None,
                _ => e.notice.kind = NoticeKind::Ussi(UssiEvent::Invalid { token: TOKEN + 1 }),
            }
            assert!(matches!(receive(&mut w, &e, 4), Err(Error::Stale)));
            assert!(w.ussd.bound(A) && w.completed.is_empty());
        }
        assert!(receive(&mut w, &terminal(11), 5).is_ok());
    }

    #[test]
    fn worker_loss_retires_the_original_waiter_once_with_no_cleanup_on_replacement() {
        for explicit in [false, true] {
            let mut w = active();
            if explicit {
                let u = receive(
                    &mut w,
                    &event(
                        Some(11),
                        UssiEvent::Error {
                            token: TOKEN,
                            reason: ussd::Reason::Lost,
                        },
                    ),
                    4,
                )
                .unwrap();
                w.ussd_update(A, u);
            }
            let update = receive(&mut w, &lost(), 5).unwrap();
            assert!(update.cleanup.is_none());
            w.ussd_update(A, update);
            assert!(w.ussd.ims_epoch().is_none() && w.ims_ussd.link.is_none());
            assert_eq!(w.completed.len(), 1);
            assert!(
                matches!(&w.completed[0].result,Ok(Response::UssdFailure(v)) if v=="USSD: IMS registration ended")
            );
            assert!(matches!(
                receive(&mut w, &terminal(11), 6),
                Err(Error::Stale)
            ));
        }
    }

    #[test]
    fn channel_end_without_an_epoch_closes_invocations_once_including_an_unissued_cancel() {
        let b = backend();
        for cancel in [false, true] {
            let mut w = active();
            if cancel {
                let intent = w
                    .ussd
                    .prepare_mm(A, 12, at(4), Request::Cancel, false, true)
                    .unwrap();
                assert!(matches!(
                    intent.action,
                    ussd::Action::Ussi(UssiCommand::Cancel { .. })
                ));
            }
            let mut end = lost();
            end.registration_epoch = None;
            w.ussi_notice(&b, &end, at(5)).unwrap();
            assert!(w.ussd.ims_epoch().is_none() && !w.ussd.ussi_selected());
            assert!(w.ussd.active().is_none() && w.ussd.pending().is_none());
            assert!(w.ussd.cleanup_due().is_none() && w.ims_ussd.cleanup.is_none());
            assert!(w.ims_ussd.is_retired(LINK) && w.ims_journal.idle());
            assert_eq!(w.ussd.properties(A.slot).state, ussd::Phase::Idle);
            end.notice.kind = NoticeKind::Withdraw(EventKind::Exited {
                code: None,
                signal: None,
                planned: false,
            });
            w.ussi_notice(&b, &end, at(6)).unwrap();
            w.ussi_notice(&b, &terminal(11), at(7)).unwrap();
            assert_eq!(w.completed.len(), if cancel { 2 } else { 1 });
            assert_eq!((w.completed[0].owner, w.completed[0].serial), (A, 11));
            if cancel {
                assert_eq!((w.completed[1].owner, w.completed[1].serial), (A, 12));
                assert!(w.completed[1].result.is_err());
            } else {
                assert!(matches!(&w.completed[0].result,
                    Ok(Response::UssdFailure(s)) if s == "USSD: IMS registration ended"));
            }
        }
    }

    #[test]
    fn channel_loss_crossing_timeout_never_emits_another_cancel() {
        let b = backend();
        for timer_first in [false, true] {
            let mut w = active();
            if timer_first {
                let mut update = w.ussd.before_sec(at(30003)).unwrap();
                w.ims_ussd_schedule(update.cleanup.take().unwrap(), at(30003))
                    .unwrap();
                w.ussd_update(A, update);
                assert_eq!(
                    w.ussi_notice(&b, &terminal(12), at(30003)),
                    Err(Error::Stale)
                );
                assert!(w.ims_ussd.cleanup.is_some() && w.ussd.cleanup_due().is_some());
            }
            let event = event(
                Some(11),
                UssiEvent::Error {
                    token: TOKEN,
                    reason: ussd::Reason::Lost,
                },
            );
            w.ussi_notice(&b, &event, at(30003)).unwrap();
            assert!(w.ims_ussd.cleanup.is_none() && w.ussd.cleanup_due().is_none());
            w.ussi_notice(&b, &lost(), at(30004)).unwrap();
            assert_eq!(w.completed.len(), 1);
            assert_eq!(w.completed[0].serial, 11);
            let expected = if timer_first {
                ussd::Failure::Timeout
            } else {
                ussd::Failure::LateResponse
            };
            assert!(matches!(&w.completed[0].result,
                Ok(Response::UssdFailure(s)) if s == &format!("USSD: {}", expected.message())));
            assert!(w.ims_journal.idle() && w.ussd.ims_epoch().is_none());
        }
    }

    #[test]
    fn only_a_notice_of_the_cancelled_operation_is_consumed_locally() {
        let b = backend();
        let mut w = active();
        let update = issue(&mut w, Request::Cancel, 12, 4, Ok(receipt(12)));
        w.ussd_update(A, update);
        assert_eq!(w.completed.len(), 2);
        w.ims_ussd.cancelled = Some(Cancelled {
            link: LINK,
            token: TOKEN,
            original: 11,
            submission: 12,
        });
        let reply = |token| {
            event(
                Some(12),
                UssiEvent::Error {
                    token,
                    reason: ussd::Reason::Cancelled,
                },
            )
        };
        assert_eq!(
            w.ussi_notice(&b, &reply(TOKEN + 1), at(5)),
            Err(Error::Stale)
        );
        assert_eq!(w.ussi_notice(&b, &terminal(13), at(5)), Err(Error::Stale));
        let mut foreign = reply(TOKEN);
        foreign.worker_epoch += 1;
        assert_eq!(w.ussi_notice(&b, &foreign, at(5)), Err(Error::Stale));
        w.ussi_notice(&b, &terminal(11), at(5)).unwrap();
        w.ussi_notice(&b, &reply(TOKEN), at(6)).unwrap();
        assert_eq!(w.completed.len(), 2);
        assert!(w.ussd.active().is_none() && w.ussd.pending().is_none());
        assert_eq!(w.ussd.ims_epoch(), Some(EPOCH));
        w.ussi_notice(&b, &lost(), at(7)).unwrap();
        assert!(w.ims_ussd.cancelled.is_none());
    }

    #[test]
    fn prompt_or_invalid_crossing_the_timer_keeps_the_single_pending_cancel() {
        let b = backend();
        for notice in [
            UssiEvent::Need {
                token: TOKEN,
                text: "late".into(),
            },
            UssiEvent::Invalid { token: TOKEN },
        ] {
            let mut w = active();
            let mut update = w.ussd.before_sec(at(30003)).unwrap();
            w.ims_ussd_schedule(update.cleanup.take().unwrap(), at(30003))
                .unwrap();
            w.ussd_update(A, update);
            let due = w.ussd.cleanup_due().unwrap();
            let arrival = event(Some(11), notice);
            w.ussi_notice(&b, &arrival, at(30004)).unwrap();
            assert!(w.ussd.cleanup_due() == Some(due));
            assert!(w.ims_ussd.cleanup.is_some() && w.completed.len() == 1);
            assert_eq!(w.ussd.properties(A.slot).state, ussd::Phase::Idle);
            assert!(w.ussd.active().is_none() && w.ussd.pending().is_none());
            w.ussi_notice(&b, &lost(), at(30005)).unwrap();
            assert!(w.ims_ussd.cleanup.is_none() && w.ussd.cleanup_due().is_none());
            assert!(w.ims_journal.idle() && w.completed.len() == 1);
        }
    }

    #[test]
    fn unregistered_crossing_cancel_and_sim_removal_replies_once_per_invocation() {
        let mut b = backend();
        let mut w = active();
        let _cancel = w
            .ussd
            .prepare_mm(A, 12, at(4), Request::Cancel, false, true)
            .unwrap();
        let mut end = lost();
        end.notice.kind =
            NoticeKind::Withdraw(EventKind::Unregistered(rt::client::Reason::Stopped));
        end.notice.binding = B;
        w.ims_ussd_event(&mut b, &end).unwrap();
        w.ims_ussd_line(B).unwrap();
        assert!(w.completed.is_empty() && w.ussd.bound(A));
        end.notice.binding = A;
        end.notice.serial = Some(11);
        assert_eq!(w.ussi_notice(&b, &end, at(5)), Err(Error::Protocol));
        assert!(w.completed.is_empty() && w.ussd.bound(A));
        end.notice.serial = None;
        w.ussi_notice(&b, &end, at(5)).unwrap();
        w.ussi_notice(&b, &end, at(6)).unwrap();
        w.ims_ussd_line(A).unwrap();
        assert_eq!(w.completed.len(), 2);
        let first = &w.completed[0];
        let cancel = &w.completed[1];
        assert_eq!((first.owner, first.serial), (A, 11));
        assert!(
            matches!(&first.result, Ok(Response::UssdFailure(text)) if text == "USSD: IMS registration ended")
        );
        assert_eq!((cancel.owner, cancel.serial), (A, 12));
        assert!(matches!(&cancel.result, Err(Error::Rejected)));
        assert!(w.ussd.cleanup_due().is_none() && w.ims_ussd.cleanup.is_none());
        assert!(w.ims_ussd.is_retired(LINK) && w.ims_journal.idle());
        assert_eq!(w.ussd.binding(B.slot), Some(B));
    }

    #[test]
    fn late_unregistration_after_replacement_preserves_the_next_ready() {
        let b = backend();
        let mut w = active();
        let next = Link {
            epoch: EPOCH + 1,
            ..LINK
        };
        let update = w
            .ussd
            .registration_at(
                A,
                at(4),
                Some(ussd::Registration {
                    owner: A,
                    epoch: next.epoch,
                    availability: synthetic::ONLINE,
                }),
            )
            .unwrap();
        w.ussd_update(A, update);
        w.ims_ussd.retire(LINK);
        w.ims_ussd.link = Some(next);
        w.ims_ussd.ready = Some((next, COOKIE + 1, ussd::Mode::Online));
        let mut old = lost();
        old.notice.kind =
            NoticeKind::Withdraw(EventKind::Unregistered(rt::client::Reason::Stopped));
        w.ussi_notice(&b, &old, at(5)).unwrap();
        assert_eq!(w.completed.len(), 1);
        assert_eq!(w.ussd.ims_epoch(), Some(next.epoch));
        assert!(w.ims_ussd.ready.is_some_and(|(l, _, _)| l == next));
        assert!(w.ims_ussd.link == Some(next) && !w.ims_ussd.is_retired(next));
    }

    #[test]
    fn rejecting_a_pipe_is_distinct_from_unknown_or_an_unmatched_receipt() {
        for choice in 0..=4 {
            let mut w = selected();
            let mut r = receipt(11);
            match choice {
                0 => r.delivery = rt::Delivery::Unknown,
                1 => r.serial = Some(TAG + 11),
                2 => r.key.binding = B,
                3 => r.key.serial = 0,
                _ => (),
            }
            let result = if choice == 4 {
                Err(Error::WrongState)
            } else {
                Ok(r)
            };
            let u = issue(&mut w, Request::Initiate("*00#"), 11, 3, result);
            if choice == 4 {
                assert_eq!(
                    u.completed.unwrap().result,
                    Err(ussd::Failure::ControlUnavailable)
                );
                assert!(w.ussd.uncertain().is_none());
            } else {
                assert_eq!(u.completed.unwrap().result, Err(ussd::Failure::Unknown));
                assert_eq!(w.ussd.fence().unwrap().io_serial, Some(TAG + 11));
                assert!(matches!(
                    w.ussd.prepare_at(B, 12, at(4), Request::Initiate("*00#")),
                    Err(Error::InProgress)
                ));
            }
        }
    }

    #[test]
    fn a_late_or_invalid_response_authorizes_only_one_tagged_cleanup() {
        for late in [false, true] {
            let mut w = active();
            let e = if late {
                terminal(11)
            } else {
                event(Some(11), UssiEvent::Invalid { token: TOKEN })
            };
            let t = if late { 30003 } else { 4 };
            let update = receive(&mut w, &e, t).unwrap();
            let cleanup = update.cleanup.unwrap();
            let ticket = Ticket {
                link: LINK,
                request: 11,
                submission: 15,
                tag: TAG + 15,
            };
            let mut writes = 0;
            let write = |cmd: rt::Command<'_>| {
                assert!(matches!(
                    cmd,
                    rt::Command::Ussi(UssiCommand::Cancel {
                        cookie: COOKIE,
                        token: TOKEN
                    })
                ));
                writes += 1;
                Ok(receipt(15))
            };
            let done = w
                .ussd
                .cleanup_at(cleanup, ticket.permit(), at(t), &mut Pipe { ticket, write })
                .unwrap();
            assert_eq!(done.outcome, rt::Outcome::Confirmed);
            assert_eq!(done.attempt.pipe_serial, Some(115));
            assert_eq!(writes, 1);
            assert!(w.ussd.cleanup_due().is_none() && w.ussd.owner().is_none());
            assert!(matches!(receive(&mut w, &e, t + 1), Err(Error::Stale)));
        }
    }

    #[test]
    fn line_callback_closes_only_the_original_ims_request_before_unbinding() {
        let mut w = active();
        w.ims_ussd.accepted = Some((LINK, ussd::Mode::Online));
        w.ims_ussd_line(B).unwrap();
        let replacement = Binding {
            generation: A.generation + 1,
            ..A
        };
        assert_eq!(w.ims_ussd_line(replacement), Err(Error::Stale));
        assert_eq!(w.ims_ussd_reset(A, LINK.worker), Err(Error::Stale));
        assert!(w.ussd.bound(A) && w.completed.is_empty());
        w.ims_ussd_line(A).unwrap();
        w.ims_ussd_line(A).unwrap();
        assert_eq!(w.ussd.binding(A.slot), Some(A));
        assert!(w.ussd.ims_epoch().is_none() && !w.ussd.ussi_selected());
        assert!(w.ims_ussd.accepted.is_none() && w.ims_ussd.is_retired(LINK));
        assert_eq!(w.ussd.properties(A.slot).state, ussd::Phase::Idle);
        assert_eq!(w.completed.len(), 1);
        assert_eq!((w.completed[0].owner, w.completed[0].serial), (A, 11));
        assert!(matches!(&w.completed[0].result,
            Ok(Response::UssdFailure(v)) if v == "USSD: IMS registration ended"));
        let update = w.ussd.interrupt_at(A, clocks().unwrap()).unwrap();
        w.ussd_update(A, update);
        w.ussd.bind(replacement).unwrap();
        assert_eq!(w.ims_ussd_line(A), Err(Error::Stale));
        assert_eq!(w.completed.len(), 1);
        assert!(w.ims_journal.idle() && w.ims_ussd.cleanup.is_none());
    }

    #[test]
    fn stop_blocks_ready_even_for_an_unpublished_epoch_but_not_the_next_worker() {
        let mut w = active();
        w.end_ussi(A, Some(LINK.worker), at(4)).unwrap();
        w.end_ussi(A, Some(LINK.worker), at(5)).unwrap();
        let mut ready = event(
            None,
            UssiEvent::Ready {
                cookie: COOKIE + 1,
                mode: ussd::Mode::Online,
            },
        );
        ready.registration_epoch = Some(EPOCH + 1);
        let late = current_event(&ready).unwrap();
        assert_eq!(w.ims_ussd.stage(late, &ready), Err(Error::Stale));
        assert!(matches!(
            receive(&mut w, &terminal(11), 6),
            Err(Error::Stale)
        ));
        assert_eq!(w.completed.len(), 1);
        ready.worker_epoch += 1;
        w.ims_ussd
            .stage(current_event(&ready).unwrap(), &ready)
            .unwrap();
        assert!(w.ims_ussd.accepted.is_none() && !w.ussd.ussi_selected());
        assert!(w.ussd.ims_epoch().is_none() && w.ims_journal.idle());
    }

    #[test]
    fn ims_stop_preserves_cs_on_both_slots_and_does_not_clear_uncertainty() {
        for owner in [A, B] {
            let mut w = Work::new(None);
            w.ussd = synthetic::pair();
            synthetic::ready(&mut w.ussd);
            w.ims_ussd.link = Some(LINK);
            let mut memory = Memory::default();
            synthetic::begin(&mut w.ussd, &mut memory, owner);
            let active = w.ussd.active().unwrap();
            w.end_ussi(A, Some(LINK.worker), at(1)).unwrap();
            assert!(w.ussd.active() == Some(active));
            assert!(w.ussd.bound(owner) && w.ussd.ims_epoch().is_none());
            assert!(w.completed.is_empty() && memory.commands.is_empty());
            assert_eq!(memory.frames.len(), 1);
        }
        let mut w = selected();
        let mut unknown = receipt(11);
        unknown.delivery = rt::Delivery::Unknown;
        let update = issue(&mut w, Request::Initiate("*00#"), 11, 3, Ok(unknown));
        w.ussd_update(A, update);
        let old = w.ussd.fence().unwrap();
        w.end_ussi(A, Some(LINK.worker), at(4)).unwrap();
        assert!(w.ussd.fence() == Some(old));
        assert!(w.ussd.uncertain().is_some() && w.ussd.cleanup_due().is_none());
        assert_eq!(w.completed.len(), 1);
    }

    #[test]
    fn sim_loss_completes_the_request_and_pending_cancel_in_order_only_once() {
        let mut w = active();
        let cancel = w
            .ussd
            .prepare_mm(A, 12, at(4), Request::Cancel, false, true)
            .unwrap();
        assert!(matches!(
            cancel.action,
            ussd::Action::Ussi(UssiCommand::Cancel { .. })
        ));
        let update = w.ussd.interrupt_at(A, at(5)).unwrap();
        w.ims_ussd.withdraw_owner(A);
        w.ussd_update(A, update);
        assert_eq!(w.completed.len(), 2);
        for (c, serial) in w.completed.iter().zip([11, 12]) {
            assert_eq!(c.owner, A);
            assert_eq!(c.serial, serial);
            assert!(matches!(&c.result, Err(Error::WrongState)));
        }
        assert!(w.ussd.pending().is_none() && w.ussd.active().is_none());
        assert!(w.ussd.cleanup_due().is_none() && w.ims_ussd.cleanup.is_none());
        assert!(w.ussd.uncertain().is_none() && !w.ussd.ussi_selected());
        assert_eq!(w.ussd.properties(A.slot).state, ussd::Phase::Idle);
        let next = Binding {
            generation: A.generation + 1,
            ..A
        };
        w.ussd.bind(next).unwrap();
        assert!(matches!(
            receive(&mut w, &terminal(11), 6),
            Err(Error::Stale)
        ));
        assert!(matches!(receive(&mut w, &lost(), 6), Err(Error::Stale)));
        assert!(matches!(w.ussd.interrupt_at(A, at(6)), Err(Error::Stale)));
        assert_eq!(w.completed.len(), 2);
        assert_eq!(w.ussd.binding(A.slot), Some(next));
        assert!(w.ims_journal.idle());
    }

    #[test]
    fn withdrawal_clears_the_queued_cancel_and_all_old_ready_epochs_only() {
        let mut w = active();
        let b = backend();
        w.ims_ussd.capture(sample(), &b, LINK, at(3)).unwrap();
        w.ims_ussd.accepted = Some((LINK, ussd::Mode::Online));
        let staged = Link {
            epoch: EPOCH + 1,
            ..LINK
        };
        w.ims_ussd.ready = Some((staged, COOKIE + 1, ussd::Mode::Exempt));
        let mut update = w.ussd.before_sec(at(30003)).unwrap();
        let cleanup = update.cleanup.take().unwrap();
        w.ussd_update(A, update);
        w.ims_ussd_schedule(cleanup, at(30003)).unwrap();
        w.ims_ussd.withdraw_owner(B);
        assert!(w.ims_ussd.cleanup.is_some() && w.ims_ussd.ready.is_some());
        assert!(w.ims_ussd.accepted.is_some() && w.ims_ussd.sample.is_some());
        let u = w.ussd.interrupt_at(A, at(30004)).unwrap();
        w.ims_ussd.withdraw_owner(A);
        w.ussd_update(A, u);
        assert!(w.ims_ussd.is_retired(LINK) && w.ims_ussd.is_retired(staged));
        assert!(w.ims_ussd.cleanup.is_none() && w.ussd.cleanup_due().is_none());
        assert!(w.ims_ussd.sample.is_none() && w.ims_ussd.latest.is_none());
        assert!(w.ims_ussd.accepted.is_none() && w.ims_ussd.ready.is_none());
        w.flush_ussi_cleanup(&b, at(30005)).unwrap();
        assert_eq!(w.completed.len(), 1);
        assert!(w.ims_journal.idle());
        let successor = Link {
            owner: Binding {
                generation: A.generation + 1,
                ..A
            },
            ..LINK
        };
        w.ims_ussd.ready = Some((successor, COOKIE, ussd::Mode::Online));
        w.ims_ussd.withdraw_owner(A);
        assert!(w
            .ims_ussd
            .ready
            .is_some_and(|(link, _, _)| link == successor));
    }

    #[test]
    fn timer_does_not_send_cancel_to_a_successor() {
        let mut w = active();
        let mut b = backend();
        let mut update = w.ussd.before_sec(at(30003)).unwrap();
        let cleanup = update.cleanup.take().unwrap();
        w.ussd_update(A, update);
        w.ims_ussd_schedule(cleanup, at(30003)).unwrap();
        b.update_line(Line {
            owner: Binding {
                generation: 10,
                ..A
            },
            state: LineState::Home,
        })
        .unwrap();
        w.flush_ussi_cleanup(&b, at(30004)).unwrap();
        assert!(w.ussd.cleanup_due().is_none() && w.ims_ussd.cleanup.is_none());
        assert_eq!(w.completed.len(), 1);
        assert!(
            matches!(&w.completed[0].result,Ok(Response::UssdFailure(v)) if v=="USSD: no answer from the network")
        );
        assert!(matches!(
            w.ims_ussd_event(&mut b, &terminal(11)),
            Err(Error::Stale)
        ));
    }

    #[test]
    fn native_dispatch_loses_selection_without_a_worker_and_never_tries_cs() {
        let mut w = selected();
        let b = backend();
        assert_eq!(w.ims_ussd_sample(&b, sample()), Err(Error::Stale));
        assert!(matches!(
            w.request_ussd(&b, A, 11, false, &super::super::Op::Initiate("*00#".into())),
            Err(Error::WrongState)
        ));
        assert!(w.ussd.pending().is_none() && !w.ussd.ussi_selected());
        assert!(w.session.is_none() && w.completed.is_empty() && w.ims_journal.idle());
    }

    #[test]
    fn sec_refusal_after_worker_loss_cannot_reconstitute_the_registration() {
        let mut w = Work::new(None);
        w.ussd = synthetic::pair();
        synthetic::ready(&mut w.ussd);
        w.ims_ussd.link = Some(LINK);
        w.ims_ussd.sample = Some(sample());
        let mut cs = Memory::default();
        synthetic::begin(&mut w.ussd, &mut cs, A);
        w.ims_ussd_sec(A, at(10)).unwrap();
        let batch = w.ussd.poll_at(at(10), Ok(synthetic::MODEM_REFUSAL));
        assert_eq!(batch.fault, None);
        assert!(w.ussd.ims_epoch().is_none() && !w.ussd.ussi_selected());
        assert!(w.ims_ussd.is_retired(LINK));
        assert!(cs.commands.is_empty() && cs.frames.len() == 1);
    }

    fn entered() -> (
        super::super::ims_journal::Journal,
        crate::transport::Attempt,
        rt::Attempt,
    ) {
        use ims_pump::Journal as _;
        let mut j = super::super::ims_journal::Journal::default();
        let marker = crate::transport::Attempt::fixture(TAG + 11, A, 11, 0);
        let a = rt::Attempt {
            binding: A,
            serial: 11,
            kind: rt::Kind::Ussi,
        };
        j.bind(11, marker).unwrap();
        j.admit(a).unwrap();
        (j, marker, a)
    }

    #[test]
    fn post_admission_prewrite_rejection_retires_only_the_bound_marker() {
        use ims_pump::Journal as _;
        let (mut j, marker, a) = entered();
        assert!(matches!(
            finish_submission(&mut j, 11, marker, Err(Error::WrongState)),
            Err(Error::InProgress)
        ));
        assert!(j.holds(A));
        j.finish(a, Err(Error::WrongState));
        assert!(matches!(
            finish_submission(&mut j, 12, marker, Err(Error::WrongState)),
            Err(Error::Stale)
        ));
        assert!(j.holds(A));
        let result = finish_submission(&mut j, 11, marker, Err(Error::WrongState));
        assert!(matches!(result, Err(Error::WrongState)));
        assert!(j.idle() && !j.holds(A));
        let mut w = selected();
        let update = issue(&mut w, Request::Initiate("*00#"), 11, 3, result);
        assert!(matches!(
            update.completed.unwrap().result,
            Err(ussd::Failure::ControlUnavailable)
        ));
        assert!(w.ussd.uncertain().is_none() && w.ussd.active().is_none());
        assert_eq!(j.bind(11, marker), Err(Error::Stale));
    }

    #[test]
    fn missing_mismatched_and_unknown_completion_never_release_the_marker() {
        use ims_pump::Journal as _;
        for case in 0..4 {
            let (mut j, marker, a) = entered();
            let mut r = receipt(11);
            if case == 1 {
                r.delivery = rt::Delivery::Unknown
            }
            j.finish(a, Ok(Some(r)));
            if case != 2 {
                j.complete(ims_adapter::Completion {
                    worker_epoch: LINK.worker,
                    operation: rt::Operation::Pipe(r.key),
                    serial: Some(if case == 3 { 12 } else { 11 }),
                    result: ims_adapter::ResultOf::Pipe(r.delivery),
                });
            }
            j.doubts(&[]);
            let result = finish_submission(&mut j, 11, marker, Ok(r)).unwrap();
            let mut w = selected();
            let update = issue(&mut w, Request::Initiate("*00#"), 11, 3, Ok(result));
            if case == 0 {
                assert!(
                    j.idle()
                        && result.delivery == rt::Delivery::Written
                        && update.completed.is_none()
                );
                assert_eq!(w.ussd.active().unwrap().io_serial, Some(marker.tag));
            } else {
                assert!(j.holds(A) && result.delivery == rt::Delivery::Unknown);
                assert!(matches!(
                    update.completed.unwrap().result,
                    Err(ussd::Failure::Unknown)
                ));
                assert_eq!(w.ussd.fence().unwrap().io_serial, Some(marker.tag));
                assert!(j.cancel_unissued(11, marker).is_err());
                assert_eq!(
                    j.bind(
                        12,
                        crate::transport::Attempt::fixture(marker.tag + 1, A, 12, 0)
                    ),
                    Err(Error::InProgress)
                );
            }
        }
    }
}
