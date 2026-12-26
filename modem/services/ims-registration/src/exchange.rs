use super::*;
use dispatch::adapters::worker::{marker::Store, service::Service};

/// The dial plan has already resolved the public home prefix. The owner
/// supplies only public matching metadata and opaque paths for this ticket.
pub struct Initial<'a> {
    pub home: &'a str,
    pub profile: Profile<'a>,
    pub paths: &'a [Path],
}

/// Public path selection for the owner of the opaque handoff. No agreement
/// data is accepted by the registration state machine.
pub struct Handoff {
    pub key: Key,
    pub ticket: Ticket,
    pub selected: Path,
    pub client_port: u16,
    pub deadline_ns: u64,
}

/// A single instruction for an external owner. This is intentionally neither
/// Clone nor a network request. Journal the key before any external effect.
#[must_use]
pub struct Submission {
    pub key: Key,
    pub ticket: Ticket,
    pub path: Path,
    pub attempt: u8,
    pub deadline_ns: u64,
}

pub(super) struct Endpoint {
    pub(super) client_port: u16,
    pub(super) refs: Option<EndpointRefs>,
    proxy_port: u16,
    server: Box<str>,
    naming: dispatch::adapters::sip::Naming,
    pub(super) path: u64,
}
impl Endpoint {
    pub(super) fn fields(&self) -> EndpointFields<'_> {
        EndpointFields {
            client_port: self.client_port,
            proxy_port: self.proxy_port,
            server: &self.server,
            naming: self.naming,
        }
    }
}

impl Registration {
    /// For an in-process owner, recheck the worker after the dispatcher's
    /// lifecycle queue has drained. Cancelled or superseded work must never
    /// reach a new path. A busy refresh owner leaves the same Prepare pending
    /// until its deadline, without reserving or submitting an attempt.
    pub fn prepare_for_worker<S: Store>(
        &mut self,
        worker: &Service<S>,
        output: &Output,
        now_ns: u64,
        leg: Leg,
        initial: Option<Initial<'_>>,
        refresh_ready: impl FnOnce() -> bool,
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
        self.check(key.binding, now_ns)?;
        let state = worker.registration();
        if state.owner() != self.owner
            || state.pending() != Some(ticket)
            || ticket.owner != self.owner
            || key.serial <= self.last_key
            || ticket.serial <= self.last_ticket
        {
            return Err(Error::Stale);
        }
        if now_ns >= deadline_ns {
            // A delayed worker turn must not reopen this expired offer with
            // an earlier timestamp, even though no submission was reserved.
            self.advance(key.binding, now_ns)?;
            return Err(Error::Timeout);
        }
        match ticket.kind {
            Kind::Initial if state.epoch() == ticket.serial => {}
            Kind::Withdraw if self.epoch() == Some(state.epoch()) => {}
            Kind::Refresh
                if self.epoch() == Some(state.epoch()) && state.online() && initial.is_none() =>
            {
                return self.start_refresh_with(output, now_ns, leg, refresh_ready);
            }
            _ => return Err(Error::WrongState),
        }
        self.prepare(output, now_ns, leg, initial).map(Some)
    }

    /// Exactly one local Begin per dispatcher Prepare. A refresh never mutates
    /// the live profile. A withdrawal without matching prior state is refused.
    pub fn prepare(
        &mut self,
        output: &Output,
        now_ns: u64,
        leg: Leg,
        initial: Option<Initial<'_>>,
    ) -> Result<Input<'_>, Error> {
        let Output::Prepare {
            key,
            ticket,
            session,
            requested,
            ..
        } = *output
        else {
            return Err(Error::WrongState);
        };
        self.advance(key.binding, now_ns)?;
        if self.exchange.is_some() || self.completion.is_some() || self.withdrawn.is_some() {
            return Err(Error::InProgress);
        }
        if ticket.owner != self.owner
            || key.serial <= self.last_key
            || ticket.serial <= self.last_ticket
        {
            return Err(Error::Stale);
        }
        let first_proxy = initial.as_ref().and_then(|i| i.paths.first()).map(|p| p.id);
        let (prepared, home, next_client) = match (initial, &self.active, ticket.kind) {
            (Some(i), None, Kind::Initial) => {
                if i.profile.owner != self.owner
                    || sip::registration_domain(i.home).map_err(|_| Error::InvalidArgs)?
                        != i.profile.domain
                {
                    return Err(Error::InvalidArgs);
                }
                // Prepared validates membership and uniqueness. Only this
                // owner knows which advertised peer must be tried first.
                if i.paths.first().is_some_and(|p| p.peer != session.primary()) {
                    return Err(Error::Stale);
                }
                let port = i.profile.policy.client;
                (
                    Prepared::initial(output, now_ns, i.profile, i.paths, leg)?,
                    Some(i.home.into()),
                    port,
                )
            }
            (None, Some(a), Kind::Refresh | Kind::Withdraw) => {
                if leg.sequence <= a.sequence {
                    return Err(Error::Stale);
                }
                let port = a
                    .snapshot
                    .policy()
                    .next_client(a.client_port)
                    .map_err(|_| Error::InvalidArgs)?;
                (
                    Prepared::renew(output, now_ns, &a.snapshot, leg)?,
                    None,
                    port,
                )
            }
            _ => return Err(Error::WrongState),
        };
        self.last_key = key.serial;
        self.last_ticket = ticket.serial;
        // Failed and cancelled requests consume their sequence too.
        let previous_sequence = self
            .active
            .as_mut()
            .map_or(0, |a| std::mem::replace(&mut a.sequence, leg.sequence));
        self.exchange
            .insert(Exchange {
                prepared,
                sequence: leg.sequence,
                previous_sequence,
                requested,
                offer: None,
                first_proxy,
                next_client,
                home,
                selected: None,
                attempt: 0,
                endpoint: None,
                phase: Phase::Ready,
            })
            .prepared
            .input(self.owner, now_ns)
    }

    pub fn handoff(&self) -> Option<Handoff> {
        let x = self.exchange.as_ref()?;
        let Phase::Handoff { key, deadline_ns } = x.phase else {
            return None;
        };
        (self.now < deadline_ns).then_some(Handoff {
            key,
            ticket: x.prepared.ticket(),
            selected: x.selected?,
            client_port: x.next_client,
            deadline_ns,
        })
    }

    /// The external owner has completed its own handoff. Bind the new path to
    /// the selected peer, preserving the existing path until actual acceptance.
    pub fn protected(
        &mut self,
        output: &Output,
        now_ns: u64,
        new_id: u64,
        leg: Leg,
        fields: EndpointFields<'_>,
    ) -> Result<Input<'_>, Error> {
        self.protected_endpoint(output, now_ns, new_id, leg, fields, None)
    }

    /// Bind the external owner's opaque references to this exact handoff.
    /// Once the owner opts in, a later replacement cannot lose those references.
    pub fn protected_with_refs(
        &mut self,
        output: &Output,
        now_ns: u64,
        new_id: u64,
        leg: Leg,
        fields: EndpointFields<'_>,
        refs: EndpointRefs,
    ) -> Result<Input<'_>, Error> {
        self.protected_endpoint(output, now_ns, new_id, leg, fields, Some(refs))
    }

    fn protected_endpoint(
        &mut self,
        output: &Output,
        now_ns: u64,
        new_id: u64,
        leg: Leg,
        fields: EndpointFields<'_>,
        refs: Option<EndpointRefs>,
    ) -> Result<Input<'_>, Error> {
        let Output::Protected {
            key,
            ticket,
            deadline_ns: supplied,
        } = *output
        else {
            return Err(Error::WrongState);
        };
        self.advance(key.binding, now_ns)?;
        let x = self.exchange.as_mut().ok_or(Error::Stale)?;
        let Phase::Handoff {
            key: expected,
            deadline_ns,
        } = x.phase
        else {
            return Err(Error::WrongState);
        };
        if key != expected
            || supplied != deadline_ns
            || key.serial <= self.last_key
            || ticket != x.prepared.ticket()
        {
            return Err(Error::Stale);
        }
        if now_ns >= deadline_ns {
            return Err(Error::Timeout);
        }
        if self
            .active
            .as_ref()
            .is_some_and(|a| a.retired.iter().any(|&(p, _)| p == new_id))
        {
            return Err(Error::Stale);
        }
        if fields.client_port != x.next_client
            || fields.proxy_port == 0
            || fields.server.trim().is_empty()
            || fields.server.len() > 2048
            || fields.server.bytes().any(|b| b.is_ascii_control())
        {
            return Err(Error::InvalidArgs);
        }
        if self.active.as_ref().is_some_and(|a| a.refs.is_some())
            && !matches!((x.offer,refs), (Some(offer),Some(next)) if offer.candidate.client == next.client)
        {
            return Err(Error::Stale);
        }
        let selected = x.selected.ok_or(Error::Stale)?;
        x.prepared = x
            .prepared
            .protected(output, now_ns, selected, new_id, leg)?;
        x.endpoint = Some(Endpoint {
            client_port: fields.client_port,
            refs,
            proxy_port: fields.proxy_port,
            server: fields.server.into(),
            naming: fields.naming,
            path: new_id,
        });
        x.sequence = leg.sequence;
        if let Some(active) = self.active.as_mut() {
            active.sequence = leg.sequence;
        }
        x.phase = Phase::Ready;
        x.attempt = 0;
        x.selected = None;
        self.last_key = key.serial;
        x.prepared.input(self.owner, now_ns)
    }

    /// Reserve exactly one attempt. Only the existing dispatcher's SIP timer
    /// can originate another attempt after a confirmed submission.
    pub fn submit(&mut self, output: &Output, now_ns: u64) -> Result<Submission, Error> {
        let Output::Send {
            key,
            transmission:
                Transmission::Registration {
                    ticket, attempt, ..
                },
            deadline_ns,
            ..
        } = *output
        else {
            return Err(Error::WrongState);
        };
        self.advance(key.binding, now_ns)?;
        if key.serial <= self.last_key {
            return Err(Error::Stale);
        }
        let x = self.exchange.as_mut().ok_or(Error::Stale)?;
        let path = x.prepared.path_for(output, now_ns)?;
        if self.active.as_ref().is_some_and(|a| a.refs.is_some()) && x.offer.is_none() {
            return Err(Error::WrongState);
        }
        match x.phase {
            Phase::Ready
                if x.endpoint.is_none() && x.first_proxy.is_some_and(|id| id != path.id) =>
            {
                return Err(Error::Stale);
            }
            Phase::Ready if attempt == 1 => {}
            Phase::Watching if x.selected == Some(path) && attempt == x.attempt + 1 => {}
            Phase::Watching
                if x.selected != Some(path)
                    && x.selected.is_some_and(|p| Some(p.id) == x.first_proxy)
                    && x.attempt == 3
                    && attempt == 1
                    && x.endpoint.is_none()
                    && ticket.kind == Kind::Initial => {}
            _ => return Err(Error::WrongState),
        }
        x.phase = Phase::Awaiting { key, deadline_ns };
        x.attempt = attempt;
        x.selected = Some(path);
        self.last_key = key.serial;
        Ok(Submission {
            key,
            ticket,
            path,
            attempt,
            deadline_ns,
        })
    }

    pub fn delivery(
        &mut self,
        key: Key,
        now_ns: u64,
        outcome: Outcome,
    ) -> Result<Input<'static>, Error> {
        self.advance(key.binding, now_ns)?;
        let x = self.exchange.as_mut().ok_or(Error::Stale)?;
        let Phase::Awaiting {
            key: expected,
            deadline_ns,
        } = x.phase
        else {
            return Err(Error::WrongState);
        };
        if expected != key {
            return Err(Error::Stale);
        }
        let outcome = if now_ns >= deadline_ns {
            Outcome::Unknown
        } else {
            outcome
        };
        match outcome {
            Outcome::Confirmed => x.phase = Phase::Watching,
            Outcome::Rejected => self.finish(RefreshEnd::Refused),
            Outcome::Unknown => self.interrupt(key.binding)?,
        }
        Ok(Input::Delivery { key, outcome })
    }

    /// Consume dispatcher cancellation or failure, including a timer expiring
    /// while no application callback was in progress. Never cancel a later leg.
    pub fn cancel(&mut self, output: &Output, now_ns: u64) -> Result<(), Error> {
        match *output {
            Output::Cancel { binding, ticket } => {
                self.advance(binding, now_ns)?;
                if self.ticket() != Some(ticket) {
                    return Err(Error::Stale);
                }
                if matches!(
                    self.exchange.as_ref().map(|x| x.phase),
                    Some(Phase::Awaiting { .. })
                ) {
                    return self.interrupt(binding);
                }
            }
            Output::Declined(f) if f.source == dispatch::Source::Registration => {
                self.advance(f.key.binding, now_ns)?;
                let expected = match self.exchange.as_ref().ok_or(Error::Stale)?.phase {
                    Phase::Handoff { key, .. } => key.serial,
                    _ => self.last_key,
                };
                if f.key.serial != expected {
                    return Err(Error::Stale);
                }
                if f.uncertain {
                    self.uncertain = Some(f.key);
                    return self.interrupt(f.key.binding);
                }
            }
            _ => return Err(Error::WrongState),
        }
        self.finish(if matches!(output, Output::Cancel { .. }) {
            RefreshEnd::Cancelled
        } else {
            RefreshEnd::Refused
        });
        Ok(())
    }
}
