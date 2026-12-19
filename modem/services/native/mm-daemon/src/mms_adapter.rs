//! Attach one Controller to incoming::Receiver alongside its existing Inbox.
//! Pass Inbox::existing() in the driver's Request. Immediately apply the
//! actions from check/observe/interrupt, including Rejection::actions, before
//! retiring a Binding. Only C exports state().staged(token) and reports the
//! outcome via Event::Exported. A poll already applies its own local actions.
//! In Receiver::advance pass current.is_some() and the existing disk serial
//! callback to poll. Match its completion against (request.owner, disk_tag,
//! request.id) via complete before the next poll. Include deadline_ns() in
//! Receiver::wait and check registration on line changes and expiry.
//! On a fatal poll error stop publication and retire the owner, never replay.
#[path = "mms_presence.rs"]
mod presence;
#[path = "mms_registration.rs"]
mod registration;
#[cfg(test)]
pub(crate) use presence::tests::{pending, published};

use a22x_inbox_service::{Backend, Binding, Clock, Completion, Error, Id, Inbox, Result, Slot};
use a22x_mms_service::{
    Action, DriverRequest, Event, Intent, Registration, Rejection, Request, Service, State,
    Unavailable,
};
use registration::registered;

#[derive(Default)]
#[must_use]
pub(crate) struct Update {
    pub(crate) inbox: a22x_inbox_service::Update,
    /// Ordered bearer effects only. Publish was consumed by the local Inbox.
    pub(crate) actions: Vec<Action>,
}

#[derive(Default)]
pub(crate) struct Controller {
    service: Service,
    // Data disconnect and MM publication share the event loop, but only
    // the latter has the mutable Backend needed to withdraw the Inbox.
    pending_reset: Option<Intent>,
    // Messages only. The CB owner keeps its own watcher and desktop helper.
    notifications: a22x_mm_notification::Controller,
    admitted: bool,
    receipt: Option<Completion>,
    uncertain: bool,
}

impl Controller {
    /// Receiver is attached before MM claims its name. Do not arm the port
    /// until the selected writer has verified the claim in the receive loop.
    pub(crate) fn admit_notifications(
        &mut self,
        verify: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        if self.uncertain {
            return Err(Error::Aborted);
        }
        if !self.admitted {
            verify().inspect_err(|_| self.uncertain = true)?;
            self.notifications.set_desktop(true);
            self.admitted = true;
        }
        Ok(())
    }

    pub(crate) fn retire_notifications(&mut self, owner: Binding) -> Result<()> {
        self.notifications.interrupt(owner)
    }

    pub(crate) fn notification(
        &mut self,
        backend: &Backend,
        inbox: &Inbox,
        change: a22x_mm_notification::Change,
        now_ns: u64,
        verify: impl FnOnce(Binding) -> bool,
    ) -> Result<Option<a22x_mm_notification::Message>> {
        self.notifications
            .change(backend, inbox, Some(&self.service), change, now_ns, verify)
    }

    pub(crate) fn state(&self) -> &State {
        self.service.state()
    }

    pub(crate) fn deadline_ns(&self) -> Option<u64> {
        self.service.deadline_ns()
    }

    pub(crate) fn uncertain(&self) -> bool {
        self.uncertain
    }

    pub(crate) fn prepare(
        &mut self,
        owner: Binding,
        serial: u64,
        now_ns: u64,
        request: Request<'_>,
    ) -> std::result::Result<Intent, Unavailable> {
        if self.uncertain || self.receipt.is_some() || self.pending_reset.is_some() {
            return Err(Unavailable::NotReady);
        }
        self.service.prepare(owner, serial, now_ns, request)
    }

    pub(crate) fn observe(
        &mut self,
        owner: Binding,
        now_ns: u64,
        event: Event<'_>,
    ) -> std::result::Result<Vec<Action>, Rejection> {
        if self.pending_reset.is_some() {
            return Err(Rejection {
                reason: Unavailable::StaleRequest,
                actions: Vec::new(),
            });
        }
        if self.uncertain {
            return Err(Rejection {
                reason: Unavailable::NotReady,
                actions: self.interrupt(owner),
            });
        }
        self.service.observe(owner, now_ns, event)
    }

    #[must_use]
    pub(crate) fn check(
        &mut self,
        owner: Binding,
        now_ns: u64,
        registration: Registration<'_>,
    ) -> Vec<Action> {
        // A scheduled disconnect owns this intent until the publication
        // barrier or an explicit interruption of the original card.
        if self.reset_pending() {
            return Vec::new();
        }
        self.service.check(owner, now_ns, registration)
    }

    #[must_use]
    pub(crate) fn interrupt(&mut self, owner: Binding) -> Vec<Action> {
        self.service.interrupt(owner)
    }

    /// The caller still owns the public export, property changes and signals.
    /// A withdrawal addresses the old owner even during generation rollover.
    pub(crate) fn apply(
        &mut self,
        backend: &mut Backend,
        inbox: &mut Inbox,
        actions: Vec<Action>,
    ) -> Result<Update> {
        let line = backend.line(Slot::One);
        let mut update = Update::default();
        for action in actions {
            match &action {
                Action::Withdraw { owner } => {
                    if owner.slot != Slot::One || owner.generation > line.owner.generation {
                        return Err(Error::Stale);
                    }
                    // Inbox::interrupt retires mappings on a lost generation.
                    // Never address its successor's live objects.
                    if *owner == line.owner && line.state.unlocked() {
                        if self.state().published().is_some() {
                            return Err(Error::Stale);
                        }
                        match inbox.withdraw_mms(backend, *owner).and_then(|u| {
                            self.notifications.observe(backend, inbox, &u)?;
                            Ok(u)
                        }) {
                            Ok(u) => update.inbox.removed.extend(u.removed),
                            Err(e) => {
                                self.uncertain = true;
                                return Err(e);
                            }
                        }
                    }
                }
                Action::Export { owner, token }
                    if *owner == line.owner
                        && line.state.registered()
                        && self.state().staged(*token).is_some() => {}
                Action::Refresh { owner } | Action::Advertise { owner }
                    if *owner == line.owner
                        && line.state.registered()
                        && self
                            .state()
                            .context()
                            .is_some_and(|c| c.request.binding() == *owner) => {}
                // Only finish can supply a binary message for publication.
                Action::Publish { .. } => return Err(Error::Protocol),
                _ => return Err(Error::Stale),
            }
            update.actions.push(action);
        }
        Ok(update)
    }

    /// Match both the worker's immutable response and Receiver.current.
    /// A refusal is still a valid reply, but cannot release any file IDs.
    pub(crate) fn complete(
        &mut self,
        reply: &Completion,
        owner: Binding,
        serial: u64,
        id: Id,
    ) -> Result<()> {
        if self.uncertain
            || (reply.owner, reply.serial, reply.id) != (owner, serial, id)
            || self.receipt.take().is_none_or(|r| {
                (r.owner, r.serial, r.id) != (owner, serial, id)
                    || r.result != reply.result
                    || r.files != reply.files
            })
        {
            self.uncertain = true;
            return Err(Error::Protocol);
        }
        if reply.owner.slot == Slot::One && reply.result.is_ok() {
            self.service.forget(&reply.files);
        } else if reply.result == Err(Error::Aborted) {
            self.uncertain = true;
        }
        Ok(())
    }

    pub(crate) fn poll(
        &mut self,
        backend: &mut Backend,
        inbox: &mut Inbox,
        clock: Clock,
        registration: Option<Registration<'_>>,
        deleting: bool,
        serials: &mut impl FnMut() -> u64,
    ) -> Result<Update> {
        if self.uncertain || !self.admitted {
            return Err(Error::Aborted);
        }
        if self.receipt.is_some() || self.pending_reset.is_some() {
            return Err(Error::InProgress);
        }
        let line = backend.line(Slot::One);
        let owner = line.owner;
        let now_ns = clock.boottime_ns;
        let registration = registration
            .filter(|r| registered(line.state, *r))
            .unwrap_or_default();
        let changes = self.check(owner, now_ns, registration);
        let mut update = self.apply(backend, inbox, changes)?;
        let route = self.state().intent().is_some_and(|i| i.binding() == owner);
        let scanned = inbox.poll_with(backend, clock, serials, &mut |binding, record| {
            // D18 also consults the collector after a reset. It recognizes
            // only unchanged held pushes then, never a new message.
            if binding == owner {
                self.service.accept(binding, record)
            } else {
                Ok(false)
            }
        });
        let result = scanned.and_then(|mut incoming| {
            // Only a new Inbox receipt can grant an ordinary arrival. Never
            // seed this table from inventory, an object list or history.
            self.notifications.observe(backend, inbox, &incoming)?;
            incoming.removed.extend(update.inbox.removed);
            update.inbox = incoming;
            if let Some(reply) = &update.inbox.completion {
                if !deleting {
                    return Err(Error::Protocol);
                }
                // Opaque IDs only, never retain a second copy of the records.
                self.receipt = Some(Completion {
                    owner: reply.owner,
                    serial: reply.serial,
                    id: reply.id,
                    files: reply.files.clone(),
                    result: reply.result,
                });
            }
            if deleting || inbox.busy() || !route || self.state().context().is_none() {
                return Ok(update);
            }
            let actions = self
                .service
                .finish(owner, now_ns, registration, &inbox.held(owner))?;
            for action in actions {
                if let Action::Publish { owner: target, .. } = &action {
                    if *target != owner || backend.line(Slot::One) != line {
                        return Err(Error::Stale);
                    }
                    let id = self.notifications.publish_mms(
                        backend,
                        inbox,
                        &mut self.service,
                        now_ns,
                        action,
                    )?;
                    update.inbox.added.push(id);
                } else {
                    let change = self.apply(backend, inbox, vec![action])?;
                    update.inbox.removed.extend(change.inbox.removed);
                    update.actions.extend(change.actions);
                }
            }
            Ok(update)
        });
        if result.is_err() {
            // An incomplete scan or a partial publication cannot be replayed.
            // Revoke any binary objects while this generation is still bound.
            self.uncertain = true;
            let actions = self.interrupt(owner);
            let _ = self.apply(backend, inbox, actions)?;
        }
        result
    }
}

/// A validated owner can stage only a route from a real Inbox snapshot.
/// Neither a public Connect nor user-supplied APN fields can create an Intent.
impl Controller {
    pub(crate) fn begin(
        &mut self,
        backend: &Backend,
        inbox: &Inbox,
        serial: u64,
        now_ns: u64,
        driver: DriverRequest<'_>,
    ) -> std::result::Result<Intent, Unavailable> {
        if self.uncertain || self.receipt.is_some() || self.pending_reset.is_some() {
            return Err(Unavailable::NotReady);
        }
        let line = backend.line(Slot::One);
        if !registered(line.state, driver.registration) {
            return Err(Unavailable::SimUnavailable);
        }
        self.service.begin(line.owner, serial, now_ns, driver, || {
            (!inbox.busy()).then(|| inbox.existing())
        })
    }

    /// Rejected observations can revoke a previous export. Apply those to
    /// the same Inbox, and leave the caller responsible for the public effects.
    pub(crate) fn event(
        &mut self,
        backend: &mut Backend,
        inbox: &mut Inbox,
        owner: Binding,
        now_ns: u64,
        event: Event<'_>,
    ) -> Result<(Update, Option<Unavailable>)> {
        let event = match registration::current(backend.line(Slot::One), owner, event) {
            Ok(event) => event,
            Err(reason) => return Ok((Update::default(), Some(reason))),
        };
        let (actions, refusal) = match self.observe(owner, now_ns, event) {
            Ok(actions) => (actions, None),
            Err(rejection) => (rejection.actions, Some(rejection.reason)),
        };
        Ok((self.apply(backend, inbox, actions)?, refusal))
    }
}
