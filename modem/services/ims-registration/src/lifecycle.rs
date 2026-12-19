use super::*;

/// A read-only view of the current dispatcher operation. The old lease and any
/// active dialog are independent of these transient states.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExchangeState {
    Idle,
    Ready(Ticket),
    Delivery(Ticket, Key, u64),
    Watching(Ticket),
    Handoff(Ticket, Key, u64),
    Stopped,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RefreshEnd {
    Renewed,
    Refused,
    Cancelled,
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RefreshCompletion {
    pub ticket: Ticket,
    pub result: RefreshEnd,
    /// Return an unused old path on adoption, or a definitively abandoned
    /// replacement on cancellation or refusal. Unknown results release none.
    pub release_path: Option<u64>,
}

impl RefreshCompletion {
    // A successful replacement owns the newly published ticket. A refusal
    // or cancellation leaves the earlier accepted ticket in force.
    fn follows(self, accepted: Ticket, last_ticket: u64) -> bool {
        self.ticket.owner == accepted.owner
            && self.ticket.kind == Kind::Refresh
            && self.ticket.serial == last_ticket
            && match self.result {
                RefreshEnd::Renewed => self.ticket == accepted,
                RefreshEnd::Refused | RefreshEnd::Cancelled => self.ticket.serial > accepted.serial,
                RefreshEnd::Unknown => false,
            }
    }
}

#[cfg(test)]
#[test]
fn only_the_terminal_ticket_for_the_accepted_profile_can_be_collected() {
    for slot in dispatch::client::Slot::ALL {
        let owner = Binding {
            slot,
            generation: 1,
        };
        let accepted = Ticket {
            owner,
            serial: 3,
            kind: Kind::Refresh,
        };
        let prior = Ticket {
            owner,
            serial: 1,
            kind: Kind::Initial,
        };
        let mut done = RefreshCompletion {
            ticket: accepted,
            result: RefreshEnd::Renewed,
            release_path: None,
        };
        assert!(done.follows(accepted, 3));
        assert!(!done.follows(prior, 3));
        assert!(!done.follows(accepted, 4));
        let mut future = accepted;
        future.owner.generation += 1;
        assert!(!done.follows(future, 3));
        for result in [RefreshEnd::Cancelled, RefreshEnd::Refused] {
            done.result = result;
            assert!(done.follows(prior, 3));
            assert!(!done.follows(accepted, 3));
            assert!(!done.follows(prior, 4));
        }
        done.result = RefreshEnd::Unknown;
        assert!(!done.follows(prior, 3));
    }
}

/// External work remains with its original owner. Shutdown cancels pending
/// work. A detached operation must be drained before a new offer can start.
/// The port holds every resource. Only opaque, generation-bound IDs cross it.
pub trait RefreshOwner {
    fn shutdown(&mut self, ticket: Ticket, wait: bool) -> Result<(), Error>;
    fn finish_cancelled(&mut self, owner: Binding, wait: bool) -> bool;
    fn release(&mut self, owner: Binding, path: u64) -> Result<(), Error>;
}

pub(super) struct Finished {
    value: RefreshCompletion,
    handoff: bool,
}

impl Finished {
    /// An adopted replacement stays active. An unused old route is retired
    /// at adoption, but a rejected candidate closes *after* its worker.
    fn close(self, wait: bool, port: &mut impl RefreshOwner) -> Result<RefreshEnd, Error> {
        let RefreshCompletion {
            ticket,
            result,
            release_path,
        } = self.value;
        if result == RefreshEnd::Unknown {
            return Ok(result);
        }
        if let (RefreshEnd::Renewed, Some(path)) = (result, release_path) {
            port.release(ticket.owner, path)?;
        }
        if self.handoff {
            port.shutdown(ticket, wait)?;
        }
        if let (RefreshEnd::Cancelled | RefreshEnd::Refused, Some(path)) = (result, release_path) {
            port.release(ticket.owner, path)?;
        }
        Ok(result)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RefreshWait {
    Idle,
    Due(u64),
    Completed,
}

/// Compute the relative wait on a pending exchange or a retiring path.
/// The network reader can suppress an already completed exchange's wakeup.
pub fn wait_ns(
    now_ns: u64,
    budget_ns: u64,
    refresh: RefreshWait,
    wake_completed: bool,
    retiring_until_ns: Option<u64>,
) -> u64 {
    let completed = match refresh {
        RefreshWait::Idle => None,
        RefreshWait::Due(_) => Some(false),
        RefreshWait::Completed => Some(true),
    };
    read_timeout(
        now_ns,
        budget_ns,
        completed,
        wake_completed,
        retiring_until_ns,
        || match refresh {
            RefreshWait::Due(deadline) => deadline.saturating_sub(now_ns),
            _ => 0,
        },
    )
}

/// Query the controller only if this read should wake for it. A completed
/// exchange may still be awaiting collection by the application loop.
pub fn read_timeout(
    now_ns: u64,
    budget_ns: u64,
    completed: Option<bool>,
    wake_completed: bool,
    retiring_until_ns: Option<u64>,
    wait_time: impl FnOnce() -> u64,
) -> u64 {
    let budget = if completed.is_some_and(|done| wake_completed || !done) {
        budget_ns.min(wait_time())
    } else {
        budget_ns
    };
    retiring_until_ns.map_or(budget, |end| budget.min(end.saturating_sub(now_ns)))
}

impl Registration {
    pub fn state(&self) -> ExchangeState {
        if self.stopped {
            return ExchangeState::Stopped;
        }
        let Some(x) = self.exchange.as_ref() else {
            return ExchangeState::Idle;
        };
        let ticket = x.prepared.ticket();
        match x.phase {
            Phase::Ready => ExchangeState::Ready(ticket),
            Phase::Awaiting { key, deadline_ns } => {
                ExchangeState::Delivery(ticket, key, deadline_ns)
            }
            Phase::Watching => ExchangeState::Watching(ticket),
            Phase::Handoff { key, deadline_ns } => ExchangeState::Handoff(ticket, key, deadline_ns),
        }
    }

    /// The external owner signals readiness after draining any cancelled work.
    /// No new offer is made while an exchange or earlier completion is pending.
    pub fn start_refresh(
        &mut self,
        output: &Output,
        now_ns: u64,
        leg: Leg,
        owner_ready: bool,
    ) -> Result<Option<Input<'_>>, Error> {
        self.start_refresh_with(output, now_ns, leg, || owner_ready)
    }

    /// Ask whether the previous owner has finished only when an exchange can
    /// actually be started. This check is nonblocking and has no wait loop.
    pub fn start_refresh_with(
        &mut self,
        output: &Output,
        now_ns: u64,
        leg: Leg,
        owner_ready: impl FnOnce() -> bool,
    ) -> Result<Option<Input<'_>>, Error> {
        let Output::Prepare {
            key,
            ticket,
            deadline_ns,
            ..
        } = *output
        else {
            return Err(Error::WrongState);
        };
        self.advance(key.binding, now_ns)?;
        if ticket.owner != self.owner || ticket.kind != Kind::Refresh {
            return Err(Error::Stale);
        }
        if self.exchange.is_some() || self.completion.is_some() {
            return Ok(None);
        }
        if key.serial <= self.last_key || ticket.serial <= self.last_ticket {
            return Err(Error::Stale);
        }
        if now_ns >= deadline_ns {
            return Err(Error::Timeout);
        }
        let active = self.active.as_ref().ok_or(Error::WrongState)?;
        if now_ns >= active.snapshot.until_ns() {
            return Err(Error::Stale);
        }
        if !owner_ready() {
            return Ok(None);
        }
        self.prepare(output, now_ns, leg, None).map(Some)
    }

    pub(super) fn finish(&mut self, result: RefreshEnd) {
        self.finish_with_release(result, None);
    }

    /// Revocation also invalidates a terminal result still queued for the
    /// application. The parent reconciles all paths of this generation.
    pub(super) fn fence_refresh(&mut self) {
        self.finish(RefreshEnd::Unknown);
        if let Some(done) = &mut self.completion {
            done.value.result = RefreshEnd::Unknown;
            done.value.release_path = None;
        }
    }

    pub(super) fn finish_with_release(&mut self, result: RefreshEnd, unused_old: Option<u64>) {
        if let Some(x) = self.exchange.take() {
            let ticket = x.prepared.ticket();
            if ticket.kind == Kind::Refresh {
                let release_path = match result {
                    RefreshEnd::Cancelled | RefreshEnd::Refused => {
                        x.endpoint.as_ref().map(|e| e.path)
                    }
                    RefreshEnd::Renewed => unused_old,
                    RefreshEnd::Unknown => None,
                };
                self.completion = Some(Finished {
                    value: RefreshCompletion {
                        ticket,
                        result,
                        release_path,
                    },
                    handoff: x.endpoint.is_some() || matches!(x.phase, Phase::Handoff { .. }),
                });
            }
        }
    }

    /// Consume the terminal disposition once, after the dispatcher step and
    /// before the next Prepare. No raw response or mutable profile is returned.
    pub fn poll_refresh(&mut self, owner: Binding) -> Result<Option<RefreshCompletion>, Error> {
        if owner != self.owner {
            return Err(Error::Stale);
        }
        if let Some(done) = &self.completion {
            // A fenced owner may still collect Unknown, without releasing
            // anything. Reject any other mismatch before taking the result.
            if done.value.result != RefreshEnd::Unknown {
                let active = self.active.as_ref().ok_or(Error::Stale)?;
                if !done
                    .value
                    .follows(active.snapshot.ticket(), self.last_ticket)
                    || done.value.release_path.is_some_and(|id| {
                        id == active.snapshot.path().id
                            || active.retired.iter().any(|&(held, _)| id == held)
                    })
                {
                    return Err(Error::Stale);
                }
            }
        }
        Ok(self.completion.take().map(|f| f.value))
    }

    /// The isolated client offer is shared by renewal and withdrawal. Only
    /// an accepted replacement changes the active profile's client port.
    pub fn refresh_client_port(&self, ticket: Ticket, now_ns: u64) -> Result<u16, Error> {
        self.check(ticket.owner, now_ns)?;
        let x = self
            .exchange
            .as_ref()
            .filter(|x| {
                matches!(ticket.kind, Kind::Refresh | Kind::Withdraw)
                    && x.prepared.ticket() == ticket
                    && x.endpoint.is_none()
            })
            .ok_or(Error::Stale)?;
        x.prepared.input(ticket.owner, now_ns)?;
        let active = self.active.as_ref().ok_or(Error::WrongState)?;
        if ticket.kind == Kind::Refresh && now_ns >= active.snapshot.until_ns() {
            return Err(Error::Timeout);
        }
        Ok(x.next_client)
    }

    fn close_refresh(
        &mut self,
        wait: bool,
        port: &mut impl RefreshOwner,
    ) -> Result<Option<RefreshEnd>, Error> {
        let Some(done) = self.completion.take() else {
            return Ok(None);
        };
        match done.close(wait, port) {
            Ok(result) => Ok(Some(result)),
            Err(error) => {
                // A failed external close is ambiguous. Never replay it.
                self.interrupt(self.owner)?;
                Err(error)
            }
        }
    }

    /// Drive one owner turn if needed. The dispatcher alone decides when a
    /// response is terminal. Consume and close the result before exposing it.
    /// Use this or poll_refresh, never both for a single completion.
    pub fn poll_refresh_with(
        &mut self,
        owner: Binding,
        advance: impl FnOnce(&mut Self, Ticket) -> Result<(), Error>,
        port: &mut impl RefreshOwner,
    ) -> Result<Option<RefreshEnd>, Error> {
        if owner != self.owner {
            return Err(Error::Stale);
        }
        if let Some(ticket) = self.ticket().filter(|t| t.kind == Kind::Refresh) {
            advance(self, ticket)?;
            if self.ticket().is_some_and(|t| t != ticket)
                || self
                    .completion
                    .as_ref()
                    .is_some_and(|f| f.value.ticket != ticket)
            {
                return Err(Error::Stale);
            }
        }
        self.close_refresh(true, port)
    }

    /// An active exchange needs the dispatcher's exact cancellation.
    /// A completed exchange can be discarded without another dispatch.
    pub fn cancel_refresh(
        &mut self,
        owner: Binding,
        now_ns: u64,
        cancel: Option<&Output>,
        port: &mut impl RefreshOwner,
    ) -> Result<(), Error> {
        self.check(owner, now_ns)?;
        match cancel {
            Some(output @ Output::Cancel { binding, ticket })
                if *binding == owner
                    && ticket.kind == Kind::Refresh
                    && Some(*ticket) == self.ticket() =>
            {
                self.cancel(output, now_ns)?;
                if self.stopped {
                    return Err(Error::Aborted);
                }
            }
            Some(_) => return Err(Error::Stale),
            None if self.exchange.is_some() => return Err(Error::InProgress),
            None => self.now = now_ns,
        }
        self.close_refresh(false, port)?;
        Ok(())
    }

    /// Close a candidate, drain any detached work, then release the older
    /// dialog paths in adoption order. The current path remains the owner's.
    pub fn stop_refresh_with(
        &mut self,
        owner: Binding,
        epoch: u64,
        now_ns: u64,
        cancel: Option<&Output>,
        port: &mut impl RefreshOwner,
    ) -> Result<(), Error> {
        self.check(owner, now_ns)?;
        if self.epoch() != Some(epoch) {
            return Err(Error::Stale);
        }
        self.cancel_refresh(owner, now_ns, cancel, port)?;
        if !port.finish_cancelled(owner, true) {
            return Err(Error::InProgress);
        }
        for id in self.stop_refresh(owner, epoch)? {
            if let Err(error) = port.release(owner, id) {
                self.interrupt(owner)?;
                return Err(error);
            }
        }
        Ok(())
    }

    /// Require explicit cancellation from the dispatcher first. Drop only
    /// transaction ownership, returning the old paths the caller can release.
    pub fn stop_refresh(&mut self, owner: Binding, epoch: u64) -> Result<Vec<u64>, Error> {
        self.check(owner, self.now)?;
        if self.epoch() != Some(epoch) {
            return Err(Error::Stale);
        }
        if self.exchange.is_some() {
            return Err(Error::InProgress);
        }
        let a = self.active.as_mut().ok_or(Error::WrongState)?;
        let uncollected = self.completion.take().and_then(|f| f.value.release_path);
        a.routes = sip::Routes::new(owner, a.snapshot.path().id);
        // The outstanding exchange is closed before the old dialog routes.
        // Its unused replacement must therefore be released first.
        Ok(uncollected
            .into_iter()
            .chain(a.retired.drain(..).map(|(id, _)| id))
            .collect())
    }
}
