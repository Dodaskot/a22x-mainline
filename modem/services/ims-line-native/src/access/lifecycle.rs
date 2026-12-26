// SPDX-License-Identifier: GPL-2.0-or-later
//! Passive IWLAN lifecycle for an existing two-line IMS owner. Each owner
//! turn must supply a new coherent cut. The only stream operations here are
//! the existing VICI subscriptions and reads, one nonblocking step at a time.
//! No cellular worker or dialog handle, transport command or retry API.
use super::vici::{Association, Interest, Port, Step, Update};
use super::{
    Assigned, Bound, Calls, Cellular, Choice, Destination, Error, Installed, Media, Result, Sample,
    Scope, Selector, Slot, Stage, Ticket, Turn, Work,
};
use crate::{Line, Session};
use std::io::{Read, Write};
use std::net::IpAddr;
use std::num::{NonZeroU32, NonZeroU64};

/// Minted only after both owners and the drained event stream agree. Retain
/// the original value alongside the actual IWLAN worker reservation. Never
/// reconstruct it from process counters, the selected data SIM or VICI.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Lease {
    ticket: Ticket,
    scope: Scope,
    child: NonZeroU64,
    link: NonZeroU32,
    xfrm: NonZeroU32,
}

impl Lease {
    pub fn ticket(self) -> Ticket {
        self.ticket
    }
    pub fn scope(self) -> Scope {
        self.scope
    }
}

mod policy;
pub use policy::{Access, Publication, Services, Usage, WifiProfile};
mod worker;
pub use worker::{Process, Progress, Worker};

/// The interface owner must check the actual protected link every turn.
/// Unknown is never a positive receipt, including during cleanup.
pub enum Bearer<'a> {
    Unknown,
    Absent,
    Up {
        route: Installed<'a>,
        xfrm: NonZeroU32,
    },
}

pub struct Status<'a> {
    /// Exact resolved home including MNC width, independent of the FQDN.
    pub home: Option<&'a str>,
    pub worker: Worker,
    pub bearer: Bearer<'a>,
    pub publication: Option<Publication>,
}

impl Status<'_> {
    fn voice_publication(&self, k: Lease, sequence: NonZeroU64, now: u64) -> Option<Publication> {
        self.publication
            .filter(|p| self.worker.registered(k) && p.current(k, sequence, now))
    }
}

/// Monotonic sequence from the MM owner, even on equal BOOTTIME readings.
/// The daemon epoch is common to both streams and never reused on restart.
pub struct Observation<'a> {
    pub sequence: NonZeroU64,
    pub sample: Sample,
    pub daemon: Option<NonZeroU64>,
    pub status: [Status<'a>; 2],
}

/// A verified SIP grant for this exact reservation, observed in this cut.
pub struct Grant {
    pub lease: Lease,
    pub sequence: NonZeroU64,
    pub until_ns: u64,
}

/// An independently confirmed voice route, fresh in the same cut. A grant
/// cannot be used in place of a media observation.
pub struct Voice {
    pub lease: Lease,
    pub sequence: NonZeroU64,
    pub until_ns: u64,
}

/// Scope of a one-shot release request. Keep this with the cleanup journal.
#[must_use]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Retirement {
    ticket: Ticket,
    lease: Option<Lease>,
    issued: NonZeroU64,
}

impl Retirement {
    pub fn ticket(self) -> Ticket {
        self.ticket
    }
    pub fn worker(self) -> Option<Lease> {
        self.lease
    }
}

struct Active {
    lease: Lease,
    session: Session,
    checked_ns: u64,
    previous: Worker,
}

impl Active {
    fn observe(&mut self, status: &Status<'_>, now: u64) -> bool {
        let k = self.lease;
        let worker_current = status.worker.follows(k, self.previous);
        let Bearer::Up { route, xfrm } = &status.bearer else {
            return false;
        };
        let peers = route.protected_peers;
        let proxies = self.session.backup().map_or_else(
            || peers == [IpAddr::V6(self.session.primary())],
            |backup| {
                peers.len() == 2
                    && peers.contains(&IpAddr::V6(self.session.primary()))
                    && peers.contains(&IpAddr::V6(backup))
            },
        );
        if !worker_current
            || *xfrm != k.xfrm
            || route.ticket != k.ticket
            || route.child != k.child
            || route.wlan_ifindex != k.ticket.network().ifindex
            || route.tunnel_ifindex != Some(k.link)
            || !route.enforced
            || route.local != IpAddr::V6(self.session.local())
            || !proxies
            || route.sampled_ns < self.checked_ns
            || route.sampled_ns > now
            || now >= route.until_ns
        {
            return false;
        }
        self.previous = status.worker;
        self.checked_ns = route.sampled_ns;
        true
    }
}

struct Watch<S> {
    ticket: Ticket,
    line: Line,
    daemon: NonZeroU64,
    port: Port<S>,
    paired: bool,
    active: Option<Active>,
    releasing: Option<Retirement>,
}

/// Retain for one MM lifetime. No access to the underlying selector escapes.
pub struct Supervisor<S> {
    selector: Selector,
    sequence: u64,
    // MM attach serials are monotonic within a run. Keep each slot's last
    // issued worker through drain so stale process reports cannot be rebound.
    last_worker: [u64; 2],
    watches: [Option<Watch<S>>; 2],
}

pub struct Round<'a, 'b, S> {
    turn: Turn<'a>,
    last_worker: &'a mut [u64; 2],
    watches: &'a mut [Option<Watch<S>>; 2],
    observation: Observation<'b>,
}

impl<S: Read + Write> Supervisor<S> {
    pub fn new(run: NonZeroU64) -> Self {
        Self {
            selector: Selector::new(run),
            sequence: 0,
            last_worker: [0; 2],
            watches: [None, None],
        }
    }

    pub fn turn<'a, 'b>(
        &'a mut self,
        now: u64,
        observation: Observation<'b>,
    ) -> Result<Round<'a, 'b, S>> {
        if observation.sequence.get() <= self.sequence {
            return Err(Error::Stale);
        }
        self.sequence = observation.sequence.get();
        let turn = self.selector.turn(now, observation.sample)?;
        for (watch, status) in self.watches.iter_mut().zip(&observation.status) {
            let Some(w) = watch else {
                continue;
            };
            let path = turn.owner.path(w.ticket)?;
            if matches!(path.stage, Stage::Invalid | Stage::Releasing) {
                continue;
            }
            let valid = observation.daemon == Some(w.daemon)
                && status.home == Some(w.line.home.as_ref())
                && match &mut w.active {
                    None => status.worker == Worker::VACANT,
                    Some(a) => a.observe(status, now),
                };
            if !valid {
                path.invalidate();
            } else if let Some(active) = &w.active {
                if let Stage::Registered(scope) = path.stage {
                    if status
                        .voice_publication(active.lease, observation.sequence, now)
                        .is_none()
                    {
                        // Only the voice offer is withdrawn. The owner may
                        // still have SMS on this bearer or an ongoing call.
                        // A later voice publication needs a fresh grant.
                        path.stage = Stage::Bound(scope);
                    }
                }
                if let Bearer::Up { route, .. } = &status.bearer {
                    // A shorter route lifetime also bounds any later grant.
                    path.tunnel_until = path.tunnel_until.min(route.until_ns);
                    path.deadline = path.deadline.min(path.tunnel_until);
                }
            }
        }
        Ok(Round {
            turn,
            last_worker: &mut self.last_worker,
            watches: &mut self.watches,
            observation,
        })
    }
}

impl<S: Read + Write> Round<'_, '_, S> {
    fn available(&self, slot: Slot) -> bool {
        self.turn.sample.calls == Calls::Idle
            && self
                .turn
                .line(slot)
                .is_some_and(|s| s.cellular == Cellular::Unavailable)
    }

    /// Take an admitted, unbuffered nonblocking stream. The caller must
    /// already have validated the local peer. No discovery or connect here.
    pub fn open(&mut self, slot: Slot, line: Line, stream: S, deadline_ns: u64) -> Result<Ticket> {
        let i = slot as usize;
        let daemon = self.observation.daemon.ok_or(Error::Stale)?;
        let current = self.turn.line(slot).ok_or(Error::Stale)?;
        let status = &self.observation.status[i];
        if current.owner != line.binding() || status.home != Some(line.home.as_ref()) {
            return Err(Error::Stale);
        }
        line.home_epdg(current.owner)?;
        if self.watches[i].is_some()
            || status.worker != Worker::VACANT
            || !matches!(status.bearer, Bearer::Absent)
        {
            return Err(Error::InProgress);
        }
        let Some(Work::Connect(ticket)) = self.turn.reserve(slot, deadline_ns)? else {
            return Err(Error::InProgress);
        };
        // At this point no command has left the owner. If initialization
        // fails, retire the unused ticket without manufacturing a receipt.
        let port = Port::new(&mut self.turn, ticket, daemon, stream).inspect_err(|_| {
            self.turn.owner.lanes[i] = None;
            self.turn.owner.retired[i] = Some(ticket);
        })?;
        self.watches[i] = Some(Watch {
            ticket,
            line,
            daemon,
            port,
            paired: false,
            active: None,
            releasing: None,
        });
        Ok(ticket)
    }

    fn watch(&self, t: Ticket) -> Result<&Watch<S>> {
        self.watches[t.binding().slot as usize]
            .as_ref()
            .filter(|w| w.ticket == t)
            .ok_or(Error::Stale)
    }

    pub fn names(&self, ticket: Ticket) -> Result<(&str, &str)> {
        Ok(self.watch(ticket)?.port.names())
    }

    pub fn interest(&self, ticket: Ticket) -> Result<Interest> {
        Ok(self.watch(ticket)?.port.interest())
    }

    pub fn advance(&mut self, ticket: Ticket) -> Result<Step> {
        let w = self.watches[ticket.binding().slot as usize]
            .as_mut()
            .filter(|w| w.ticket == ticket)
            .ok_or(Error::Stale)?;
        let step = w.port.advance(&mut self.turn, w.daemon)?;
        if step == Step::Event(Update::Pair) {
            w.paired = true;
        }
        Ok(step)
    }

    // Read once more immediately before an enabling transition. A frame
    // can arrive after this same turn's background drain. Starting at a
    // known frame boundary, at most its four-byte header can be consumed.
    // Leave any body to advance(), with its original parser offset.
    fn recheck(&mut self, ticket: Ticket) -> Result<()> {
        let slot = ticket.binding().slot;
        let i = slot as usize;
        if !self.turn.stream_quiet[i] || !self.available(slot) {
            return Err(Error::InProgress);
        }
        match self.advance(ticket)? {
            Step::Wait if self.turn.stream_quiet[i] => Ok(()),
            _ => Err(Error::InProgress),
        }
    }

    /// Consume both provider receipts after VICI corroboration is possible.
    /// No LTE Network is synthesized. The owner still must launch a distinct
    /// IWLAN worker and obtain its independent registration receipt.
    pub fn admit(
        &mut self,
        ticket: Ticket,
        assigned: Assigned<'_>,
        association: Association,
        scope: Scope,
        deadline_ns: u64,
    ) -> Result<(Lease, Bound)> {
        let slot = ticket.binding().slot;
        let i = slot as usize;
        let w = self.watch(ticket)?;
        if scope.binding != ticket.binding()
            || assigned.ticket != ticket
            || scope.worker_epoch <= self.last_worker[i]
            || scope.registration_epoch == 0
            || association.daemon != w.daemon
        {
            return Err(Error::Stale);
        }
        if w.active.is_some()
            || !w.paired
            || !self.turn.stream_quiet[i]
            || !self.available(slot)
            || self.observation.status[i].worker != Worker::VACANT
        {
            return Err(Error::InProgress);
        }
        if deadline_ns <= self.turn.owner.now {
            return Err(Error::Timeout);
        }
        let Bearer::Up { route, xfrm } = &self.observation.status[i].bearer else {
            return Err(Error::InProgress);
        };
        if route.ticket != ticket || *xfrm != association.xfrm_id {
            return Err(Error::Stale);
        }
        // Keep both link namespaces exclusive until affirmative cleanup,
        // even while the old SIM is retiring.
        if self
            .watches
            .iter()
            .flatten()
            .filter_map(|w| w.active.as_ref())
            .any(|a| Some(a.lease.link) == route.tunnel_ifindex || a.lease.xfrm == *xfrm)
        {
            self.turn.owner.revoke(ticket)?;
            return Err(Error::Rejected);
        }
        self.recheck(ticket)?;
        let Bearer::Up { route, xfrm } =
            std::mem::replace(&mut self.observation.status[i].bearer, Bearer::Unknown)
        else {
            return Err(Error::WrongState);
        };
        let checked_ns = route.sampled_ns;
        let tunnel = self.turn.connected(assigned, route)?;
        let w = self.watches[i].as_mut().ok_or(Error::Stale)?;
        let attach = || -> Result<Bound> {
            w.port.corroborate(&mut self.turn, &tunnel, association)?;
            if self.turn.reserve(slot, deadline_ns)? != Some(Work::Register(ticket)) {
                return Err(Error::WrongState);
            }
            self.turn.attach(ticket, scope, &tunnel)
        };
        let bound = attach().inspect_err(|_| {
            let _ = self.turn.owner.revoke(ticket);
        })?;
        // corroborate() has compared it with the daemon's own interface.
        let link = bound.ifindex.ok_or(Error::WrongState)?;
        let lease = Lease {
            ticket,
            scope,
            child: bound.child,
            link,
            xfrm,
        };
        self.last_worker[i] = scope.worker_epoch;
        w.active = Some(Active {
            lease,
            session: bound.session,
            checked_ns,
            previous: Worker::VACANT,
        });
        Ok((lease, bound))
    }

    /// Promotion requires BOTH the worker observation and an independent
    /// SIP receipt. The event stream is only a negative guard here.
    pub fn registered(&mut self, grant: Grant) -> Result<()> {
        let k = grant.lease;
        let status = &self.observation.status[k.ticket.binding().slot as usize];
        if grant.sequence != self.observation.sequence
            || !self
                .watch(k.ticket)?
                .active
                .as_ref()
                .is_some_and(|a| a.lease == k)
        {
            return Err(Error::Stale);
        }
        if status
            .voice_publication(k, self.observation.sequence, self.turn.owner.now)
            .is_none()
        {
            return Err(Error::InProgress);
        }
        self.recheck(k.ticket)?;
        self.turn.registered(k.ticket, k.scope, grant.until_ns)
    }

    /// Only a positive IWLAN result may require one additional nonblocking
    /// read. Consume the answer synchronously. Recheck after a pause.
    pub fn choice(&mut self, slot: Slot, destination: Destination, voice: Option<Voice>) -> Choice {
        let media = voice
            .filter(|m| {
                m.sequence == self.observation.sequence
                    && self.observation.status[slot as usize]
                        .worker
                        .registered(m.lease)
            })
            .map(|m| Media {
                ticket: m.lease.ticket,
                scope: m.lease.scope,
                until_ns: m.until_ns,
            });
        let mut decision = self.turn.choice(slot, destination, media);
        if matches!(decision, Choice::Registered | Choice::Wifi { .. }) {
            let i = slot as usize;
            let Some(active) = self.watches[i].as_ref().and_then(|w| w.active.as_ref()) else {
                return Choice::Hold;
            };
            let Some(publication) = self.observation.status[i].voice_publication(
                active.lease,
                self.observation.sequence,
                self.turn.owner.now,
            ) else {
                return Choice::Hold;
            };
            if self.recheck(active.lease.ticket()).is_err() {
                return Choice::Hold;
            }
            if let Choice::Wifi { until_ns, .. } = &mut decision {
                *until_ns = (*until_ns).min(publication.until_ns);
            }
        }
        decision
    }

    /// Reserve exactly one release of a revoked IWLAN path. A busy or
    /// ambiguous dialog sample cannot issue this action on either line.
    pub fn release(&mut self, slot: Slot, deadline_ns: u64) -> Result<Option<Retirement>> {
        let Some(w) = &mut self.watches[slot as usize] else {
            return Ok(None);
        };
        if !matches!(self.turn.owner.path(w.ticket)?.stage, Stage::Invalid) {
            return Ok(None);
        }
        let Some(Work::Release(ticket)) = self.turn.reserve(slot, deadline_ns)? else {
            return Ok(None);
        };
        let request = Retirement {
            ticket,
            lease: w.active.as_ref().map(|a| a.lease),
            issued: self.observation.sequence,
        };
        w.releasing = Some(request);
        Ok(Some(request))
    }

    /// Only after external confirmation of this exact request, plus a new
    /// idle cut with both owners reporting absence. No automatic replay.
    pub fn drained(&mut self, request: Retirement) -> Result<()> {
        let i = request.ticket.binding().slot as usize;
        let status = &self.observation.status[i];
        if self.watch(request.ticket)?.releasing != Some(request) {
            return Err(Error::Stale);
        }
        if self.observation.sequence <= request.issued
            || self.turn.sample.calls != Calls::Idle
            || status.worker != Worker::VACANT
            || !matches!(status.bearer, Bearer::Absent)
        {
            return Err(Error::InProgress);
        }
        self.turn.owner.drained(request.ticket)?;
        self.watches[i] = None;
        Ok(())
    }
}
