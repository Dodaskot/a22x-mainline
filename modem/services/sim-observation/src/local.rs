// SPDX-License-Identifier: MIT
//! Policy and read-only acknowledgements for the optional local observer.
//! Only the independent owner can accept an action. This module has no
//! argument bytes, file descriptors, transport, write or retry mechanism.
use crate::{
    confirmed_transition, crosscheck, slot2_follows, CardKey, Error, Health, Observation,
    Publisher, Sidecar, Source, Status, MM_SIM, SIM2,
};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub struct Peer {
    pub uid: u32,
    pub pid: u32,
}

/// Trusted session observations. A failed lookup is distinct from a
/// successful check on an unauthorized caller.
pub trait Desktop {
    fn peer(&mut self, sender: &str) -> Result<Peer, Error>;
    fn active_session(&mut self) -> Result<String, Error>;
    fn session(&mut self, seat: &str) -> Result<String, Error>;
    fn owner(&mut self, pid: u32) -> Result<u32, Error>;
    fn native_settings(&mut self, pid: u32) -> Result<bool, Error>;
}

pub fn desktop(sender: &str, port: &mut impl Desktop) -> Result<bool, Error> {
    if !sender.starts_with(':') {
        return Ok(false);
    }
    let peer = port.peer(sender)?;
    let seat = port.active_session()?;
    let seat = seat.trim();
    if peer.uid == 0
        || peer.pid < 2
        || seat.is_empty()
        || !seat.bytes().all(|c| c.is_ascii_alphanumeric())
    {
        return Ok(false);
    }
    let raw = port.session(seat)?;
    let mut fields = BTreeMap::new();
    for line in raw.trim().lines() {
        let (key, value) = line.split_once('=').ok_or(Error::Protocol)?;
        if fields.insert(key, value).is_some() {
            return Err(Error::Protocol);
        }
    }
    let uid = peer.uid.to_string();
    let expected = [
        ("Active", "yes"),
        ("Remote", "no"),
        ("User", uid.as_str()),
        ("Type", "wayland"),
        ("LockedHint", "no"),
        ("Seat", "seat0"),
    ];
    Ok(fields.len() == expected.len()
        && expected
            .into_iter()
            .all(|(k, v)| fields.get(k).copied() == Some(v))
        && port.owner(peer.pid)? == peer.uid
        && port.native_settings(peer.pid)?
        && port.peer(sender)? == peer)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Receipt {
    Accepted,
    /// Includes errors with an indeterminate outcome. Keep the action spent.
    Failed,
}

/// Shape only, from the independently trusted argument reader.
/// No credential bytes enter this module.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ArgumentShape {
    pub length: usize,
    pub ascii_digits: bool,
}
impl ArgumentShape {
    pub fn valid(self) -> bool {
        self.ascii_digits && (4..=8).contains(&self.length)
    }
}

pub trait LocalPort: Desktop + Source {
    fn radio_off(&mut self) -> Result<bool, Error>;
    /// Optional settings observer. No argument or transport data is exposed.
    fn confirming(&mut self) {}
    fn unlocked(&mut self, _prior: Observation, _current: Observation) {}
    fn argument_shape(&mut self) -> Result<ArgumentShape, Error>;
    /// Consume the owner's single result for this witness. Never accept
    /// request bytes, start an exchange or recover an unknown action here.
    fn receipt(&mut self, key: CardKey) -> Receipt;
    fn boottime_ns(&mut self) -> u64;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    Unsupported,
    WrongState,
    Unauthorized,
    InvalidArgs,
    Failed,
    Awaiting { interval_ns: u64, deadline_ns: u64 },
    Complete,
}
impl Decision {
    pub fn refusal(self) -> Option<(&'static str, &'static str)> {
        let name = match self {
            Self::Unsupported => "org.freedesktop.ModemManager1.Error.Core.Unsupported",
            Self::WrongState => "org.freedesktop.ModemManager1.Error.Core.WrongState",
            Self::Unauthorized => "org.freedesktop.ModemManager1.Error.Core.Unauthorized",
            Self::InvalidArgs => "org.freedesktop.ModemManager1.Error.Core.InvalidArgs",
            Self::Failed => "org.freedesktop.ModemManager1.Error.Core.Failed",
            Self::Awaiting { .. } | Self::Complete => return None,
        };
        Some((name, "SIM 2 action unavailable"))
    }
}
#[derive(Clone, Copy)]
pub struct Invocation<'a> {
    pub bus: u64,
    pub sender: &'a str,
    pub path: &'a str,
    pub interface: &'a str,
    pub method: &'a str,
}

#[derive(Default)]
pub(crate) struct Gate {
    spent: bool,
    pending: Option<Pending>,
}
#[derive(Clone, Copy)]
struct Pending {
    prior: Observation,
    bus: u64,
    started: u64,
    deadline: u64,
}
impl Pending {
    fn waiting(self) -> Decision {
        Decision::Awaiting {
            interval_ns: 200_000_000,
            deadline_ns: self.deadline,
        }
    }
}
impl Sidecar {
    fn guard(&self) -> Result<Health, Error> {
        self.verified_health
            .filter(|h| h.generation(true) == Some(self.state().startup()))
            .ok_or(Error::Stale)
    }
    pub fn spent(&self) -> bool {
        self.gate.spent
    }

    /// The caller still owns independent admission and any actual reply.
    /// No affirmative decision is possible from a display or a receipt alone.
    #[must_use]
    pub fn local_decision(
        &mut self,
        request: Invocation<'_>,
        port: &mut impl LocalPort,
    ) -> Decision {
        self.decide(request, port).unwrap_or(Decision::Failed)
    }
    fn decide(
        &mut self,
        request: Invocation<'_>,
        port: &mut impl LocalPort,
    ) -> Result<Decision, Error> {
        if (request.path, request.interface, request.method) != (SIM2, MM_SIM, "SendPin") {
            return Ok(Decision::Unsupported);
        }
        let Some(prior) = self.state().selected() else {
            return Ok(Decision::WrongState);
        };
        if self.gate.spent
            || self.output().bus() != request.bus
            || prior.sample().status() != Status::Pin
            || port.radio_off()?
        {
            return Ok(Decision::WrongState);
        }
        if !desktop(request.sender, port)? {
            return Ok(Decision::Unauthorized);
        }
        if crosscheck(port, self.guard()?).map_err(|_| Error::Protocol)? != Some(prior) {
            self.state.revoke_selection();
            return Ok(Decision::WrongState);
        }
        self.gate.spent = true;
        port.confirming();
        if !port.argument_shape()?.valid() {
            self.gate.spent = false;
            return Ok(Decision::InvalidArgs);
        }
        match port.receipt(prior.key()) {
            Receipt::Failed => return Ok(Decision::Failed),
            Receipt::Accepted => (),
        }
        let started = port.boottime_ns();
        let pending = Pending {
            prior,
            bus: request.bus,
            started,
            deadline: started.checked_add(10_000_000_000).ok_or(Error::Protocol)?,
        };
        self.gate.pending = Some(pending);
        Ok(pending.waiting())
    }

    /// A timer can observe an existing acknowledgement, never start work.
    #[must_use]
    pub fn verify(&mut self, port: &mut impl LocalPort, sink: &mut impl Publisher) -> Decision {
        let Some(pending) = self.gate.pending.take() else {
            return Decision::Failed;
        };
        if self.state().interrupted() || self.output().bus() != pending.bus {
            return Decision::Failed;
        }
        let Ok(guard) = self.guard() else {
            return Decision::Failed;
        };
        let Ok(Some(current)) = crosscheck(port, guard) else {
            return Decision::Failed;
        };
        let now = port.boottime_ns();
        if !slot2_follows(pending.prior.sample(), current.sample())
            || self
                .state()
                .highest()
                .is_none_or(|last| !slot2_follows(last.sample(), current.sample()))
            || now < pending.started
            || now >= pending.deadline
        {
            return Decision::Failed;
        }
        if current.sample().status() == Status::Ready {
            if !confirmed_transition(pending.prior, current) {
                return Decision::WrongState;
            }
            port.unlocked(pending.prior, current);
            let update = self.state.confirm_local(current);
            if self.apply(update, sink).is_err() {
                let _ = self.interrupt(sink);
                return Decision::Failed;
            }
            return Decision::Complete;
        }
        if current.key() != pending.prior.key() {
            return Decision::WrongState;
        }
        self.gate.pending = Some(pending);
        pending.waiting()
    }
}
