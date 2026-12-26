//! One nonblocking owner of already admitted connected Linux sockets.
//!
//! The MM scheduler retains its exact Action and its journal. Consume a queued
//! Send once. An error before submission maps to a refusal. A full local write
//! permits a later Feed::Result with the returned Delivery. Any uncertain
//! write maps to Handoff::Unknown and fences this owner. Only a separate
//! incoming SIP response can confirm a network operation.
//!
//! No socket creation, descriptor discovery, address selection, packet
//! construction, private fields, logging, retransmission or policy changes.
#![deny(unsafe_op_in_unsafe_fn)]
pub use a22x_ims_registration as registration;
use registration::{dispatch::adapters::sip, Reader};
pub use registration::{
    dispatch::{
        client::{Kind, Session},
        Binding, Error, Input, Key, Outcome, Output, Source, Ticket, Transmission,
    },
    timing::Arrived,
    ExchangeState, Incoming, Path, Registration, Route, Submission,
};
use std::os::fd::{OwnedFd, RawFd};

pub mod inbound;
mod reader;
mod socket;

/// An already authorized synchronous dispatcher packet. The caller supplies
/// these fields directly from its existing ims-ports Inline::submit callback.
pub struct Inline<'a> {
    pub key: Key,
    pub epoch: u64,
    pub source: Source,
    pub answer: bool,
    pub packet: &'a str,
}

/// Only the registration owner can consume this pre-admission traffic.
/// It must not be published to the active dialog or subscription reader.
pub struct InitialPacket {
    pub ticket: Ticket,
    pub source: Path,
    pub packet: Arrived,
}

/// Read-only poll interests for one registration turn. Discard the snapshot
/// before changing the registration or the channel set. A buffered batch
/// makes the next turn immediately runnable without a new socket event.
pub struct Interests {
    pub fds: Vec<RawFd>,
    pub buffered: bool,
}

pub struct Native {
    binding: Binding,
    worker_epoch: u64,
    epoch: u64,
    now_ns: u64,
    queued: u64,
    inline: u64,
    last_inbound: u64,
    uncertain: Option<Key>,
    initial: Option<(Ticket, Path)>,
    channels: reader::Channels,
}

impl Native {
    pub fn new(
        binding: Binding,
        worker_epoch: u64,
        registration_epoch: u64,
    ) -> Result<Self, Error> {
        if binding.generation == 0 || worker_epoch == 0 || registration_epoch == 0 {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            binding,
            worker_epoch,
            epoch: registration_epoch,
            now_ns: 0,
            queued: 0,
            inline: 0,
            last_inbound: 0,
            uncertain: None,
            initial: None,
            channels: reader::Channels::new(),
        })
    }
    pub fn binding(&self) -> Binding {
        self.binding
    }
    pub fn worker_epoch(&self) -> u64 {
        self.worker_epoch
    }
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
    pub fn uncertain(&self) -> Option<Key> {
        self.uncertain
    }

    /// Transfer the only reader. The admitting owner already checked the
    /// peer and route, and must not keep another copy for reading. A route
    /// with a stream ID denotes a connected inbound SIP server stream.
    pub fn attach(&mut self, route: Route, descriptor: OwnedFd) -> Result<(), Error> {
        self.open()?;
        self.channels.attach(route, descriptor)
    }
    /// Return the exact descriptor to the owner. Discard its framing state.
    /// A replacement stream on this path requires a newer stream epoch.
    pub fn detach(&mut self, route: Route) -> Result<OwnedFd, Error> {
        self.channels.detach(route)
    }
    /// Release the entire path only on the registration owner's instruction,
    /// e.g. RefreshCompletion::release_path. Retired IDs cannot be reused
    /// within this registration while any old transaction refers to them.
    pub fn retire(&mut self, path: u64) {
        self.channels.retire(path)
    }
    /// Full inventory, including spare paths. Use interests() when dormant
    /// descriptors are present. Only read() and read_initial() consume data.
    pub fn poll_fds(&self) -> impl Iterator<Item = RawFd> + '_ {
        self.channels
            .poll_fds()
            .filter(|_| self.uncertain.is_none())
    }
    /// A previously read stream batch can need another scheduler turn even
    /// without a new kernel readiness notification.
    pub fn buffered(&self) -> bool {
        self.uncertain.is_none() && self.channels.pending()
    }

    /// Restrict the scheduler's wakeups to the routes that read() or
    /// read_initial() can actually consume. A writable unselected backup or
    /// a delayed packet on an unused path must not spin the event loop.
    pub fn interests(
        &mut self,
        reg: &mut Registration,
        session: Session,
        now_ns: u64,
    ) -> Result<Interests, Error> {
        let initial = reg.epoch().is_none();
        self.advance(reg, now_ns, initial)?;
        if initial {
            let socket = self
                .initial
                .filter(|(ticket, _)| reg.state() == ExchangeState::Watching(*ticket))
                .and_then(|(_, path)| self.channels.socket(Route::datagram(path.id)));
            return Ok(Interests {
                fds: socket.into_iter().map(socket::Socket::id).collect(),
                buffered: false,
            });
        }
        let channel = reg.channel(self.binding, self.epoch, session, now_ns)?;
        self.channels.active(channel.readers().next());
        let buffered = channel.readers().any(|id| self.channels.buffered(id));
        Ok(Interests {
            fds: channel.read_sockets(&self.channels),
            buffered,
        })
    }

    fn open(&self) -> Result<(), Error> {
        if self.uncertain.is_some() {
            Err(Error::Aborted)
        } else {
            Ok(())
        }
    }
    fn advance(&mut self, reg: &mut Registration, now_ns: u64, initial: bool) -> Result<(), Error> {
        self.open()?;
        if reg.binding() != self.binding
            || now_ns < self.now_ns
            || reg.epoch() != (!initial).then_some(self.epoch)
        {
            return Err(Error::Stale);
        }
        reg.advance_with_release(self.binding, now_ns, |id| self.channels.retire(id))?;
        self.now_ns = now_ns;
        self.channels.now_ns = now_ns;
        Ok(())
    }

    /// Channel::read_network owns active/retired/tentative ordering and the
    /// transaction ledger. Return at most one owned input. Pass Application
    /// to Feed::Packet. Pass Registration through Registration::respond_service
    /// and the same MM owner's input callback to account for the response.
    pub fn read(
        &mut self,
        reg: &mut Registration,
        session: Session,
        now_ns: u64,
    ) -> Result<Option<Incoming>, Error> {
        self.advance(reg, now_ns, false)?;
        let mut channel = reg.channel(self.binding, self.epoch, session, now_ns)?;
        self.channels.active(channel.readers().next());
        let result = channel.read_network(&mut self.channels, 0);
        self.uncertain = self.channels.inbound_fault();
        result
    }

    /// Before there is an active channel, read only the submitted initial
    /// datagram path. The existing registration owner classifies the packet.
    pub fn read_initial(
        &mut self,
        reg: &mut Registration,
        now_ns: u64,
    ) -> Result<Option<InitialPacket>, Error> {
        self.advance(reg, now_ns, true)?;
        let (ticket, source) = self.initial.ok_or(Error::WrongState)?;
        if reg.state() != ExchangeState::Watching(ticket) {
            return Err(Error::Stale);
        }
        Ok(self
            .channels
            .initial(source.id)?
            .map(|packet| InitialPacket {
                ticket,
                source,
                packet,
            }))
    }

    fn reserve(&mut self, key: Key, worker_epoch: u64, inline: bool) -> Result<(), Error> {
        self.open()?;
        // A synchronous subscription can overtake an older queued voice
        // packet. Preserve the two existing dispatch orderings independently.
        if key.binding != self.binding
            || worker_epoch != self.worker_epoch
            || key.serial == 0
            || key.serial == self.queued
            || key.serial == self.inline
        {
            return Err(Error::Stale);
        }
        let floor = if inline {
            &mut self.inline
        } else {
            &mut self.queued
        };
        if key.serial <= *floor {
            return Err(Error::Stale);
        }
        *floor = key.serial;
        Ok(())
    }

    fn transmit(&mut self, key: Key, route: Route, bytes: &[u8]) -> Outcome {
        let Some(socket) = self.channels.socket(route) else {
            return Outcome::Rejected;
        };
        if bytes.is_empty() || bytes.len() > sip::MAX_HEADER + 4 + sip::MAX_BODY {
            return Outcome::Rejected;
        }
        let outcome = socket.send_once(bytes);
        if outcome == Outcome::Unknown {
            self.uncertain = Some(key);
        }
        outcome
    }

    fn packet(
        &mut self,
        reg: &mut Registration,
        session: Session,
        now_ns: u64,
        packet: Inline<'_>,
    ) -> Result<Outcome, Error> {
        if packet.epoch != self.epoch {
            return Err(Error::Stale);
        }
        self.advance(reg, now_ns, false)?;
        let mut channel = reg.channel(self.binding, self.epoch, session, now_ns)?;
        let live = if packet.answer {
            channel
                .position_for(false, packet.packet)?
                .map(|(_, route)| route)
                .filter(|route| route.stream.is_some() && self.channels.live(*route))
        } else {
            None
        };
        let route = channel.route(packet.answer, packet.packet, live)?;
        if let Some(outcome) = self.channels.answer(route, packet.packet) {
            if outcome == Outcome::Unknown {
                self.uncertain = Some(packet.key);
            }
            return Ok(outcome);
        }
        Ok(self.transmit(packet.key, route, packet.packet.as_bytes()))
    }

    /// Submit only the scheduler's typed queued packet. No CP action or
    /// REGISTER metadata can be used as an ordinary message.
    pub fn send(
        &mut self,
        reg: &mut Registration,
        session: Session,
        now_ns: u64,
        worker_epoch: u64,
        output: &Output,
    ) -> Result<Input<'static>, Error> {
        let Output::Send {
            key,
            source,
            deadline_ns,
            transmission:
                Transmission::Packet {
                    epoch,
                    answer,
                    ref text,
                },
        } = *output
        else {
            return Err(Error::WrongState);
        };
        if !matches!(source, Source::Voice(1..) | Source::Idle) {
            return Err(Error::WrongState);
        }
        self.reserve(key, worker_epoch, false)?;
        if now_ns >= deadline_ns {
            return Err(Error::Timeout);
        }
        let outcome = self.packet(
            reg,
            session,
            now_ns,
            Inline {
                key,
                epoch,
                source,
                answer,
                packet: text,
            },
        )?;
        Ok(Input::Delivery { key, outcome })
    }

    /// Synchronous result for the already authorized live-ports inline call.
    pub fn inline(
        &mut self,
        reg: &mut Registration,
        session: Session,
        now_ns: u64,
        worker_epoch: u64,
        packet: Inline<'_>,
    ) -> Outcome {
        if !matches!(
            packet.source,
            Source::Ussi | Source::Subscription | Source::Sms
        ) || self.reserve(packet.key, worker_epoch, true).is_err()
        {
            return Outcome::Rejected;
        }
        self.packet(reg, session, now_ns, packet)
            .unwrap_or(Outcome::Rejected)
    }

    /// The last words to the other side of a call, after which this channel is
    /// closed. There is no dispatcher any more which could own their receipt,
    /// so an uncertain delivery concerns nobody.
    pub fn farewell(
        &mut self,
        reg: &mut Registration,
        session: Session,
        now_ns: u64,
        text: &str,
    ) -> Outcome {
        let packet = Inline {
            key: Key {
                binding: self.binding,
                serial: u64::MAX,
            },
            epoch: self.epoch,
            source: Source::Idle,
            answer: text.starts_with("SIP/2.0 "),
            packet: text,
        };
        // The path can be closed already, as after the loss of its card.
        let before = self.uncertain;
        let sent = self
            .packet(reg, session, now_ns, packet)
            .unwrap_or(Outcome::Rejected);
        self.uncertain = before;
        sent
    }

    /// Consume the exact outstanding Submission and an already prepared,
    /// authorized record from its owner. Never pass a public matching
    /// projection here. No payload construction, inspection or retention.
    /// The caller journals the attempt first and forwards the returned
    /// Delivery exactly once, even on an already expired reservation.
    pub fn send_submission(
        &mut self,
        reg: &mut Registration,
        now_ns: u64,
        worker_epoch: u64,
        sub: Submission,
        record: &[u8],
    ) -> Result<Input<'static>, Error> {
        let initial = sub.ticket.kind == Kind::Initial;
        if sub.ticket.owner != self.binding
            || (initial && sub.ticket.serial != self.epoch)
            || reg.state() != ExchangeState::Delivery(sub.ticket, sub.key, sub.deadline_ns)
        {
            return Err(Error::Stale);
        }
        self.reserve(sub.key, worker_epoch, false)?;
        self.advance(reg, now_ns, initial)?;
        let outcome = if now_ns >= sub.deadline_ns {
            // Registration::delivery fences late reservations as unknown.
            self.uncertain = Some(sub.key);
            Outcome::Unknown
        } else {
            self.transmit(sub.key, Route::datagram(sub.path.id), record)
        };
        let input = match reg.delivery(sub.key, now_ns, outcome) {
            Ok(input) => input,
            Err(error) if outcome == Outcome::Rejected => return Err(error),
            // After entering send, loss of a receipt is itself uncertain.
            Err(_) => {
                self.uncertain = Some(sub.key);
                let _ = reg.interrupt(self.binding);
                return Ok(Input::Delivery {
                    key: sub.key,
                    outcome: Outcome::Unknown,
                });
            }
        };
        if initial {
            self.initial = (outcome == Outcome::Confirmed).then_some((sub.ticket, sub.path));
        }
        Ok(input)
    }
}
