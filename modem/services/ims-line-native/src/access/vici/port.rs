// SPDX-License-Identifier: GPL-2.0-or-later
//! One admitted, nonblocking, unbuffered local stream. The caller verifies
//! the daemon and transport before transfer and retains scheduling authority.
//! No path lookup, connect, background polling, raw logging or reconnection.
use super::{wire, Association, Error, Monitor, Result, Selector, Ticket, Tunnel, Turn, Update};
use std::io::{ErrorKind, Read, Write};
use std::num::NonZeroU64;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Interest {
    Read,
    Write,
    Closed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[must_use]
pub enum Step {
    Wait,
    Progress,
    Event(Update),
}

#[must_use]
pub struct Port<S> {
    stream: Option<S>,
    monitor: Monitor,
    tx: Vec<u8>,
    sent: usize,
    rx: Vec<u8>,
    used: usize,
}

impl<S> Drop for Port<S> {
    fn drop(&mut self) {
        self.rx.fill(0);
        // Dropping the monitor also invalidates the path's weak reference.
    }
}

impl<S: Read + Write> Port<S> {
    pub fn new(turn: &mut Turn<'_>, ticket: Ticket, daemon: NonZeroU64, stream: S) -> Result<Self> {
        let mut monitor = Monitor::begin(turn, ticket, daemon)?;
        turn.owner
            .path(ticket)?
            .monitor
            .as_mut()
            .ok_or(Error::WrongState)?
            .streamed = true;
        let tx = monitor.subscribe()?.ok_or(Error::WrongState)?;
        Ok(Self {
            stream: Some(stream),
            monitor,
            tx,
            sent: 0,
            rx: vec![0; 4],
            used: 0,
        })
    }

    pub fn names(&self) -> (&str, &str) {
        self.monitor.names()
    }

    pub fn interest(&self) -> Interest {
        if self.stream.is_none() {
            Interest::Closed
        } else if !self.tx.is_empty() {
            Interest::Write
        } else {
            Interest::Read
        }
    }

    pub fn disconnect(&mut self, selector: &mut Selector) {
        self.monitor.disconnect(selector);
        self.stream = None;
        self.rx.fill(0);
        self.tx.clear();
    }

    /// One stream operation per invocation. Keep a short write at its
    /// exact offset. A transport failure retires the attempt without replay.
    pub fn advance(&mut self, turn: &mut Turn<'_>, daemon: NonZeroU64) -> Result<Step> {
        let result = self
            .monitor
            .active(turn, daemon)
            .and_then(|_| self.once(turn, daemon));
        if matches!(result, Err(_) | Ok(Step::Event(Update::Retired))) {
            self.disconnect(turn.owner);
        }
        result
    }

    fn once(&mut self, turn: &mut Turn<'_>, daemon: NonZeroU64) -> Result<Step> {
        let slot = self.monitor.ticket.binding().slot as usize;
        turn.stream_quiet[slot] = false;
        let io = self.stream.as_mut().ok_or(Error::Stale)?;
        if !self.tx.is_empty() {
            let bytes = &self.tx[self.sent..];
            match io.write(bytes) {
                Ok(n) if n != 0 && n <= bytes.len() => self.sent += n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(Step::Wait),
                Err(e) if e.kind() == ErrorKind::Interrupted => return Ok(Step::Wait),
                _ => return Err(Error::Aborted),
            }
            if self.sent == self.tx.len() {
                self.tx.clear();
                self.sent = 0;
            }
            return Ok(Step::Progress);
        }
        let bytes = &mut self.rx[self.used..];
        match io.read(bytes) {
            Ok(n) if n != 0 && n <= bytes.len() => self.used += n,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                if self.used == 0 && self.monitor.subscribed() {
                    turn.stream_quiet[slot] = true;
                }
                return Ok(Step::Wait);
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => return Ok(Step::Wait),
            _ => return Err(Error::Aborted),
        }
        if self.used < self.rx.len() {
            return Ok(Step::Progress);
        }
        if self.used == 4 {
            let len = wire::complete_len(self.rx[..].try_into().map_err(|_| Error::Protocol)?)?;
            self.rx
                .try_reserve_exact(len - 4)
                .map_err(|_| Error::TooMany)?;
            self.rx.resize(len, 0);
            return Ok(Step::Progress);
        }
        let event = self.monitor.receive(turn, daemon, &self.rx)?;
        self.rx.fill(0);
        self.rx.truncate(4);
        self.used = 0;
        if event == Update::Confirmed {
            self.tx = self.monitor.subscribe()?.ok_or(Error::WrongState)?;
        }
        Ok(Step::Event(event))
    }

    /// Require a drained local stream in this owner turn. Pending teardown
    /// or a partial frame cannot authorize a fresh registration.
    pub fn corroborate(
        &mut self,
        turn: &mut Turn<'_>,
        assigned: &Tunnel,
        proof: Association,
    ) -> Result<()> {
        if self.stream.is_none() {
            return Err(Error::Stale);
        }
        if !turn.stream_quiet[self.monitor.ticket.binding().slot as usize] {
            return Err(Error::InProgress);
        }
        let result = self.monitor.corroborate(turn, assigned, proof);
        if matches!(result, Err(e) if e != Error::InProgress) {
            self.disconnect(turn.owner);
        }
        result
    }
}
