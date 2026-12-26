// SPDX-License-Identifier: GPL-2.0-or-later
//! Idle-only IMS transport selection. The MM owner supplies a coherent cut
//! across both lines and performs all I/O. There is no timer, retry, call
//! initiation, automatic redial or mid-call handover in this module.
use super::{Binding, Error, Result, Scope, Slot};
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Weak;

pub mod lifecycle;
mod tunnel;
pub mod vici;
pub use tunnel::{Assigned, Bound, Installed, Tunnel};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cellular {
    /// A positive grant on this line. Keep the existing cellular owner.
    Registered,
    /// The owner has positively ruled out an active or pending IMS path.
    Unavailable,
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Calls {
    Idle,
    /// Includes setup, waiting, held legs, teardown and pending receipts
    /// on either SIM. The dialog owner keeps its original path.
    Busy,
    Unknown,
}

#[derive(Clone, Copy)]
pub struct Subscriber {
    pub owner: Binding,
    pub cellular: Cellular,
    /// Present only for this unlocked, current SIM with resolved HOME,
    /// user opt-in and affirmative operator, entitlement and roaming policy.
    /// Change on every policy withdrawal, renewal or HOME change.
    pub permit: Option<NonZeroU64>,
}

/// Independently observed, validated Wi-Fi link. Keep generation and
/// ifindex together, since Linux can reuse an index after a reconnect.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Uplink {
    pub epoch: NonZeroU64,
    pub ifindex: NonZeroU32,
}

#[derive(Clone, Copy)]
pub struct Sample {
    pub sampled_ns: u64,
    /// Earliest expiry across all observations, on CLOCK_BOOTTIME.
    pub until_ns: u64,
    /// Validated Wi-Fi only. Advance on rebinding, route or address change.
    pub wlan: Option<Uplink>,
    pub calls: Calls,
    /// No current, independently verified SIM means None for that slot.
    pub lines: [Option<Subscriber>; 2],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ticket {
    run: NonZeroU64,
    serial: u64,
    owner: Binding,
    wlan: Uplink,
    permit: NonZeroU64,
}

impl Ticket {
    pub fn binding(self) -> Binding {
        self.owner
    }
    pub fn network(self) -> Uplink {
        self.wlan
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    Ordinary,
    Emergency,
    Unknown,
}

/// An independently verified media route, not a SIP or tunnel receipt.
#[derive(Clone, Copy)]
pub struct Media {
    pub ticket: Ticket,
    pub scope: Scope,
    pub until_ns: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Choice {
    /// Delegate to the existing cellular path, including emergency handling.
    /// The cellular owner still checks availability and authorization.
    CellularOnly,
    /// No transport change and no new offer.
    Hold,
    /// Registration alone is insufficient to offer a voice call.
    Registered,
    /// Recheck the exact offer and current call state at dispatch.
    Wifi {
        ticket: Ticket,
        scope: Scope,
        until_ns: u64,
    },
}

#[derive(PartialEq, Eq, Debug)]
#[must_use]
pub enum Work {
    Connect(Ticket),
    Register(Ticket),
    Release(Ticket),
}

#[derive(Clone, Copy)]
enum Stage {
    Connecting,
    Connected,
    Registering,
    Bound(Scope),
    Registered(Scope),
    Invalid,
    Releasing,
}

struct Fence {
    active: Weak<()>,
    subscribed_ns: Option<u64>,
    pair: Option<vici::Pair>,
    streamed: bool,
}

struct Path {
    ticket: Ticket,
    stage: Stage,
    requested_ns: u64,
    // Optional VICI monitoring adds a check. It cannot grant a tunnel.
    monitor: Option<Fence>,
    deadline: u64,
    tunnel_until: u64,
}

impl Path {
    fn monitored(&self) -> bool {
        self.monitor
            .as_ref()
            .is_none_or(|m| m.active.upgrade().is_some())
    }
    fn current(&self, stream_quiet: bool) -> bool {
        self.monitored()
            && self
                .monitor
                .as_ref()
                .is_none_or(|m| !m.streamed || stream_quiet)
    }
    fn invalidate(&mut self) {
        if !matches!(self.stage, Stage::Releasing) {
            self.stage = Stage::Invalid;
        }
    }
}

/// One instance per MM lifetime. Use a fresh, non-reused owner run.
pub struct Selector {
    run: NonZeroU64,
    serial: u64,
    now: u64,
    sampled: u64,
    lanes: [Option<Path>; 2],
    // Draining a revoked path is not a new authorization. The owner must
    // grant a new permit for another attempt on the same line and WLAN.
    retired: [Option<Ticket>; 2],
}

pub struct Turn<'a> {
    owner: &'a mut Selector,
    sample: Sample,
    // Observed at a packet boundary in this owner turn only. Successive
    // turns can sample the same boottime, so timestamps are insufficient.
    stream_quiet: [bool; 2],
}

impl Selector {
    pub fn new(run: NonZeroU64) -> Self {
        Self {
            run,
            serial: 0,
            now: 0,
            sampled: 0,
            lanes: [None, None],
            retired: [None, None],
        }
    }

    /// Re-check both slots before consuming any external result. A quiet
    /// cellular recovery retires IWLAN. A busy call never changes paths.
    pub fn turn(&mut self, now: u64, sample: Sample) -> Result<Turn<'_>> {
        let fresh = now >= self.now
            && sample.sampled_ns != 0
            && sample.sampled_ns >= self.sampled
            && sample.sampled_ns <= now
            && now < sample.until_ns;
        self.now = self.now.max(now);
        for slot in Slot::ALL {
            if let Some(path) = self.lanes[slot as usize].as_mut() {
                let t = path.ticket;
                let usable = sample.lines[slot as usize].is_some_and(|s| {
                    s.owner == t.owner
                        && s.permit == Some(t.permit)
                        && !(sample.calls == Calls::Idle && s.cellular == Cellular::Registered)
                });
                if !fresh
                    || !usable
                    || !path.monitored()
                    || sample.wlan != Some(t.wlan)
                    || now >= path.deadline
                {
                    path.invalidate();
                }
            }
        }
        if !fresh {
            return Err(Error::Stale);
        }
        self.sampled = sample.sampled_ns;
        Ok(Turn {
            owner: self,
            sample,
            stream_quiet: [false; 2],
        })
    }

    fn path(&mut self, ticket: Ticket) -> Result<&mut Path> {
        let path = self.lanes[ticket.owner.slot as usize]
            .as_mut()
            .filter(|p| p.ticket == ticket)
            .ok_or(Error::Stale)?;
        if !path.monitored() {
            path.invalidate();
        }
        Ok(path)
    }

    /// Also used for an unknown result. Losing a receipt never causes a retry.
    pub fn revoke(&mut self, ticket: Ticket) -> Result<()> {
        self.path(ticket)?.invalidate();
        Ok(())
    }

    /// Proof from the sole transport owner that the exact path is gone.
    pub fn drained(&mut self, ticket: Ticket) -> Result<()> {
        if !matches!(self.path(ticket)?.stage, Stage::Releasing) {
            return Err(Error::WrongState);
        }
        self.lanes[ticket.owner.slot as usize] = None;
        self.retired[ticket.owner.slot as usize] = Some(ticket);
        Ok(())
    }
}

impl Turn<'_> {
    fn line(&self, slot: Slot) -> Option<Subscriber> {
        self.sample.lines[slot as usize].filter(|s| s.owner.slot == slot && s.owner.generation != 0)
    }

    /// Inspect a new call only. This never dispatches anything or moves
    /// existing dialogs. A failed classification cannot use IWLAN.
    pub fn choice(&self, slot: Slot, destination: Destination, media: Option<Media>) -> Choice {
        if destination == Destination::Emergency {
            return Choice::CellularOnly;
        }
        if destination != Destination::Ordinary || self.sample.calls != Calls::Idle {
            return Choice::Hold;
        }
        let Some(line) = self.line(slot) else {
            return Choice::Hold;
        };
        if line.cellular == Cellular::Registered {
            return Choice::CellularOnly;
        }
        let Some(p) = &self.owner.lanes[slot as usize] else {
            // With no IWLAN candidate, do not obstruct an existing CS path.
            // A finished attempt is no candidate either, until it is renewed.
            let over = self.owner.retired[slot as usize].is_some_and(|t| {
                t.owner == line.owner
                    && Some(t.permit) == line.permit
                    && Some(t.wlan) == self.sample.wlan
            });
            if line.cellular == Cellular::Unavailable
                && (over || line.permit.is_none() || self.sample.wlan.is_none())
            {
                return Choice::CellularOnly;
            }
            return Choice::Hold;
        };
        let Stage::Registered(scope) = p.stage else {
            return Choice::Hold;
        };
        if !p.current(self.stream_quiet[slot as usize]) || line.cellular != Cellular::Unavailable {
            return Choice::Hold;
        }
        let Some(m) = media
            .filter(|m| m.ticket == p.ticket && m.scope == scope && self.owner.now < m.until_ns)
        else {
            return Choice::Registered;
        };
        Choice::Wifi {
            ticket: p.ticket,
            scope,
            until_ns: self.sample.until_ns.min(p.deadline).min(m.until_ns),
        }
    }

    /// Reserve exactly one external action. A repeated poll is not permission
    /// to repeat it. Caller supplies its existing operation deadline and must
    /// enforce its journal, cooldown and dispatch gates separately.
    pub fn reserve(&mut self, slot: Slot, deadline_ns: u64) -> Result<Option<Work>> {
        if self.sample.calls != Calls::Idle {
            return Ok(None);
        }
        if deadline_ns <= self.owner.now {
            return Err(Error::Timeout);
        }
        let line = self.line(slot);
        let lane = &mut self.owner.lanes[slot as usize];
        if let Some(p) = lane {
            if !p.monitored() {
                p.invalidate();
            }
            return Ok(match p.stage {
                Stage::Invalid => {
                    p.stage = Stage::Releasing;
                    Some(Work::Release(p.ticket))
                }
                Stage::Connected
                    if p.current(self.stream_quiet[slot as usize])
                        && p.monitor.as_ref().is_none_or(|m| m.pair.is_some())
                        && line.is_some_and(|s| s.cellular == Cellular::Unavailable) =>
                {
                    p.stage = Stage::Registering;
                    p.deadline = deadline_ns.min(p.tunnel_until);
                    Some(Work::Register(p.ticket))
                }
                _ => None,
            });
        }
        let (Some(s), Some(wlan)) = (line, self.sample.wlan) else {
            return Ok(None);
        };
        let Some(permit) = s.permit else {
            return Ok(None);
        };
        if s.cellular != Cellular::Unavailable {
            return Ok(None);
        }
        if self.owner.retired[slot as usize]
            .is_some_and(|t| t.owner == s.owner && t.wlan == wlan && t.permit == permit)
        {
            return Ok(None);
        }
        let serial = self.owner.serial.checked_add(1).ok_or(Error::Stale)?;
        self.owner.serial = serial;
        let ticket = Ticket {
            run: self.owner.run,
            serial,
            owner: s.owner,
            wlan,
            permit,
        };
        *lane = Some(Path {
            ticket,
            stage: Stage::Connecting,
            requested_ns: self.owner.now,
            monitor: None,
            deadline: deadline_ns,
            tunnel_until: 0,
        });
        Ok(Some(Work::Connect(ticket)))
    }

    /// The existing registration owner has checked the actual SIP grant.
    pub fn registered(&mut self, ticket: Ticket, scope: Scope, until_ns: u64) -> Result<()> {
        let now = self.owner.now;
        let slot = ticket.owner.slot;
        let can_promote = self.sample.calls == Calls::Idle
            && self
                .line(slot)
                .is_some_and(|s| s.cellular == Cellular::Unavailable);
        let p = self.owner.path(ticket)?;
        let Stage::Bound(expected) = p.stage else {
            return Err(Error::WrongState);
        };
        if scope != expected || until_ns <= now {
            p.invalidate();
            return Err(Error::Stale);
        }
        // A delayed SIP grant cannot outlive this turn's access decision.
        // Leave the reservation pending, with its original timeout. A fresh
        // positive observation is required after busy or uncertain access.
        if !can_promote || !p.current(self.stream_quiet[slot as usize]) {
            return Err(Error::InProgress);
        }
        p.deadline = until_ns.min(p.tunnel_until);
        p.stage = Stage::Registered(scope);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
