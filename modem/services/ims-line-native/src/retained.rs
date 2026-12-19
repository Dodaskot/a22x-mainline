// SPDX-License-Identifier: GPL-2.0-or-later
//! One MM selection for the entire worker lifetime. A private pipe receipt
//! proves only which observation reached that worker. Only Registration can
//! validate an accepted peer, profile and lease.
use super::{
    Binding, Error, Ids, Initial, Kind, Line, Network, Output, Radio, Result, Session, Snapshot,
};
use a22x_ims_registration::{
    dispatch::{client::Delivery, Key},
    Leg, Registration,
};

/// Copy all three epochs from the current scheduler reservation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Scope {
    pub binding: Binding,
    pub worker_epoch: u64,
    pub registration_epoch: u64,
}

/// Borrow only the authorized initial metadata for this exact offer.
/// No caller-provided line, policy, home, domain or proxy list is accepted.
pub struct InitialFields<'a> {
    pub user: &'a str,
    pub call_id: &'a str,
    pub ids: Ids,
}

struct Attempt {
    scope: Scope,
    session: Session,
}

/// Move the original admitted Line here after attach. Drop this owner on
/// release. Neither reconfiguration in place nor copying a binding is allowed.
pub struct Retained {
    line: Line,
    worker: u64,
    secondary: Option<Snapshot>,
    observed: Option<Network>,
    sent: Option<Network>,
    pipe: u64,
    mm: u64,
    stopped: bool,
    attempt: Option<Attempt>,
    // Valid only during the current observation, including its lease bound.
    checked: Option<(u64, u64)>,
    last_key: u64,
    last_ticket: u64,
}

impl Retained {
    pub fn new(mut line: Line, worker: u64) -> Result<Self> {
        if worker == 0 {
            return Err(Error::Stale);
        }
        line.eligible = None;
        line.paths.clear();
        Ok(Self {
            line,
            worker,
            secondary: None,
            observed: None,
            sent: None,
            pipe: 0,
            mm: worker,
            stopped: false,
            attempt: None,
            checked: None,
            last_key: 0,
            last_ticket: 0,
        })
    }

    /// Keep the last local receipt across a skipped MM turn. No metadata
    /// is available until the owner supplies a coherent sample again.
    pub fn suspend(&mut self) {
        self.observed = None;
        self.checked = None;
        self.line.eligible = None;
        self.line.paths.clear();
    }

    fn stop(&mut self, error: Error) -> Error {
        self.suspend();
        self.stopped = true;
        self.sent = None;
        self.attempt = None;
        error
    }

    /// Last observation actually written to the worker. Compare only after
    /// observe() succeeded. An identical sample needs no second pipe write.
    pub fn sent(&self) -> Option<Network> {
        self.sent
    }

    /// The caller has already checked MM policy, current HOME and the link.
    /// A different exact HOME (including MNC width) needs a new worker.
    pub fn observe(
        &mut self,
        owner: Binding,
        worker: u64,
        home: &str,
        radio: Radio,
        session: Option<Session>,
    ) -> Result<Network> {
        self.suspend();
        if self.stopped {
            return Err(Error::Aborted);
        }
        if owner != self.line.binding() || worker != self.worker || home != self.line.home.as_ref()
        {
            return Err(self.stop(Error::Stale));
        }
        let secondary = match &radio {
            Radio::Secondary { sample, .. } => Some(*sample),
            _ => None,
        };
        if self
            .secondary
            .zip(secondary)
            .is_some_and(|(old, new)| old.key() != new.key() || !new.follows(old))
        {
            return Err(self.stop(Error::Stale));
        }
        let network = self
            .line
            .network(owner, radio, session)
            .map_err(|e| self.stop(e))?;
        self.secondary = secondary;
        self.observed = Some(network);
        Ok(network)
    }

    /// Pass the synchronous receipt fields of this exact reserved Network
    /// write. The MM serial is global, the pipe serial is per worker. They
    /// are independent of registration and dispatch serials. Ambiguity,
    /// misattribution or a repeated receipt fences this worker permanently.
    pub fn publish(
        &mut self,
        network: Network,
        key: Key,
        serial: Option<u64>,
        delivery: Delivery,
    ) -> Result<()> {
        if self.stopped || delivery != Delivery::Written {
            return Err(self.stop(Error::Aborted));
        }
        let Some(mm) = serial.filter(|&s| s > self.mm) else {
            return Err(self.stop(Error::Stale));
        };
        if key.binding != self.line.binding()
            || key.serial <= self.pipe
            || self.observed != Some(network)
            || self.sent == Some(network)
        {
            return Err(self.stop(Error::Stale));
        }
        self.pipe = key.serial;
        self.mm = mm;
        self.sent = Some(network);
        Ok(())
    }

    /// The current local publication. This does not imply registration.
    pub fn session(&self, scope: Scope) -> Result<Session> {
        if self.attempt.as_ref().is_some_and(|a| a.scope != scope) {
            return Err(Error::Stale);
        }
        self.published(scope)
    }

    fn published(&self, scope: Scope) -> Result<Session> {
        if self.stopped {
            return Err(Error::Aborted);
        }
        if scope.binding != self.line.binding()
            || scope.worker_epoch != self.worker
            || scope.registration_epoch == 0
            || self.observed != self.sent
        {
            return Err(Error::Stale);
        }
        self.line.eligible.ok_or(Error::Stale)
    }

    /// Check the currently accepted public profile against the fresh bearer.
    /// The worker retains the *original* Session for Refresh and Withdraw.
    /// Registration::profile checks the selected peer, so a change to an
    /// unused backup does not displace a surviving registration.
    pub fn continuation(
        &mut self,
        scope: Scope,
        reg: &Registration,
        now_ns: u64,
    ) -> Result<Session> {
        self.checked = None;
        let current = self.session(scope)?;
        let attempt = self
            .attempt
            .as_ref()
            .filter(|a| a.scope == scope)
            .ok_or(Error::Stale)?;
        if reg.uncertain().is_some() || reg.stopped() {
            return Err(Error::Aborted);
        }
        let view = reg.profile(scope.binding, scope.registration_epoch, current, now_ns)?;
        if attempt.session != current {
            reg.view(
                scope.binding,
                scope.registration_epoch,
                attempt.session,
                now_ns,
            )?;
        }
        if view.home != self.line.home.as_ref()
            || view.policy != self.line.policy()
            || view.registration.domain != self.line.domain()
        {
            return Err(self.stop(Error::Stale));
        }
        self.checked = Some((now_ns, view.until_ns));
        Ok(attempt.session)
    }

    /// Supply the original lease owner's leg and optional fields once from
    /// the authorized lookup. Registration::prepare remains the transaction
    /// authority. This projection neither grants a path nor sends a record.
    pub fn prepare<'a>(
        &'a mut self,
        scope: Scope,
        output: &Output,
        now_ns: u64,
        leg: Leg,
        fields: Option<InitialFields<'a>>,
    ) -> Result<(Leg, Option<Initial<'a>>)> {
        let Output::Prepare {
            key,
            ticket,
            session,
            requested,
            deadline_ns,
        } = *output
        else {
            return Err(Error::WrongState);
        };
        let current = self.published(scope)?;
        if key.binding != scope.binding
            || ticket.owner != scope.binding
            || key.serial <= self.last_key
            || ticket.serial <= self.last_ticket
        {
            return Err(Error::Stale);
        }
        self.last_key = key.serial;
        self.last_ticket = ticket.serial;
        if now_ns >= deadline_ns {
            return Err(Error::Timeout);
        }
        if (ticket.kind == Kind::Withdraw) != (requested == 0) {
            return Err(Error::Protocol);
        }
        match (ticket.kind, fields) {
            (Kind::Initial, Some(f)) => {
                if ticket.serial != scope.registration_epoch || session != current {
                    return Err(Error::Stale);
                }
                self.checked = None;
                let initial = self.line.initial(output, f.user, f.call_id, f.ids)?;
                self.attempt = Some(Attempt { scope, session });
                Ok((leg, Some(initial)))
            }
            (Kind::Refresh | Kind::Withdraw, None) => {
                if ticket.serial <= scope.registration_epoch
                    || !self
                        .attempt
                        .as_ref()
                        .is_some_and(|a| a.scope == scope && a.session == session)
                {
                    return Err(Error::Stale);
                }
                // Withdrawal may close the exact surviving bearer after
                // expiry. Never allow an expired lease to authorize refresh.
                if (ticket.kind == Kind::Refresh || session != current)
                    && !self
                        .checked
                        .is_some_and(|(at, until)| (at..until).contains(&now_ns))
                {
                    return Err(Error::Stale);
                }
                Ok((leg, None))
            }
            _ => Err(Error::WrongState),
        }
    }
}
