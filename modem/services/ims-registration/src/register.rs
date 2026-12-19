//! In-process registration turns. Service owns its marker, readiness,
//! control plan, wake schedule and failure count. Dispatcher and the public
//! registration ports own the exact exchange, subscription and USSI engine.
//! This adapter joins those existing owners without a second event loop.
use super::*;
use dispatch::adapters::worker::{
    lifecycle::{Fault, Notice, Observer},
    marker::{Bound, Store},
    registration::Action,
    service::{Intent, Service},
    session::{Network, PacketLte},
    Clock,
};

/// An absent sample gives false through PacketLte. A different SIM's
/// observation cannot be used as evidence in either direction.
pub fn on_lte(owner: Binding, observation: PacketLte) -> Result<bool, Error> {
    if owner.generation == 0 || owner.slot != observation.slot() {
        return Err(Error::Stale);
    }
    Ok(observation.on_lte())
}

pub enum RegisterInput<'a> {
    Start {
        radio: PacketLte,
        session: Option<Session>,
        policy: Option<sip::VoicePolicy>,
    },
    /// The actual dispatcher's Observe from this turn, after respond() for
    /// the first grant or after the CP control verdict for confirmation.
    Receipt(&'a Output),
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RegisterProgress {
    Idle,
    Initial(Ticket),
    Confirm(Ticket),
    Registered { epoch: u64 },
    Failed,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RegisterError {
    State(Error),
    NoSession,
    Observation(Fault),
}
impl From<Error> for RegisterError {
    fn from(error: Error) -> Self {
        Self::State(error)
    }
}
impl Registration {
    /// Start or advance one initial registration. Keep intents in order and
    /// pass them through the existing worker link exactly once, including
    /// the cleanup intents on an observation error. Never publish readiness
    /// from a network grant alone. The returned Initial ticket still needs
    /// prepare_for_worker and the owner's normal transport boundary.
    pub fn register<S: Store>(
        &mut self,
        worker: &mut Service<S>,
        clock: Clock,
        input: RegisterInput<'_>,
        observer: &mut impl Observer,
        out: &mut Vec<Intent>,
    ) -> Result<RegisterProgress, RegisterError> {
        let owner = worker.registration().owner();
        self.check(owner, clock.boot_ns)?;
        let mut staged = Vec::new();
        let mut policy = None;
        match input {
            RegisterInput::Start {
                radio,
                session,
                policy: voice_policy,
            } => {
                let lte = on_lte(owner, radio)?;
                if self.active.is_some()
                    || self.exchange.is_some()
                    || self.withdrawn.is_some()
                    || self.completion.is_some()
                    || worker.registration().pending().is_some()
                    || worker.registration().online()
                    || worker.registration().stopping()
                {
                    return Err(Error::InProgress.into());
                }
                worker.sample(owner, clock, Network { lte, session })?;
                self.now = clock.boot_ns;
                if session.is_none() {
                    return Err(RegisterError::NoSession);
                }
                if !lte {
                    return Ok(RegisterProgress::Idle);
                }
                policy = voice_policy;
                worker.tick(owner, clock, &mut staged)?;
            }
            RegisterInput::Receipt(output) => {
                let Output::Observe {
                    binding,
                    value: Feedback::Complete { ticket, result },
                } = *output
                else {
                    return Err(Error::WrongState.into());
                };
                if owner != binding
                    || ticket.owner != owner
                    || worker.registration().pending() != Some(ticket)
                {
                    return Err(Error::Stale.into());
                }
                match (ticket.kind, result) {
                    (Kind::Initial, ResultOf::Granted(grant)) => {
                        let a = self.active.as_ref().ok_or(Error::WrongState)?;
                        if a.snapshot.ticket() != ticket
                            || a.snapshot.path().peer != grant.peer
                            || a.grant_flags != Some((grant.sole_aor, grant.subscribe))
                            || clock.boot_ns != a.since_ns
                            || a.snapshot.until_ns().checked_sub(a.since_ns)
                                != Some(u64::from(grant.lifetime) * SECOND)
                        {
                            return Err(Error::Stale.into());
                        }
                    }
                    (Kind::Confirm, ResultOf::Confirmed) => {
                        if self.epoch() != Some(worker.registration().epoch()) {
                            return Err(Error::Stale.into());
                        }
                    }
                    (Kind::Initial | Kind::Confirm, ResultOf::Refused | ResultOf::Unknown) => {}
                    _ => return Err(Error::WrongState.into()),
                }
                worker.complete(ticket, clock, result, &mut staged)?;
                self.now = clock.boot_ns;
            }
        }
        let state = worker.registration();
        let mut progress = RegisterProgress::Idle;
        for intent in &staged {
            let Intent::Registration(action) = intent else {
                continue;
            };
            let observed = match action {
                Action::ApplicationStart if state.marker().prior() != Bound::Clear => {
                    observer.observe(owner, Notice::PriorPending)
                }
                Action::Exchange { ticket, .. } if ticket.kind == Kind::Initial => {
                    progress = RegisterProgress::Initial(*ticket);
                    match policy {
                        Some(p) => observer.idle(
                            owner,
                            Notice::VoicePolicy {
                                from_profile: p.from_profile,
                            },
                        ),
                        None => Ok(()),
                    }
                }
                Action::Confirm { ticket, .. } => {
                    progress = RegisterProgress::Confirm(*ticket);
                    Ok(())
                }
                Action::Registered { epoch } => {
                    let a = self.active.as_ref().ok_or(Error::WrongState)?;
                    if a.snapshot.epoch() != *epoch
                        || state.epoch() != *epoch
                        || !state.usable()
                        || clock.boot_ns >= a.snapshot.until_ns()
                    {
                        worker.fail(owner, clock, out)?;
                        return Err(Error::Stale.into());
                    }
                    let life = (a.snapshot.until_ns() - a.since_ns) / SECOND;
                    let lifetime_secs = u32::try_from(life).map_err(|_| Error::TooMany)?;
                    progress = RegisterProgress::Registered { epoch: *epoch };
                    observer.observe(owner, Notice::Registered { lifetime_secs })
                }
                Action::Unregistered { .. } | Action::MarkerFault => {
                    progress = RegisterProgress::Failed;
                    Ok(())
                }
                _ => Ok(()),
            };
            if let Err(fault) = observed {
                // Before startup is dispatched there is no remote path to
                // withdraw. Fence the owner; forwarding even a cancellation
                // here would refer to an epoch the dispatcher never saw.
                if self.active.is_none() {
                    self.interrupt(owner)?;
                } else {
                    worker.fail(owner, clock, out)?;
                }
                return Err(RegisterError::Observation(fault));
            }
        }
        out.extend(staged);
        Ok(progress)
    }
}
