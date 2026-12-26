//! Borrow matching values only from the current registration owner.
//! Each job uses one synchronous lookup. No public metadata is serialized
//! into a network request, and there is no ambient or file-based fallback.
use super::{rt, Error, Result};
use crate::engine::{
    ims_ingress::Granted,
    ims_signaling::{Datagram, Scope, Values},
};
use a22x_ims_channel_native::{
    registration::{self, EndpointFields, Initial, Leg},
    Kind, Output, Path, Session, Submission, Ticket,
};
use a22x_ims_line_native::{Ids, InitialFields, Retained};
use std::os::fd::OwnedFd;

impl From<Scope> for a22x_ims_line_native::Scope {
    fn from(s: Scope) -> Self {
        Self {
            binding: s.binding,
            worker_epoch: s.worker_epoch,
            registration_epoch: s.registration_epoch,
        }
    }
}

pub(in super::super) struct Offer {
    pub(in super::super) user: Box<str>,
    pub(in super::super) call: Box<str>,
    pub(in super::super) paths: Ids,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) struct Request {
    pub(in super::super) scope: Scope,
    pub(in super::super) session: Session,
    pub(in super::super) ticket: Ticket,
    pub(in super::super) key: rt::Key,
    pub(in super::super) deadline_ns: u64,
}

impl Request {
    fn valid(self) -> bool {
        self.key.binding == self.scope.binding
            && self.ticket.owner == self.scope.binding
            && self.key.serial != 0
            && self.scope.worker_epoch != 0
            && self.scope.registration_epoch != 0
            && match self.ticket.kind {
                Kind::Initial => self.ticket.serial == self.scope.registration_epoch,
                Kind::Refresh | Kind::Withdraw => {
                    self.ticket.serial > self.scope.registration_epoch
                }
                Kind::Confirm => false,
            }
    }
}

pub(in super::super) struct Begin {
    pub(in super::super) request: Request,
    pub(in super::super) requested: u32,
    pub(in super::super) leg: Leg,
    pub(in super::super) offer: Option<Offer>,
}

impl Begin {
    fn checked(self, request: Request, requested: u32) -> Result<Self> {
        (self.request == request
            && self.requested == requested
            && self.offer.is_some() == (request.ticket.kind == Kind::Initial))
            .then_some(self)
            .ok_or(Error::Stale)
    }
}

pub(in super::super) struct Protected {
    pub(in super::super) request: Request,
    pub(in super::super) selected: Path,
    pub(in super::super) route: u64,
    pub(in super::super) leg: Leg,
    pub(in super::super) client: u16,
    pub(in super::super) proxy: u16,
    pub(in super::super) server: Box<str>,
    pub(in super::super) naming: a22x_ims_access::Naming,
}

impl Protected {
    fn checked(self, request: Request, selected: Path, client: u16) -> Result<Self> {
        (self.request == request
            && self.selected == selected
            && self.route != 0
            && self.route != selected.id
            && self.client == client
            && self.proxy != 0)
            .then_some(self)
            .ok_or(Error::Stale)
    }
}

pub(in super::super) struct Record {
    pub(in super::super) request: Request,
    pub(in super::super) path: Path,
    pub(in super::super) attempt: u8,
    pub(in super::super) bytes: Box<[u8]>,
    pub(in super::super) channel: Option<OwnedFd>,
}

impl Record {
    fn checked(self, request: Request, path: Path, attempt: u8) -> Result<Self> {
        (self.request == request && self.path == path && self.attempt == attempt)
            .then_some(self)
            .ok_or(Error::Stale)
    }
}

/// A provisioned owner must move the original grant into this callback.
/// Never issue an I/O operation or recreate a request during lookup.
pub(super) trait Owner {
    fn begin(&mut self, request: Request, requested: u32) -> Result<Begin>;
    fn protected(&mut self, request: Request, selected: Path, client: u16) -> Result<Protected>;
    fn datagram(&mut self, request: Request, path: Path, attempt: u8) -> Result<Record>;
    /// Optional, already admitted local descriptors. The path owner moves
    /// at most one event here. There is no receive, connect or retry.
    fn inbound(&mut self, _scope: Scope, _session: Session) -> Result<Option<Granted<'static>>> {
        Ok(None)
    }
}

pub(super) type Source = Option<Box<dyn Owner>>;

/// A synchronous lookup at the existing Signaling reservation. Only the
/// current local owner may move a previously admitted value into its answer.
pub(in super::super) enum Need {
    Begin(Request, u32),
    Protected(Request, Path, u16),
    Record(Request, Path, u8),
    Inbound(Scope, Session),
}

pub(in super::super) enum Grant {
    Begin(Begin),
    Protected(Protected),
    Record(Record),
    Inbound(Option<Granted<'static>>),
}

#[path = "ims_handoff_source.rs"]
mod source;
pub(super) use source::install;

/// Bind a provisioned in-process owner to this worker before the first
/// scheduler reservation. With no owner, keep the line unavailable.
pub(super) fn bind(source: &mut Source, binding: rt::Binding, worker: u64) -> Result<()> {
    let Some(mut owner) = source.take() else {
        return Ok(());
    };
    install(source, binding, worker, move |need| match need {
        Need::Begin(r, requested) => owner.begin(r, requested).map(Grant::Begin),
        Need::Protected(r, path, client) => owner.protected(r, path, client).map(Grant::Protected),
        Need::Record(r, path, attempt) => owner.datagram(r, path, attempt).map(Grant::Record),
        Need::Inbound(scope, session) => owner.inbound(scope, session).map(Grant::Inbound),
    })
}

#[cfg(test)]
#[path = "ims_handoff_tests.rs"]
mod tests;

/// The borrow is scoped to one Signaling::input call, even on failure.
/// Fields drop as soon as the worker's matching projection has been copied.
pub(super) struct Once<'a> {
    scope: Option<Scope>,
    session: Session,
    source: &'a mut Source,
    line: Option<&'a mut Retained>,
    observed_until: u64,
    lease_until: Option<u64>,
    begin: Option<Begin>,
    protected: Option<Protected>,
    record: Option<Record>,
}
impl<'a> Once<'a> {
    pub(super) fn new(
        scope: Option<Scope>,
        session: Session,
        source: &'a mut Source,
        line: Option<&'a mut Retained>,
        observed_until: u64,
        lease_until: Option<u64>,
    ) -> Self {
        Self {
            scope,
            session,
            source,
            line,
            observed_until,
            lease_until,
            begin: None,
            protected: None,
            record: None,
        }
    }

    fn fresh(&self, ticket: Ticket, deadline_ns: u64) -> Result<u64> {
        let at = rt::clock()?.boot_ns;
        if at >= self.observed_until
            || at >= deadline_ns
            || ticket.kind != Kind::Withdraw && self.lease_until.is_some_and(|until| at >= until)
        {
            return Err(Error::Timeout);
        }
        Ok(at)
    }

    fn take(&mut self, key: rt::Key, ticket: Ticket, deadline_ns: u64) -> Result<Request> {
        let request = Request {
            scope: self.scope.take().ok_or(Error::Stale)?,
            session: self.session,
            key,
            ticket,
            deadline_ns,
        };
        if self.line.is_none() || !request.valid() {
            return Err(Error::Stale);
        }
        self.fresh(ticket, deadline_ns)?;
        Ok(request)
    }

    fn owner(&mut self) -> Result<&mut (dyn Owner + 'static)> {
        self.source.as_deref_mut().ok_or(Error::Rejected)
    }
}

impl Values for Once<'_> {
    fn prepare(&mut self, output: &Output) -> Result<(Leg, Option<Initial<'_>>)> {
        let Output::Prepare {
            key,
            ticket,
            session,
            requested,
            deadline_ns,
        } = *output
        else {
            return Err(Error::Protocol);
        };
        let request = self.take(key, ticket, deadline_ns)?;
        if request.session != session {
            return Err(Error::Stale);
        }
        let grant = self
            .owner()?
            .begin(request, requested)?
            .checked(request, requested)?;
        let at = self.fresh(ticket, deadline_ns)?;
        let data = self.begin.insert(grant);
        let fields = data.offer.as_ref().map(|offer| InitialFields {
            user: &offer.user,
            call_id: &offer.call,
            ids: Ids {
                primary: offer.paths.primary,
                backup: offer.paths.backup,
            },
        });
        self.line.as_deref_mut().ok_or(Error::Stale)?.prepare(
            request.scope.into(),
            output,
            at,
            data.leg,
            fields,
        )
    }

    fn protected(&mut self, h: registration::Handoff) -> Result<(u64, Leg, EndpointFields<'_>)> {
        let request = self.take(h.key, h.ticket, h.deadline_ns)?;
        if !self.session.contains(h.selected.peer) || h.selected.id == 0 || h.client_port == 0 {
            return Err(Error::Stale);
        }
        let grant = self
            .owner()?
            .protected(request, h.selected, h.client_port)?
            .checked(request, h.selected, h.client_port)?;
        self.fresh(h.ticket, h.deadline_ns)?;
        let data = self.protected.insert(grant);
        Ok((
            data.route,
            data.leg,
            EndpointFields {
                client_port: data.client,
                proxy_port: data.proxy,
                server: &data.server,
                naming: data.naming,
            },
        ))
    }

    fn record(&mut self, sub: &Submission) -> Result<Datagram<'_>> {
        let request = self.take(sub.key, sub.ticket, sub.deadline_ns)?;
        if sub.attempt == 0 || sub.path.id == 0 || !self.session.contains(sub.path.peer) {
            return Err(Error::Stale);
        }
        let grant = self
            .owner()?
            .datagram(request, sub.path, sub.attempt)?
            .checked(request, sub.path, sub.attempt)?;
        self.fresh(sub.ticket, sub.deadline_ns)?;
        let data = self.record.insert(grant);
        Ok(Datagram {
            bytes: &data.bytes,
            channel: data.channel.take(),
        })
    }
}
