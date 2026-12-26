// SPDX-License-Identifier: GPL-2.0-or-later
//! One SWu path per SIM behind the reservations of the access selector. The
//! selector decides, this module only carries a decision out and reports its
//! end. It never starts, retries or moves anything by itself.
use super::{air, Binding, Result, Slot};
use a22x_ims_access::{
    swu::{End, Path},
    Modem, Net, Socket,
};
use a22x_ims_line_native::{
    access::{Assigned, Bound, Installed, Sample, Selector, Ticket, Tunnel, Turn, Work},
    Scope,
};
use std::{
    io,
    net::{IpAddr, Ipv6Addr},
    num::NonZeroU64,
};

enum Stage {
    Opening,
    /// The ePDG has proven itself. Attach once the selector agrees.
    Connected(Tunnel),
    Attached,
    Releasing,
}

struct Lane {
    ticket: Ticket,
    /// None if the uplink had no socket for it. It ends like a lost path.
    path: Option<Path>,
    stage: Stage,
    /// A client which uses this path. It leaves before the path closes.
    guest: Option<air::Shared>,
    /// Then the path closes without waiting for it any longer.
    leave_ns: Option<u64>,
}

/// The registration owner needs this long at most for its goodbye, when the
/// registrar does not answer.
const LEAVE_NS: u64 = 50_000_000_000;

/// A registration owner may start on this line, with this network only.
pub(super) struct Admission {
    pub(super) ticket: Ticket,
    pub(super) bound: Bound,
    pub(super) net: Box<dyn Net>,
}

#[derive(Default)]
pub(super) struct Carrier {
    lanes: [Option<Lane>; 2],
    /// Never reused, also not by the other line.
    child: u64,
}

impl Lane {
    fn over(&self) -> bool {
        self.path.as_ref().is_none_or(|p| p.ended().is_some())
    }
}

impl Carrier {
    /// Why the path of this line is over, until it is finished.
    pub(super) fn ended(&self, slot: Slot) -> Option<End> {
        let lane = self.lanes[slot as usize].as_ref()?;
        // A path without a socket has never had a network.
        lane.path.as_ref().map_or(Some(End::Network), Path::ended)
    }

    /// Whether the ePDG of this line has shown its certificate, once it is
    /// proven at all, and which payloads its first answer had.
    pub(super) fn heard(&self, slot: Slot) -> Option<(Option<bool>, &str)> {
        let path = self.lanes[slot as usize].as_ref()?.path.as_ref()?;
        let certified = path.assignment().map(|a| a.certified);
        Some((certified, path.seen()))
    }

    /// Tell the ePDG once, without waiting. For a card which has left, and
    /// for the end of the service.
    pub(super) fn abandon(&mut self, slot: Slot, now: u64) {
        if let Some(guest) = self.lanes[slot as usize]
            .as_mut()
            .and_then(|l| l.guest.take())
        {
            let mut guest = guest.borrow_mut();
            (guest.up, guest.leave) = (false, true);
        }
        if let Some(path) = self.path(slot) {
            path.close(now);
            path.network_lost();
        }
    }

    /// The tunnel of this line, and the interface below it.
    #[cfg(all(feature = "swu", not(test)))]
    pub(super) fn standing(
        &self,
        slot: Slot,
    ) -> Option<(std::num::NonZeroU32, a22x_ims_access::swu::Standing)> {
        let lane = self.lanes[slot as usize].as_ref()?;
        let index = lane.ticket.network().ifindex;
        Some((index, lane.path.as_ref()?.standing()?))
    }

    pub(super) fn owner(&self, slot: Slot) -> Option<Binding> {
        Some(self.lanes[slot as usize].as_ref()?.ticket.binding())
    }

    pub(super) fn fds(&self) -> Vec<std::os::fd::RawFd> {
        let paths = self.lanes.iter().flatten().filter_map(|l| l.path.as_ref());
        paths.flat_map(Path::fds).collect()
    }

    pub(super) fn deadline(&self) -> Option<u64> {
        let lanes = || self.lanes.iter().flatten();
        let paths = lanes().filter_map(|l| l.path.as_ref()?.deadline_ns());
        paths.chain(lanes().filter_map(|l| l.leave_ns)).min()
    }

    /// Move the packets of one line. modem is the port of the same SIM.
    pub(super) fn poll(&mut self, slot: Slot, now: u64, modem: &mut dyn Modem) {
        let Some(lane) = self.lanes[slot as usize].as_mut() else {
            return;
        };
        if let Some(path) = &mut lane.path {
            path.poll(now, modem);
        }
        let over = lane.over();
        if let Some(guest) = &lane.guest {
            let mut guest = guest.borrow_mut();
            guest.up &= !over;
            let late = lane.leave_ns.is_some_and(|t| now >= t);
            let gone = guest.gone || late;
            drop(guest);
            if gone {
                lane.guest = None;
                lane.leave_ns = None;
                if let Some(path) = &mut lane.path {
                    path.close(now);
                }
            }
        }
    }

    /// A client serves this line from now on.
    pub(super) fn host(&mut self, slot: Slot, guest: air::Shared) {
        if let Some(lane) = &mut self.lanes[slot as usize] {
            lane.guest = Some(guest);
        }
    }

    pub(super) fn guest(&self, slot: Slot) -> Option<&air::Shared> {
        self.lanes[slot as usize].as_ref()?.guest.as_ref()
    }

    /// Another registration owner on the same path, after the first is gone.
    #[cfg_attr(test, allow(dead_code))]
    pub(super) fn net(&self, slot: Slot) -> Option<Box<dyn Net>> {
        let path = self.lanes[slot as usize].as_ref()?.path.as_ref()?;
        path.net(Box::new(a22x_ims_access::Linux::new(slot)))
    }

    /// The two ports of a call, for its media and for their reports.
    pub(super) fn media(
        &self,
        slot: Slot,
        own: u16,
        peer: (Ipv6Addr, u16),
    ) -> io::Result<[Box<dyn Socket>; 2]> {
        let lane = self.lanes[slot as usize].as_ref();
        let path = lane.and_then(|l| l.path.as_ref());
        let path = path.ok_or(io::ErrorKind::NotConnected)?;
        let port = |n: u16| path.media(peer.0, (own + n, peer.1 + n));
        Ok([port(0)?, port(1)?])
    }

    fn path(&mut self, slot: Slot) -> Option<&mut Path> {
        self.lanes[slot as usize].as_mut()?.path.as_mut()
    }

    /// Before the selector's turn: a path which has ended, or whose uplink is
    /// no longer the current one, loses its reservation. Only its own.
    pub(super) fn observe(&mut self, selector: &mut Selector, sample: &Sample) -> Result<()> {
        for lane in self.lanes.iter_mut().flatten() {
            if sample.wlan != Some(lane.ticket.network()) {
                if let Some(path) = &mut lane.path {
                    path.network_lost();
                }
            }
            if lane.over() && !matches!(lane.stage, Stage::Releasing) {
                selector.revoke(lane.ticket)?;
            }
        }
        Ok(())
    }

    /// At most one step of one line. open creates the path of a new ticket
    /// on its own uplink, and scope allocates the epochs of its worker.
    pub(super) fn act(
        &mut self,
        slot: Slot,
        turn: &mut Turn<'_>,
        (now, deadline): (u64, u64),
        open: impl FnOnce(Ticket) -> Option<Path>,
        scope: impl FnOnce(Ticket) -> Scope,
    ) -> Result<Option<Admission>> {
        let lane = &mut self.lanes[slot as usize];
        if let Some(l) = lane.as_mut().filter(|l| matches!(l.stage, Stage::Opening)) {
            if let Some(a) = l.path.as_ref().and_then(Path::assignment) {
                self.child += 1;
                let child = NonZeroU64::MIN.saturating_add(self.child);
                let pcscf: Vec<IpAddr> = a.pcscf.iter().map(|ip| IpAddr::V6(*ip)).collect();
                let network = l.ticket.network();
                // The path lives in this process, so its end is an event and
                // not a lease. observe() revokes it in the same turn.
                let tunnel = turn.connected(
                    Assigned {
                        ticket: l.ticket,
                        child,
                        established_ns: now,
                        until_ns: u64::MAX,
                        authenticated: true,
                        local: a.local.into(),
                        pcscf: &pcscf,
                    },
                    Installed {
                        ticket: l.ticket,
                        child,
                        sampled_ns: now,
                        until_ns: u64::MAX,
                        wlan_ifindex: network.ifindex,
                        tunnel_ifindex: None,
                        enforced: true,
                        local: a.local.into(),
                        protected_peers: &pcscf,
                    },
                );
                if let Ok(tunnel) = tunnel {
                    l.stage = Stage::Connected(tunnel);
                }
            }
        }
        match turn.reserve(slot, deadline)? {
            Some(Work::Connect(ticket)) => {
                *lane = Some(Lane {
                    ticket,
                    path: open(ticket),
                    stage: Stage::Opening,
                    guest: None,
                    leave_ns: None,
                });
            }
            Some(Work::Register(ticket)) => {
                let Some(l) = lane else { return Ok(None) };
                let Stage::Connected(tunnel) = std::mem::replace(&mut l.stage, Stage::Attached)
                else {
                    return Ok(None);
                };
                let bound = turn.attach(ticket, scope(ticket), &tunnel)?;
                let streams = Box::new(a22x_ims_access::Linux::new(slot));
                let net = l.path.as_ref().and_then(|p| p.net(streams));
                return Ok(net.map(|net| Admission { ticket, bound, net }));
            }
            Some(Work::Release(_)) => {
                if let Some(l) = lane {
                    l.stage = Stage::Releasing;
                    if let Some(guest) = &l.guest {
                        guest.borrow_mut().leave = true;
                        l.leave_ns = Some(now + LEAVE_NS);
                    } else if let Some(path) = &mut l.path {
                        path.close(now);
                    }
                }
            }
            None => {}
        }
        Ok(None)
    }

    /// After the turn. The returned ticket has no socket, key or packet left,
    /// and its line belongs to the cellular owner again.
    pub(super) fn finish(&mut self, slot: Slot, selector: &mut Selector) -> Result<Option<Ticket>> {
        let lane = &mut self.lanes[slot as usize];
        if !lane
            .as_ref()
            .is_some_and(|l| matches!(l.stage, Stage::Releasing) && l.over() && l.guest.is_none())
        {
            return Ok(None);
        }
        let Some(l) = lane.take() else {
            return Ok(None);
        };
        selector.drained(l.ticket)?;
        Ok(Some(l.ticket))
    }
}

#[cfg(test)]
#[path = "ims_swu_tests.rs"]
mod tests;
