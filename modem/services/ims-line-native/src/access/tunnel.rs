// SPDX-License-Identifier: GPL-2.0-or-later
//! Join the SWu provider's verified configuration and the route owner's
//! separate installation receipt. These projections do no packet parsing,
//! cryptography, route installation or socket I/O. Never log endpoints.
use super::{Calls, Cellular, Error, Result, Scope, Stage, Ticket, Turn};
use crate::Session;
use std::net::{IpAddr, Ipv6Addr};
use std::num::{NonZeroU32, NonZeroU64};

/// Metadata from the trusted provider after peer and SIM authentication,
/// CHILD_SA setup and inner address assignment. A prefix alone is insufficient.
/// Use a distinct child epoch on every replacement.
pub struct Assigned<'a> {
    pub ticket: Ticket,
    pub child: NonZeroU64,
    pub established_ns: u64,
    pub until_ns: u64,
    pub authenticated: bool,
    pub local: IpAddr,
    /// RFC 7651, no implied preference order.
    pub pcscf: &'a [IpAddr],
}

/// Targeted verification on the installed protected link. The route owner
/// must verify the exact source, interface and policy for every peer.
pub struct Installed<'a> {
    pub ticket: Ticket,
    pub child: NonZeroU64,
    pub sampled_ns: u64,
    pub until_ns: u64,
    pub wlan_ifindex: NonZeroU32,
    /// None if the provider itself carries the packets of exactly these
    /// peers over sockets which are bound to wlan_ifindex. There is no
    /// interface or route then, and enforced covers that binding.
    pub tunnel_ifindex: Option<NonZeroU32>,
    pub enforced: bool,
    pub local: IpAddr,
    pub protected_peers: &'a [IpAddr],
}

/// Keep with the admitted transport owner, never the public MM projection.
pub struct Tunnel {
    ticket: Ticket,
    bound: Bound,
}

impl Tunnel {
    /// Comparison only. A daemon event cannot create this receipt.
    pub(super) fn matches(
        &self,
        ticket: Ticket,
        child: NonZeroU64,
        local: Ipv6Addr,
        ifindex: NonZeroU32,
    ) -> bool {
        self.ticket == ticket
            && self.bound.child == child
            && self.bound.session.local() == local
            && self.bound.ifindex == Some(ifindex)
    }
}

/// For a single reserved registration only. Requires separate IWLAN
/// signaling and media support, not a cellular network observation.
pub struct Bound {
    pub child: NonZeroU64,
    pub ifindex: Option<NonZeroU32>,
    pub session: Session,
}

fn ipv6(address: IpAddr) -> Result<Ipv6Addr> {
    let IpAddr::V6(v) = address else {
        return Err(Error::Unsupported);
    };
    if v.is_multicast()
        || v.is_unicast_link_local()
        || v.is_loopback()
        || v.is_unspecified()
        || v.to_ipv4().is_some()
    {
        return Err(Error::InvalidArgs);
    }
    Ok(v)
}

fn verify(
    assigned: Assigned<'_>,
    installed: Installed<'_>,
    issued: u64,
    now: u64,
) -> Result<(Tunnel, u64)> {
    let until = assigned.until_ns.min(installed.until_ns);
    if assigned.ticket != installed.ticket
        || assigned.child != installed.child
        || assigned.established_ns < issued
        || assigned.established_ns > installed.sampled_ns
        || installed.sampled_ns > now
        || now >= until
    {
        return Err(Error::Stale);
    }
    if !assigned.authenticated
        || !installed.enforced
        || installed.wlan_ifindex != assigned.ticket.network().ifindex
        || installed.tunnel_ifindex == Some(installed.wlan_ifindex)
        || assigned.local != installed.local
    {
        return Err(Error::Rejected);
    }
    let local = ipv6(assigned.local)?;
    // The existing Session supports one or two distinct IPv6 P-CSCFs.
    // Reject partial or ambiguous sets instead of silently truncating.
    let (a, b) = match assigned.pcscf {
        [first] => (*first, None),
        [first, second] if first != second => (*first, Some(*second)),
        _ => return Err(Error::InvalidArgs),
    };
    if installed.protected_peers.len() != assigned.pcscf.len()
        || assigned.pcscf.contains(&assigned.local)
        || !assigned
            .pcscf
            .iter()
            .all(|ip| installed.protected_peers.contains(ip))
    {
        return Err(Error::Rejected);
    }
    let session =
        Session::new(local, ipv6(a)?, b.map(ipv6).transpose()?).ok_or(Error::InvalidArgs)?;
    let bound = Bound {
        child: assigned.child,
        ifindex: installed.tunnel_ifindex,
        session,
    };
    Ok((
        Tunnel {
            ticket: assigned.ticket,
            bound,
        },
        until,
    ))
}

impl Turn<'_> {
    /// An incomplete or conflicting result retires this exact reservation.
    pub fn connected(
        &mut self,
        assigned: Assigned<'_>,
        installed: Installed<'_>,
    ) -> Result<Tunnel> {
        let now = self.owner.now;
        let p = self.owner.path(assigned.ticket)?;
        if !matches!(p.stage, Stage::Connecting) {
            return Err(Error::WrongState);
        }
        // A monitored association must have been established only after
        // all event types were subscribed on this exact stream.
        let issued = match &p.monitor {
            None => p.requested_ns,
            Some(m) => match m.subscribed_ns {
                Some(at) => at,
                None => {
                    p.invalidate();
                    return Err(Error::WrongState);
                }
            },
        };
        let (tunnel, until_ns) =
            verify(assigned, installed, issued, now).inspect_err(|_| p.invalidate())?;
        p.tunnel_until = until_ns;
        p.deadline = if p.monitor.is_some() {
            p.deadline.min(until_ns)
        } else {
            until_ns
        };
        p.stage = Stage::Connected;
        Ok(tunnel)
    }

    /// The registration owner allocates both epochs before dispatch. Borrow
    /// to avoid losing the other slot's tunnel on a mismatched receipt.
    /// The stage transition only permits one successful attachment.
    pub fn attach(&mut self, ticket: Ticket, scope: Scope, tunnel: &Tunnel) -> Result<Bound> {
        let available = self
            .line(ticket.owner.slot)
            .is_some_and(|s| s.cellular == Cellular::Unavailable);
        let p = self.owner.path(ticket)?;
        if !matches!(p.stage, Stage::Registering) {
            return Err(Error::WrongState);
        }
        if !p.current(self.stream_quiet[ticket.owner.slot as usize]) {
            return Err(Error::InProgress);
        }
        if ticket != tunnel.ticket
            || self.sample.calls != Calls::Idle
            || !available
            || scope.binding != ticket.owner
            || scope.worker_epoch == 0
            || scope.registration_epoch == 0
        {
            p.invalidate();
            return Err(Error::Stale);
        }
        p.stage = Stage::Bound(scope);
        Ok(Bound {
            child: tunnel.bound.child,
            ifindex: tunnel.bound.ifindex,
            session: tunnel.bound.session,
        })
    }
}
