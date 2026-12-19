//! Standalone public SIP transactions. The dispatcher has its own REGISTER
//! state machine, so these objects are never driven for a dispatcher ticket.
use super::{
    sip,
    timing::{Arrived, Pending},
    Error, Key, Outcome, SECOND,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RequestKind {
    /// Initial REGISTER on one selected proxy. Only a matching final ends it.
    Initial,
    /// Other standalone exchanges may also deliver unrelated SIP messages.
    Ordinary { timeout_ns: u64 },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Attempt {
    pub key: Key,
    pub number: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RequestState {
    Sending(Attempt),
    Waiting { deadline_ns: u64 },
    Complete,
    TimedOut,
    Rejected,
    Unknown,
}

pub enum RequestEvent {
    /// Completes the transaction only. Registration and CP admission are separate.
    Final(Arrived),
    /// An unrelated packet on the initial, unconfirmed path. Return it to
    /// this attempt's owner for disposition. It cannot enter an active dialog
    /// or subscription, even if a later REGISTER succeeds.
    BeforeRegistration {
        attempt: Attempt,
        packet: Arrived,
    },
    Subscription(Arrived),
    Deferred,
    Displaced(Arrived),
    Ignored,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReadSource {
    Initial,
    Standalone,
    Dialog { tick_refresh: bool },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ReadStep {
    pub source: ReadSource,
    pub timeout_ns: u64,
}

pub struct Request<'a> {
    expected: sip::Expected<'a>,
    projection: &'a str,
    kind: RequestKind,
    attempt: Attempt,
    last_ns: u64,
    state: RequestState,
}

impl<'a> Request<'a> {
    /// Only transaction fields in the supplied public projection are borrowed.
    /// The caller holds its own sendable record and reserves each attempt.
    pub fn start(
        key: Key,
        now_ns: u64,
        kind: RequestKind,
        projection: &'a str,
    ) -> Result<Self, Error> {
        if key.binding.generation == 0 || key.serial == 0 {
            return Err(Error::InvalidArgs);
        }
        let expected = sip::Expected::new(projection).map_err(|_| Error::Protocol)?;
        if (kind == RequestKind::Initial && !expected.register())
            || matches!(kind, RequestKind::Ordinary { timeout_ns: 0 })
        {
            return Err(Error::InvalidArgs);
        }
        let attempt = Attempt { key, number: 1 };
        Ok(Self {
            expected,
            projection,
            kind,
            attempt,
            last_ns: now_ns,
            state: RequestState::Sending(attempt),
        })
    }

    pub fn state(&self) -> RequestState {
        self.state
    }

    /// REGISTER finals stay with their own exchange. A dialog request first
    /// gives a pending refresh its turn, then reads the shared path set.
    pub fn read_step(
        &mut self,
        key: Key,
        now_ns: u64,
        dialog: bool,
        refreshing: bool,
    ) -> Result<ReadStep, Error> {
        self.check(key, now_ns)?;
        let RequestState::Waiting { deadline_ns } = self.state else {
            return Err(Error::WrongState);
        };
        if now_ns >= deadline_ns {
            return Err(Error::Timeout);
        }
        self.last_ns = now_ns;
        let source = if self.kind == RequestKind::Initial {
            ReadSource::Initial
        } else if self.expected.register() || !dialog {
            ReadSource::Standalone
        } else {
            ReadSource::Dialog {
                tick_refresh: refreshing,
            }
        };
        Ok(ReadStep {
            source,
            timeout_ns: deadline_ns - now_ns,
        })
    }

    fn check(&self, key: Key, now_ns: u64) -> Result<(), Error> {
        if key != self.attempt.key || now_ns < self.last_ns {
            Err(Error::Stale)
        } else {
            Ok(())
        }
    }

    /// The waiting interval starts when delivery is confirmed. An ambiguous
    /// operation is terminal even if a later deadline would otherwise retry it.
    pub fn delivery(
        &mut self,
        attempt: Attempt,
        now_ns: u64,
        outcome: Outcome,
    ) -> Result<(), Error> {
        self.check(attempt.key, now_ns)?;
        if self.state != RequestState::Sending(attempt) {
            return Err(Error::Stale);
        }
        self.last_ns = now_ns;
        self.state = match outcome {
            Outcome::Confirmed => {
                let interval = match self.kind {
                    RequestKind::Initial => 4 * SECOND,
                    RequestKind::Ordinary { timeout_ns } => timeout_ns,
                };
                RequestState::Waiting {
                    deadline_ns: now_ns.saturating_add(interval),
                }
            }
            Outcome::Rejected => RequestState::Rejected,
            Outcome::Unknown => RequestState::Unknown,
        };
        Ok(())
    }

    /// Return a new attempt once at each deadline, never a repeated submission
    /// when the previous attempt is still awaiting a final delivery disposition.
    pub fn tick(&mut self, key: Key, now_ns: u64) -> Result<Option<Attempt>, Error> {
        self.check(key, now_ns)?;
        self.last_ns = now_ns;
        if !matches!(self.state, RequestState::Waiting { deadline_ns } if now_ns >= deadline_ns) {
            return Ok(None);
        }
        Ok(self.next_attempt(now_ns))
    }

    fn next_attempt(&mut self, now_ns: u64) -> Option<Attempt> {
        if self.attempt.number == 3 || now_ns == u64::MAX {
            self.state = RequestState::TimedOut;
            return None;
        }
        self.attempt.number += 1;
        self.state = RequestState::Sending(self.attempt);
        Some(self.attempt)
    }

    pub fn receive(
        &mut self,
        key: Key,
        now_ns: u64,
        incoming: Arrived,
        pending: &mut Pending,
    ) -> Result<RequestEvent, Error> {
        self.check(key, now_ns)?;
        let RequestState::Waiting { deadline_ns } = self.state else {
            return Err(Error::WrongState);
        };
        if now_ns >= deadline_ns {
            return Err(Error::Timeout);
        }
        // A zero-length UDP datagram leaves the original response window
        // open. It cannot satisfy REGISTER or enter a dialog.
        if self.kind == RequestKind::Initial && incoming.message.is_empty() {
            self.last_ns = now_ns;
            return Ok(RequestEvent::Ignored);
        }
        if incoming.message.len() > sip::MAX_HEADER + 4 + sip::MAX_BODY
            || incoming.message.contains('\0')
            || incoming.message.is_empty()
        {
            return Err(Error::Protocol);
        }
        self.last_ns = now_ns;
        match self.expected.classify(&incoming.message) {
            sip::Match::Final => {
                self.state = RequestState::Complete;
                Ok(RequestEvent::Final(incoming))
            }
            sip::Match::Defer | sip::Match::Subscription if self.kind == RequestKind::Initial => {
                Ok(RequestEvent::BeforeRegistration {
                    attempt: self.attempt,
                    packet: incoming,
                })
            }
            sip::Match::Subscription => Ok(RequestEvent::Subscription(incoming)),
            sip::Match::Defer => {
                let mut displaced = None;
                let added = pending.defer_bounded(incoming, |prior| displaced = Some(prior))?;
                Ok(match displaced {
                    Some(prior) => RequestEvent::Displaced(prior),
                    None if added => RequestEvent::Deferred,
                    None => RequestEvent::Ignored,
                })
            }
            sip::Match::Ignore => Ok(RequestEvent::Ignored),
        }
    }
}

/// A single owner's public exchange. The caller supplies virtual time and
/// handles delivery, selection, and unrelated notifications on its own loop.
pub trait RequestPort {
    fn now_ns(&self) -> u64;
    fn dialog(&self) -> bool;
    fn refreshing(&self) -> bool;
    fn submit(&mut self, attempt: Attempt, projection: &str) -> Result<Outcome, Error>;
    fn tick_refresh(&mut self) -> Result<(), Error>;
    /// For Initial, Ok(None) reports a completed receive timeout. A
    /// nonblocking caller without readiness waits or uses Request::tick.
    /// Return a received empty datagram as Some(Arrived) with empty text.
    fn read(&mut self, plan: ReadStep) -> Result<Option<Arrived>, Error>;
    fn subscription(&mut self, packet: Arrived) -> Result<(), Error>;
}

pub enum Turn {
    Pending,
    /// The owner may decline or discard this packet on its original path.
    /// Continue waiting on the same REGISTER attempt and deadline.
    BeforeRegistration {
        attempt: Attempt,
        packet: Arrived,
    },
    Displaced(Arrived),
    Final(Arrived),
    TimedOut,
    Rejected,
    Unknown,
}

impl Request<'_> {
    /// Run one send or one read. A direct receive without a packet ends that
    /// attempt immediately. A shared reader can instead have consumed another
    /// transaction, so the caller re-enters with the original deadline.
    pub fn turn(
        &mut self,
        key: Key,
        port: &mut impl RequestPort,
        pending: &mut Pending,
    ) -> Result<Turn, Error> {
        let start = port.now_ns();
        self.check(key, start)?;
        match self.state {
            RequestState::Sending(attempt) => {
                let sent = port.submit(attempt, self.projection);
                // Even a broken receipt or clock cannot authorize another send.
                self.state = RequestState::Unknown;
                let outcome = sent?;
                let now = port.now_ns();
                if now < start {
                    return Err(Error::Stale);
                }
                self.state = RequestState::Sending(attempt);
                self.delivery(attempt, now, outcome)?;
            }
            RequestState::Waiting { deadline_ns } if start >= deadline_ns => {
                self.tick(key, start)?;
            }
            RequestState::Waiting { deadline_ns } => {
                let plan = self.read_step(key, start, port.dialog(), port.refreshing())?;
                // A failed reader or owner callback ends this exchange. Keep
                // the error visible to the caller without leaving a retry armed.
                self.state = RequestState::Rejected;
                if matches!(plan.source, ReadSource::Dialog { tick_refresh: true }) {
                    port.tick_refresh()?;
                }
                let packet = port.read(plan)?;
                let now = port.now_ns();
                self.check(key, now)?;
                self.state = RequestState::Waiting { deadline_ns };
                if let Some(packet) = packet {
                    // The budget was checked before the read. A packet returned
                    // by that read is still examined at the timeout boundary.
                    let event = self.receive(key, start, packet, pending)?;
                    self.last_ns = now;
                    match event {
                        RequestEvent::Final(p) => return Ok(Turn::Final(p)),
                        RequestEvent::BeforeRegistration { attempt, packet } => {
                            return Ok(Turn::BeforeRegistration { attempt, packet });
                        }
                        RequestEvent::Displaced(p) => return Ok(Turn::Displaced(p)),
                        RequestEvent::Subscription(p) => {
                            self.state = RequestState::Rejected;
                            port.subscription(p)?;
                            self.state = RequestState::Waiting { deadline_ns };
                        }
                        RequestEvent::Deferred | RequestEvent::Ignored => {}
                    }
                } else {
                    self.last_ns = now;
                    if !matches!(plan.source, ReadSource::Dialog { .. }) {
                        self.next_attempt(now);
                    }
                }
            }
            RequestState::Complete => return Err(Error::WrongState),
            _ => {}
        }
        Ok(match self.state {
            RequestState::Rejected => Turn::Rejected,
            RequestState::Unknown => Turn::Unknown,
            RequestState::TimedOut => Turn::TimedOut,
            _ => Turn::Pending,
        })
    }
}
