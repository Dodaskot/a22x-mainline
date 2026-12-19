use crate::{
    ims, Availability, Binding, Clock, Error, Event, Result, Route, Slot, State, Update, UssiEvent,
};

/// Fresh external observations, owned by MM. A worker reporting Ready
/// cannot infer LTE, a connected bearer or the absence of another call.
#[derive(Default, Clone, Copy)]
pub struct Policy {
    pub present: bool,
    pub enabled: bool,
    pub stopping: bool,
    pub pending_end: bool,
    pub in_call: bool,
    pub connected: bool,
    pub switching: bool,
    pub act: Option<u32>,
}

/// One IMS registration epoch, independent from the SIM generation.
/// This snapshot carries no dial string, network response or SIM data.
#[derive(Clone, Copy)]
pub struct Registration {
    pub owner: Binding,
    pub epoch: u64,
    pub availability: Availability,
}

impl Registration {
    pub fn from_service(service: &ims::Service, owner: Binding, policy: Policy) -> Option<Self> {
        if owner.slot != Slot::One
            || service.binding(owner.slot) != Some(owner)
            || !service.registered(owner)
            || !service.ready(owner)
            || !policy.present
            || !policy.enabled
            || policy.stopping
            || policy.pending_end
            || service.uncertain(owner.slot).is_some()
        {
            return None;
        }
        Some(Self {
            owner,
            epoch: service.epoch(owner)?,
            availability: Availability {
                registered: true,
                worker_available: true,
                in_call: policy.in_call || service.owns_voice(owner),
                connected: policy.connected,
                switching: policy.switching,
                // A transiently stale radio sample blocks Start and Reply
                // without retiring the current registration epoch.
                act: policy.act.filter(|_| service.usable(owner)),
            },
        })
    }
}

impl State {
    pub fn ims_epoch(&self) -> Option<u64> {
        self.epoch
    }

    /// Refresh from MM's existing worker service without retaining a
    /// borrow across dispatch or allocating a second pipe.
    pub fn refresh_ims(
        &mut self,
        owner: Binding,
        now: Clock,
        service: &ims::Service,
        policy: Policy,
    ) -> Result<Update> {
        self.registration_at(
            owner,
            now,
            Registration::from_service(service, owner, policy),
        )
    }

    /// Refresh before a request and before the evidence pair. A replacement
    /// revokes selection and terminates an owned IMS dialogue locally first.
    pub fn registration_at(
        &mut self,
        owner: Binding,
        now: Clock,
        current: Option<Registration>,
    ) -> Result<Update> {
        self.require(owner)?;
        if owner.slot != Slot::One {
            return Err(Error::Unsupported);
        }
        self.sample(now)?;
        if let Some(reg) = current {
            if reg.owner != owner
                || reg.epoch == 0
                || reg.epoch < self.previous_epoch
                || (self.epoch.is_none() && reg.epoch == self.previous_epoch)
            {
                return Err(Error::Stale);
            }
        }
        let current =
            current.filter(|r| r.availability.registered && r.availability.worker_available);
        let mut update = Update::default();
        if self.epoch.is_some() && self.epoch != current.map(|reg| reg.epoch) {
            update = self.observe_at(owner, now, Event::RegistrationEnded)?;
        }
        if let Some(reg) = current {
            self.epoch = Some(reg.epoch);
            self.previous_epoch = reg.epoch;
            self.core.availability(owner, reg.availability)?;
        }
        Ok(update)
    }

    /// Consume only USSI or a registration withdrawal for the matching
    /// epoch. The owner routes other IMS families separately. Production
    /// notices are correlated using their external journal tag, never the
    /// worker's internal pipe number.
    pub fn ims_notice_at(&mut self, epoch: u64, now: Clock, notice: ims::Notice) -> Result<Update> {
        let owner = notice.binding;
        self.require(owner)?;
        if owner.slot != Slot::One || self.epoch != Some(epoch) {
            return Err(Error::Stale);
        }
        // Unregistered is a registration-wide notification. A receipt
        // belonging to a single operation cannot withdraw this generation.
        if notice.operation.is_some()
            || (notice.serial.is_some()
                && matches!(
                    notice.kind,
                    ims::NoticeKind::Withdraw(ims::EventKind::Unregistered(_))
                ))
        {
            return Err(Error::Protocol);
        }
        match notice.kind {
            ims::NoticeKind::Ussi(event) => {
                if matches!(event, UssiEvent::Ready { .. }) {
                    if notice.serial.is_some() {
                        return Err(Error::Protocol);
                    }
                } else {
                    let a = self
                        .active
                        .filter(|a| a.owner == owner && a.route == Route::Ussi { epoch })
                        .ok_or(Error::Stale)?;
                    if notice.serial != Some(a.io_serial.unwrap_or(a.serial)) {
                        return Err(Error::Stale);
                    }
                }
                self.apply(owner, now, Event::Ussi(event))
            }
            ims::NoticeKind::Withdraw(
                ims::EventKind::Unregistered(_)
                | ims::EventKind::Fault(_)
                | ims::EventKind::Exited { .. },
            ) => self.observe_at(owner, now, Event::RegistrationEnded),
            _ => Err(Error::Unsupported),
        }
    }
}
