// SPDX-License-Identifier: GPL-2.0-or-later
//! Optional passive strongSwan VICI monitor. Operates on complete frames
//! from a trusted local transport supplied by the single MM owner. It never
//! opens sockets or submits commands. It cannot provide SIM authentication,
//! P-CSCF configuration, route installation, registration or media evidence.
use super::{Error, Fence, Result, Selector, Stage, Ticket, Tunnel, Turn};
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;

mod event;
use event::{Child, Event, Ike};
mod port;
pub use port::{Interest, Port, Step};
mod wire;
pub use wire::frame_len;
use wire::Frame;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Update {
    Confirmed,
    Subscribed,
    Unrelated,
    Partial,
    /// Two correlated status events. No authorization follows from this.
    Pair,
    Retired,
}

/// Supplied separately by the trusted transport and route owners. The VICI
/// XFRM interface ID is distinct from Linux's link index.
pub struct Association {
    pub daemon: NonZeroU64,
    pub ike: NonZeroU64,
    pub xfrm_id: NonZeroU32,
    pub ifindex: NonZeroU32,
}

/// The daemon epoch is shared by this owner's streams and changes on a
/// daemon restart. IKE and CHILD identifiers have distinct namespaces.
#[derive(Clone, Copy)]
pub(super) struct Pair {
    daemon: NonZeroU64,
    ike: NonZeroU64,
    child: NonZeroU64,
}

impl Pair {
    fn overlaps(self, peer: Self) -> bool {
        self.daemon == peer.daemon && (self.ike == peer.ike || self.child == peer.child)
    }
}

/// One fresh stream and a unique pair of configuration names per attempt.
/// The external owner verifies the local peer before admission and calls
/// disconnect on any loss of stream, daemon epoch or event continuity.
#[must_use]
pub struct Monitor {
    ticket: Ticket,
    channel: Option<Arc<()>>,
    daemon: NonZeroU64,
    started_ns: u64,
    until_ns: u64,
    ike_name: String,
    child_name: String,
    subscriptions: usize,
    pending: bool,
    ike: Option<Ike>,
    child: Option<Child>,
}

impl Monitor {
    /// Select VICI before the provider starts. After this point, even a
    /// valid tunnel remains fenced until separate event corroboration.
    pub fn begin(turn: &mut Turn<'_>, ticket: Ticket, daemon: NonZeroU64) -> Result<Self> {
        let started_ns = turn.owner.now;
        let p = turn.owner.path(ticket)?;
        if p.monitor.is_some() || !matches!(p.stage, Stage::Connecting) {
            return Err(Error::WrongState);
        }
        let active = Arc::new(());
        p.monitor = Some(Fence {
            active: Arc::downgrade(&active),
            subscribed_ns: None,
            pair: None,
            streamed: false,
        });
        let label = format!("iwlan-{:x}-{:x}", ticket.run, ticket.serial);
        Ok(Self {
            ticket,
            channel: Some(active),
            daemon,
            started_ns,
            until_ns: u64::MAX,
            ike_name: format!("{label}-ike"),
            child_name: format!("{label}-ims"),
            subscriptions: 0,
            pending: false,
            ike: None,
            child: None,
        })
    }

    /// Opaque per-attempt labels, independent of subscriber and WLAN data.
    pub fn names(&self) -> (&str, &str) {
        (&self.ike_name, &self.child_name)
    }

    /// VICI confirmations are unnamed. Allow only one outstanding request.
    /// This can only encode the five fixed lifecycle event subscriptions.
    pub fn subscribe(&mut self) -> Result<Option<Vec<u8>>> {
        if self.channel.is_none() {
            return Err(Error::Stale);
        }
        if self.pending {
            return Err(Error::InProgress);
        }
        let bytes = wire::subscription(self.subscriptions);
        self.pending = bytes.is_some();
        Ok(bytes)
    }

    pub fn subscribed(&self) -> bool {
        self.channel.is_some() && self.subscriptions == wire::NAMES.len()
    }

    fn expire(&mut self, seconds: u64, now: u64) -> Result<()> {
        if seconds != u64::MAX {
            let ns = seconds.checked_mul(1_000_000_000).ok_or(Error::Protocol)?;
            // Age from observer creation rather than local packet delivery.
            let until = self.started_ns.checked_add(ns).ok_or(Error::Protocol)?;
            self.until_ns = self.until_ns.min(until);
        }
        if self.until_ns <= now {
            return Err(Error::Timeout);
        }
        Ok(())
    }

    fn active(&self, turn: &mut Turn<'_>, daemon: NonZeroU64) -> Result<()> {
        if self.channel.is_none() || self.daemon != daemon || turn.owner.now >= self.until_ns {
            return Err(Error::Stale);
        }
        if matches!(
            turn.owner.path(self.ticket)?.stage,
            Stage::Invalid | Stage::Releasing
        ) {
            return Err(Error::Stale);
        }
        Ok(())
    }

    fn packet(&mut self, now: u64, bytes: &[u8]) -> Result<Update> {
        let (name, root) = match wire::parse(bytes)? {
            Frame::Confirm => {
                if !self.pending {
                    return Err(Error::Protocol);
                }
                self.pending = false;
                self.subscriptions += 1;
                return Ok(if self.subscribed() {
                    Update::Subscribed
                } else {
                    Update::Confirmed
                });
            }
            Frame::Event(name, root) => (name, root),
        };
        match event::decode(name, &root, &self.ike_name, &self.child_name)? {
            Event::Unrelated => return Ok(Update::Unrelated),
            Event::Retire => return Ok(Update::Retired),
            _ if !self.subscribed() => return Err(Error::WrongState),
            Event::Ike(ike, ttl) if self.ike.is_none() => {
                self.expire(ttl, now)?;
                self.ike = Some(ike);
            }
            Event::Child(child, ttl) if self.child.is_none() => {
                self.expire(ttl, now)?;
                self.child = Some(child);
            }
            _ => return Err(Error::Stale),
        }
        let (Some(ike), Some(child)) = (&self.ike, &self.child) else {
            return Ok(Update::Partial);
        };
        if ike.id != child.ike || ike.local.is_some_and(|ip| ip != child.local) {
            return Err(Error::Stale);
        }
        Ok(Update::Pair)
    }

    /// Consume exactly one full framed event. Conflicting or malformed
    /// evidence retires only this ticket. No new connection is attempted.
    pub fn receive(
        &mut self,
        turn: &mut Turn<'_>,
        daemon: NonZeroU64,
        frame: &[u8],
    ) -> Result<Update> {
        let result = self.active(turn, daemon).and_then(|_| {
            let update = self.packet(turn.owner.now, frame)?;
            if update == Update::Subscribed {
                let now = turn.owner.now;
                let path = turn.owner.path(self.ticket)?;
                let monitor = path.monitor.as_mut().ok_or(Error::WrongState)?;
                monitor.subscribed_ns = Some(now);
            }
            Ok(update)
        });
        if matches!(result, Err(_) | Ok(Update::Retired)) {
            self.disconnect(turn.owner);
        }
        result
    }

    /// Compare a previously authenticated and independently routed receipt.
    /// No constructor for Tunnel is provided by this adapter. Before any
    /// registration, cap the existing deadline by both observed SA limits.
    pub fn corroborate(
        &mut self,
        turn: &mut Turn<'_>,
        assigned: &Tunnel,
        association: Association,
    ) -> Result<()> {
        let result = self.check(turn, assigned, association);
        if matches!(result, Err(e) if e != Error::InProgress) {
            self.disconnect(turn.owner);
        }
        result
    }

    fn check(
        &self,
        turn: &mut Turn<'_>,
        assigned: &Tunnel,
        association: Association,
    ) -> Result<()> {
        self.active(turn, association.daemon)?;
        let (Some(ike), Some(child)) = (&self.ike, &self.child) else {
            return Err(Error::InProgress);
        };
        // A second label or interface cannot turn a peer's association
        // into evidence for this SIM. Hold identifiers until exact drain.
        let pair = Pair {
            daemon: self.daemon,
            ike: ike.id,
            child: child.id,
        };
        if turn.owner.lanes.iter().flatten().any(|lane| {
            lane.ticket != self.ticket
                && lane
                    .monitor
                    .as_ref()
                    .and_then(|m| m.pair)
                    .is_some_and(|peer| pair.overlaps(peer))
        }) {
            return Err(Error::Stale);
        }
        let p = turn.owner.path(self.ticket)?;
        let monitor = p.monitor.as_mut().ok_or(Error::Stale)?;
        if monitor.pair.is_some() || !matches!(p.stage, Stage::Connected) {
            return Err(Error::WrongState);
        }
        if association.ike != ike.id
            || association.xfrm_id != child.xfrm
            || !assigned.matches(self.ticket, child.id, child.local, association.ifindex)
        {
            return Err(Error::Stale);
        }
        p.tunnel_until = p.tunnel_until.min(self.until_ns);
        p.deadline = p.tunnel_until;
        monitor.pair = Some(pair);
        Ok(())
    }

    /// Call on EOF, peer loss or an unresolvable framing error.
    pub fn disconnect(&mut self, owner: &mut Selector) {
        self.channel = None;
        self.ike = None;
        self.child = None;
        // A replaced owner cannot be revoked by this stale event channel.
        let _ = owner.revoke(self.ticket);
    }
}
