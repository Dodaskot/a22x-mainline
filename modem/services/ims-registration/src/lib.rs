//! Single-owner side of the IMS registration ports. One instance per Binding.
//! All inputs are caller-supplied public fields. No I/O, ambient clock,
//! credentials, packet materialization, logging or autonomous retries.
#![forbid(unsafe_code)]

use a22x_ims_service as service;
pub use composition::{dispatch, inbound, ProfileView};
use dispatch::{
    adapters::sip,
    client::{Kind, ResultOf, Session, SECOND},
    Binding, Error, Feedback, Input, Key, Outcome, Output, Ticket, Transmission,
};
pub use metadata::{EndpointFields, Leg, Path, Profile, View};
use metadata::{Prepared, Snapshot};
pub use sip::Route;

mod admission;
mod candidate;
pub use candidate::{ClientRefs, EndpointRefs, OfferPort, RefreshOffer, RegistrationState};
mod lifecycle;
pub use lifecycle::{
    read_timeout, wait_ns, ExchangeState, RefreshCompletion, RefreshEnd, RefreshOwner, RefreshWait,
};
mod closing;
mod register;
pub use register::{on_lte, RegisterError, RegisterInput, RegisterProgress};
mod exchange;
mod request;
mod routes;
pub mod timing;
pub use request::{
    Attempt, ReadSource, ReadStep, Request, RequestEvent, RequestKind, RequestPort, RequestState,
    Turn,
};

pub use exchange::{Handoff, Initial, Submission};
pub use routes::{outgoing, pending_ready, Channel, Incoming, Reader, Target};

struct Active {
    snapshot: Snapshot,
    since_ns: u64,
    grant_flags: Option<(bool, bool)>,
    client_port: u16,
    sequence: u32,
    refs: Option<EndpointRefs>,
    home: Box<str>,
    routes: sip::Routes<Binding>,
    retired: Vec<(u64, u64)>,
}

struct Exchange {
    prepared: Prepared,
    sequence: u32,
    previous_sequence: u32,
    requested: u32,
    offer: Option<RefreshOffer>,
    first_proxy: Option<u64>,
    next_client: u16,
    home: Option<Box<str>>,
    selected: Option<Path>,
    attempt: u8,
    endpoint: Option<exchange::Endpoint>,
    phase: Phase,
}

#[derive(Clone, Copy)]
enum Phase {
    Ready,
    Awaiting { key: Key, deadline_ns: u64 },
    Watching,
    Handoff { key: Key, deadline_ns: u64 },
}

pub struct Registration {
    owner: Binding,
    now: u64,
    last_key: u64,
    last_pipe: u64,
    last_ticket: u64,
    active: Option<Active>,
    exchange: Option<Exchange>,
    completion: Option<lifecycle::Finished>,
    withdrawn: Option<closing::Withdrawn>,
    stopped: bool,
    uncertain: Option<Key>,
}

impl Registration {
    pub fn new(binding: Binding) -> Result<Self, Error> {
        if binding.generation == 0 {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            owner: binding,
            now: 0,
            last_key: 0,
            last_pipe: 0,
            last_ticket: 0,
            active: None,
            exchange: None,
            completion: None,
            withdrawn: None,
            stopped: false,
            uncertain: None,
        })
    }

    pub fn binding(&self) -> Binding {
        self.owner
    }

    pub fn ticket(&self) -> Option<Ticket> {
        self.exchange.as_ref().map(|x| x.prepared.ticket())
    }

    pub fn epoch(&self) -> Option<u64> {
        self.active.as_ref().map(|a| a.snapshot.epoch())
    }

    pub fn uncertain(&self) -> Option<Key> {
        self.uncertain
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    fn check(&self, owner: Binding, now_ns: u64) -> Result<(), Error> {
        if owner != self.owner || now_ns < self.now {
            return Err(Error::Stale);
        }
        if self.stopped {
            return Err(Error::Aborted);
        }
        Ok(())
    }

    /// Expire retired paths after sleep. The active snapshot remains private
    /// after expiry to allow an explicit withdrawal of precisely this binding.
    pub fn advance(&mut self, binding: Binding, now_ns: u64) -> Result<(), Error> {
        self.advance_with_release(binding, now_ns, |_| {})
    }

    /// Report retired IDs in the order they were held. The caller owns path
    /// cleanup. No current path or tentative replacement is released here.
    pub fn advance_with_release(
        &mut self,
        binding: Binding,
        now_ns: u64,
        mut release: impl FnMut(u64),
    ) -> Result<(), Error> {
        self.check(binding, now_ns)?;
        self.now = now_ns;
        if let Some(a) = &mut self.active {
            a.routes.expire(binding, now_ns).map_err(|_| Error::Stale)?;
            a.retired.retain(|&(path, end)| {
                if end <= now_ns {
                    release(path);
                }
                end > now_ns
            });
        }
        Ok(())
    }

    /// Local time limits. Dispatcher::deadline_ns owns the REGISTER timers,
    /// reg-event retransmissions and all service-level operation deadlines.
    pub fn deadline_ns(&self) -> Option<u64> {
        let local = self.active.as_ref().and_then(|a| {
            let until = a.snapshot.until_ns();
            a.retired
                .iter()
                .map(|&(_, t)| t)
                .chain((until > self.now).then_some(until))
                .min()
        });
        let exchange = match self.exchange.as_ref().map(|x| x.phase) {
            Some(Phase::Awaiting { deadline_ns, .. } | Phase::Handoff { deadline_ns, .. }) => {
                Some(deadline_ns)
            }
            _ => None,
        };
        local.into_iter().chain(exchange).min()
    }

    /// The caller merges this wait with any tighter external timer. Pending
    /// handoffs may be polled every 50 ms, never beyond their hard deadline.
    pub fn read_timeout_ns(
        &self,
        now_ns: u64,
        budget_ns: u64,
        external_deadline_ns: Option<u64>,
    ) -> Result<u64, Error> {
        self.check(self.owner, now_ns)?;
        let budget = if matches!(
            self.exchange.as_ref().map(|x| x.phase),
            Some(Phase::Handoff { .. })
        ) {
            budget_ns.min(50_000_000)
        } else {
            budget_ns
        };
        Ok(wait_ns(
            now_ns,
            budget,
            external_deadline_ns.map_or(RefreshWait::Idle, RefreshWait::Due),
            false,
            self.deadline_ns(),
        ))
    }

    pub fn view(
        &self,
        binding: Binding,
        epoch: u64,
        session: Session,
        now_ns: u64,
    ) -> Result<View<'_>, Error> {
        self.check(binding, now_ns)?;
        self.active
            .as_ref()
            .ok_or(Error::WrongState)?
            .snapshot
            .view(binding, epoch, session, now_ns)
    }

    /// Available once the exact REGISTER response has been accepted. The owner
    /// separately supplies its CP-confirmed availability to the shared ports.
    pub fn profile(
        &self,
        binding: Binding,
        epoch: u64,
        session: Session,
        now_ns: u64,
    ) -> Result<ProfileView<'_>, Error> {
        self.accepted_profile(binding, epoch, session, now_ns)
            .map(|(_, view)| view)
    }

    /// The ticket and fields come from the same accepted response. Neither
    /// a pending exchange nor consumption of its sequence advances this
    /// ticket. Two different grants can have exactly the same expiry.
    pub fn accepted_profile(
        &self,
        binding: Binding,
        epoch: u64,
        session: Session,
        now_ns: u64,
    ) -> Result<(Ticket, ProfileView<'_>), Error> {
        let view = self.view(binding, epoch, session, now_ns)?;
        let active = self.active.as_ref().ok_or(Error::WrongState)?;
        let profile = ProfileView {
            binding,
            epoch,
            registration: view.registration_fields(),
            ps: view.endpoint_fields().ps,
            policy: active.snapshot.policy(),
            until_ns: active.snapshot.until_ns(),
            home: &active.home,
        };
        Ok((active.snapshot.ticket(), profile))
    }

    /// Last phase of a normal epoch drain. A later Initial needs a newer ticket.
    pub fn close(&mut self, binding: Binding, epoch: u64) -> Result<(), Error> {
        self.check(binding, self.now)?;
        // The legacy owner releases its own resources. close_ims delivers
        // the exact withdrawn path IDs when the owner delegates release.
        if self.withdrawn.as_ref().is_some_and(|w| w.epoch == epoch) {
            self.withdrawn = None;
            return Ok(());
        }
        if self.epoch() != Some(epoch) {
            return Err(Error::Stale);
        }
        if self.exchange.is_some() || self.completion.is_some() {
            return Err(Error::InProgress);
        }
        self.active = None;
        Ok(())
    }

    /// Permanently fence this generation. The parent reconciles its journal
    /// independently. Reconciliation never reopens this object.
    pub fn interrupt(&mut self, binding: Binding) -> Result<(), Error> {
        if binding != self.owner {
            return Err(Error::Stale);
        }
        if let Some(Phase::Awaiting { key, .. }) = self.exchange.as_ref().map(|x| x.phase) {
            self.uncertain = Some(key);
        }
        self.stopped = true;
        self.fence_refresh();
        self.active = None;
        self.withdrawn = None;
        Ok(())
    }
}
