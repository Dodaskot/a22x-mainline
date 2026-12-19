//! Caller-owned CP handoff and single-use voice fallback policy.
//! Never accesses a device, process, clock, file, bus or network.
#![forbid(unsafe_code)]
pub use a22x_ims_service as service;
pub use service::{
    client,
    dispatch::{self, cp},
    Binding, Error, Input, Key, Notice, NoticeKind, Operation, Outcome, Output,
};
pub mod fallback;
mod transport;
use transport::Flight;
pub use transport::{Completion, Effect, Registration, Reservation, Step, Submission, Timer};

/// One per immutable subscription generation. The Service and Dispatcher
/// remain the only owners of CP plans, verdict parsing and protocol timers.
pub struct Control {
    owner: Binding,
    now_ns: u64,
    last_serial: u64,
    flight: Option<Flight>,
    retired: Option<transport::History>,
    blocked: Option<Step>,
    gate: fallback::Gate,
    published: bool,
    confirmed: bool,
    stopping: bool,
    revoked: bool,
    lease: Option<client::Lease>,
}

impl Control {
    pub fn new(binding: Binding) -> Result<Self, Error> {
        if binding.generation == 0 {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            owner: binding,
            now_ns: 0,
            last_serial: 0,
            flight: None,
            retired: None,
            blocked: None,
            gate: fallback::Gate::default(),
            published: false,
            confirmed: false,
            stopping: false,
            revoked: false,
            lease: None,
        })
    }

    pub fn binding(&self) -> Binding {
        self.owner
    }

    fn check(&self, binding: Binding) -> Result<(), Error> {
        if binding == self.owner {
            Ok(())
        } else {
            Err(Error::Stale)
        }
    }

    fn clock(&self, now_ns: u64) -> Result<(), Error> {
        if now_ns < self.now_ns {
            Err(Error::Stale)
        } else {
            Ok(())
        }
    }

    /// Worker publication and CP acceptance are independent observations.
    pub fn registered(&self) -> bool {
        self.published && self.confirmed && !self.stopping && self.blocked.is_none()
    }

    pub fn published(&self) -> bool {
        self.published
    }
    pub fn confirmed(&self) -> bool {
        self.confirmed
    }
    pub fn lease(&self) -> Option<client::Lease> {
        self.lease
    }
    pub fn uncertain(&self) -> Option<Step> {
        self.blocked
    }

    /// Local drain only. Also check Service::drained and unresolved service
    /// operations before replacing a generation.
    pub fn drained(&self) -> bool {
        self.flight.is_none() && self.blocked.is_none() && self.lease.is_none()
    }

    /// Plan an orderly close. A final CP cleanup may still follow Exited.
    pub fn stop(&mut self, binding: Binding) -> Result<(), Error> {
        self.check(binding)?;
        self.stopping = true;
        self.published = false;
        self.gate.close();
        Ok(())
    }

    /// Observe public notifications before passing the same notice to the
    /// voice, USSI or lease owner. Use accept for owned CP actions.
    pub fn observe(&mut self, notice: &Notice) -> Result<(), Error> {
        self.check(notice.binding)?;
        use service::EventKind as Event;
        match &notice.kind {
            NoticeKind::Publish(Event::Registered) => self.published = !self.stopping,
            NoticeKind::Withdraw(Event::Unregistered(_)) => self.published = false,
            NoticeKind::Withdraw(Event::Fault(_) | Event::Exited { planned: false, .. }) => {
                self.interrupt(notice.binding)?;
            }
            NoticeKind::Withdraw(Event::Exited { planned: true, .. }) => {
                self.stop(notice.binding)?
            }
            NoticeKind::Voice(Event::Outgoing { dial, event }) => {
                if *dial == 0
                    || (matches!(event, client::CallEvent::Fallback(_))
                        && notice.serial != Some(*dial))
                {
                    return Err(Error::Stale);
                }
                self.gate.observe(*dial, event);
            }
            NoticeKind::Voice(Event::Incoming(_) | Event::Active) => self.gate.announced(),
            NoticeKind::Voice(Event::Ended(_)) => self.gate.ended(),
            NoticeKind::Voice(Event::Leg { .. }) => self.gate.close(),
            NoticeKind::Voice(Event::MultiDone) => {
                self.gate.close();
                self.gate.ended();
            }
            NoticeKind::Action(Output::SdpVersion {
                binding, dialog, ..
            }) => {
                self.check(*binding)?;
                // Dispatcher releases the current dialog's SDP version on
                // unannounced termination as well as on group handoff.
                self.gate.released_sdp(*dialog);
            }
            NoticeKind::Action(Output::Lease { binding, lease }) => {
                self.check(*binding)?;
                if self.revoked && *lease != client::Lease::Release {
                    return Err(Error::WrongState);
                }
                self.lease = (*lease != client::Lease::Release).then_some(*lease);
            }
            NoticeKind::Action(Output::Declined(f)) => {
                self.check(f.key.binding)?;
                if notice.operation != Some(Operation::Dispatch(f.key)) {
                    return Err(Error::Stale);
                }
                if f.source == dispatch::Source::Control {
                    self.declined(f.key, f.uncertain)?;
                }
                if f.uncertain {
                    self.interrupt(notice.binding)?;
                }
            }
            NoticeKind::Receipt(r) if r.delivery == service::Delivery::Unknown => {
                self.check(r.key.binding)?;
                self.interrupt(notice.binding)?;
            }
            NoticeKind::Action(Output::Cp(_) | Output::ControlReceipt { .. }) => {
                return Err(Error::InvalidArgs)
            }
            _ => {}
        }
        Ok(())
    }

    /// The caller supplies both the candidate from its matched object and
    /// fresh route evidence. Rejecting that candidate consumes its offer too.
    pub fn fallback(
        &mut self,
        candidate: fallback::Candidate,
        mut route: fallback::Route,
    ) -> Result<fallback::Decision, Error> {
        self.check(candidate.binding)?;
        route.uncertain |= self.blocked.is_some() || self.revoked;
        route.stopping |= self.stopping;
        self.gate.decide(candidate, route)
    }
}
