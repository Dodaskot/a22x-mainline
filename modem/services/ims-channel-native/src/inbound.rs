//! Local side of an admitted inbound path. The path owner supplies every
//! descriptor, peer attribution and observation. No listener is opened here.
//! The listener event is an explicit handoff of one connected local stream.
use crate::{
    registration::{
        inbound::{self as wire, ImsInbound, Poll, Port, Reader},
        timing::Arrival,
    },
    sip,
    socket::Socket,
    Arrived, Error, Key, Native, Outcome, Registration, Route, Session,
};
use std::{
    collections::VecDeque,
    io::ErrorKind,
    net::Ipv6Addr,
    os::fd::{OwnedFd, RawFd},
    time::Duration,
};
pub use wire::{Note, Peer};

/// Key of the owner's journaled path admission. A failed transfer outside
/// an individual SIP reply is fenced against this exact key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Scope {
    pub key: Key,
    pub worker_epoch: u64,
    pub registration_epoch: u64,
    pub path: u64,
}

pub enum Event<'a> {
    /// Two independent, connected AF_UNIX datagram sockets. The local
    /// service behind them has already been selected by the admitting owner.
    Attach {
        input_channel: u64,
        output_channel: u64,
        peer_port: u16,
        link: OwnedFd,
        forward: OwnedFd,
    },
    /// Transfer the only reader for a dedicated local datagram input. The
    /// MM poll cycle consumes it. Mutually exclusive with Receive.
    Input { channel: u64, socket: OwnedFd },
    /// One already admitted data item, consumed at most once.
    Receive {
        channel: u64,
        data: &'a [u8],
        timing: Option<Arrival>,
    },
    /// The admitting owner vouches for the logical peer of this AF_UNIX
    /// stream. Only the matching registered peer can become a reader.
    Connected { peer: Peer, stream: OwnedFd },
}

impl Native {
    /// Validate the same live registration as read() before making a
    /// descriptor visible. No new path can be started on a tentative grant.
    pub fn inbound(
        &mut self,
        reg: &mut Registration,
        session: Session,
        now_ns: u64,
        scope: Scope,
        event: Event<'_>,
    ) -> Result<(), Error> {
        self.check_inbound(scope)?;
        self.open()?;
        // A stale event cannot advance the current registration's clock or
        // retire a successor's readers, even if its binding is unchanged.
        if matches!(event, Event::Attach { .. }) {
            if scope.key.serial <= self.last_inbound {
                return Err(Error::Stale);
            }
        } else {
            self.channels.bridge(scope)?;
        }
        self.advance(reg, now_ns, false)?;
        let active = {
            let channel = reg.channel(self.binding, self.epoch, session, now_ns)?;
            let mut paths = channel.readers();
            let active = paths.next() == Some(scope.path);
            if !active && !paths.any(|id| id == scope.path) {
                return Err(Error::Stale);
            }
            active
        };
        match event {
            Event::Attach {
                input_channel,
                output_channel,
                peer_port,
                link,
                forward,
            } => {
                if !active {
                    return Err(Error::Stale);
                }
                if input_channel == output_channel || peer_port == 0 {
                    return Err(Error::InvalidArgs);
                }
                let profile = reg.profile(self.binding, self.epoch, session, now_ns)?;
                let peer = profile
                    .registration
                    .pcscf
                    .parse()
                    .map_err(|_| Error::Protocol)?;
                if !session.contains(peer) {
                    return Err(Error::Stale);
                }
                // A plain profile delegates the peer port to the admitting
                // owner. If a checked association exists it must agree.
                match reg.registration_state(self.binding, self.epoch, session, now_ns) {
                    Ok(state) if state.refs.peer_client_port.get() != peer_port => {
                        return Err(Error::Stale)
                    }
                    Ok(_) | Err(Error::WrongState) => (),
                    Err(error) => return Err(error),
                }
                let endpoint = wire::Endpoint::new(peer_port, profile.ps, input_channel);
                let path = wire::Path::new(
                    endpoint,
                    output_channel,
                    profile.registration.me,
                    profile.registration.pcscf,
                )?;
                let bridge = Bridge::new(
                    scope,
                    path,
                    endpoint,
                    output_channel,
                    Socket::local(link, false)?,
                    Socket::local(forward, false)?,
                )?;
                self.channels.install(bridge)?;
                self.last_inbound = scope.key.serial;
                Ok(())
            }
            Event::Input { channel, socket } => {
                if !active {
                    return Err(Error::Stale);
                }
                self.channels
                    .input(scope, channel, Socket::local(socket, false)?)
            }
            Event::Connected { peer, stream } => {
                if !active {
                    return Err(Error::Stale);
                }
                self.channels
                    .offer(scope, peer, Socket::local(stream, true)?)
            }
            Event::Receive {
                channel,
                data,
                timing,
            } => {
                // A retired path can finish already-bound transactions.
                // Do not open a new listener on that retired path.
                if !active && self.channels.bridge(scope)?.io.connection.is_none() {
                    return Err(Error::Stale);
                }
                let result = self.channels.receive(scope, now_ns, channel, data, timing);
                self.uncertain = self.channels.inbound_fault();
                result
            }
        }
    }

    fn check_inbound(&self, scope: Scope) -> Result<(), Error> {
        if scope.key.binding != self.binding
            || scope.worker_epoch != self.worker_epoch
            || scope.registration_epoch != self.epoch
            || scope.path == 0
            || scope.key.serial == 0
        {
            return Err(Error::Stale);
        }
        Ok(())
    }

    /// Terminal release is allowed during uncertainty. It never removes a
    /// journal fence. Only retire(path) disposes the stream epoch tombstone.
    pub fn close_inbound(&mut self, scope: Scope) -> Result<(), Error> {
        self.check_inbound(scope)?;
        self.channels.close_inbound(scope)
    }

    /// Everything the streams of this registration noted since the last call,
    /// with the class of a framing error. The owner writes the journal.
    pub fn take_notes(&mut self) -> Vec<(Note, Option<sip::Error>)> {
        let mut out = Vec::new();
        self.channels.notes(&mut out);
        out
    }

    pub fn inbound_note(&mut self, scope: Scope) -> Result<Option<Note>, Error> {
        self.check_inbound(scope)?;
        Ok(self.channels.bridge(scope)?.io.notes.pop_front())
    }
}

struct Offer {
    socket: Socket,
    peer: Peer,
    selected: bool,
}

enum Ingress {
    Unset,
    Owner,
    Socket(Socket),
}

impl Ingress {
    fn socket(&self) -> Option<&Socket> {
        match self {
            Self::Socket(fd) => Some(fd),
            _ => None,
        }
    }
}

struct Local {
    scope: Scope,
    now: u64,
    endpoint: wire::Endpoint,
    output: u64,
    addresses: (Ipv6Addr, Ipv6Addr),
    link: Option<Socket>,
    forward: Option<Socket>,
    ingress: Ingress,
    pending: Option<Offer>,
    connection: Option<Socket>,
    stream: u64,
    read: Vec<u8>,
    notes: VecDeque<Note>,
    uncertain: bool,
    reply_entered: bool,
}

impl Local {
    fn write(&mut self, reply: bool, bytes: &[u8]) -> Outcome {
        if self.uncertain || bytes.is_empty() {
            return Outcome::Rejected;
        }
        let socket = if reply {
            &self.connection
        } else {
            &self.forward
        };
        let Some(socket) = socket else {
            return Outcome::Rejected;
        };
        self.reply_entered |= reply;
        let result = socket.send_once(bytes);
        self.uncertain |= result == Outcome::Unknown;
        result
    }
}

impl Port for Local {
    fn scope(&self) -> wire::Scope {
        wire::Scope {
            binding: self.scope.key.binding,
            path: self.scope.path,
        }
    }
    fn now_ns(&self) -> u64 {
        self.now
    }
    fn note(&mut self, note: Note) -> Result<(), Error> {
        if self.notes.len() == 64 {
            self.notes.pop_front();
        }
        self.notes.push_back(note);
        Ok(())
    }
    fn begin(&mut self, local: Ipv6Addr, peer: Ipv6Addr, server: u16) -> bool {
        !self.uncertain
            && self.link.is_some()
            && self.forward.is_some()
            && self.addresses == (local, peer)
            && self.endpoint.local == server
    }
    fn enqueue(&mut self, prefix: &[u8; 40], data: &[u8]) -> Poll<usize> {
        let Some(link) = &self.link else {
            return Poll::Failed;
        };
        if self.uncertain || data.len() > u16::MAX as usize {
            return Poll::Failed;
        }
        let record = [prefix.as_slice(), data].concat();
        match link.try_send(&record) {
            Ok(n) if n == record.len() => Poll::Ready(n),
            Err(error) if error.kind() == ErrorKind::WouldBlock => Poll::Blocked,
            _ => {
                self.uncertain = true;
                Poll::Failed
            }
        }
    }
    fn output(&mut self, limit: usize) -> Poll<Vec<u8>> {
        let Some(link) = &self.link else {
            return Poll::Failed;
        };
        let mut bytes = vec![0; limit];
        match link.recv(&mut bytes, false) {
            Ok(Some(n)) => {
                bytes.truncate(n);
                Poll::Ready(bytes)
            }
            Ok(None) => Poll::Blocked,
            Err(_) => Poll::Failed,
        }
    }
    fn forward(&mut self, channel: u64, data: &[u8]) -> Outcome {
        if channel != self.output {
            return Outcome::Rejected;
        }
        self.write(false, data)
    }
    fn read(&mut self, limit: usize) -> Poll<&[u8]> {
        let Some(stream) = &self.connection else {
            return Poll::Failed;
        };
        self.read.resize(limit, 0);
        match stream.receive(&mut self.read, true) {
            Ok(Some(n)) => Poll::Ready(&self.read[..n]),
            Ok(None) => Poll::Blocked,
            Err(_) => Poll::Failed,
        }
    }
    fn accept(&mut self) -> Poll<Peer> {
        let Some(item) = &mut self.pending else {
            return Poll::Blocked;
        };
        if item.selected {
            return Poll::Failed;
        }
        item.selected = true;
        Poll::Ready(Peer {
            address: item.peer.address,
            port: item.peer.port,
        })
    }
    fn select(&mut self, accepted: bool) {
        let Some(item) = self.pending.take() else {
            return;
        };
        if accepted && item.selected && self.connection.is_none() {
            if let Some(epoch) = self.stream.checked_add(1) {
                self.stream = epoch;
                self.connection = Some(item.socket);
            }
        }
    }
    fn reply(&mut self, epoch: u64, message: &str, timeout: Duration) -> Outcome {
        // A nonblocking write has no wait budget or retry after a short write.
        if epoch != self.stream || timeout.is_zero() {
            return Outcome::Rejected;
        }
        self.write(true, message.as_bytes())
    }
    fn release(&mut self, reader: Reader) {
        match reader {
            Reader::Connection => {
                self.connection = None;
                self.read.clear();
            }
            Reader::Listener => self.pending = None,
            Reader::Link => {
                self.link = None;
                self.forward = None;
                self.ingress = Ingress::Unset;
            }
        }
    }
}

/// One reader and one monotonically numbered stream lifetime per path.
/// Only Channels can expose these events to Registration::channel.
pub(super) struct Bridge {
    io: Local,
    state: ImsInbound<Arrival>,
}

impl Bridge {
    fn new(
        scope: Scope,
        path: wire::Path,
        endpoint: wire::Endpoint,
        output: u64,
        link: Socket,
        forward: Socket,
    ) -> Result<Self, Error> {
        if link.same(&forward) {
            return Err(Error::Stale);
        }
        let io = Local {
            scope,
            now: 0,
            endpoint,
            output,
            addresses: path.addresses(),
            link: Some(link),
            forward: Some(forward),
            ingress: Ingress::Unset,
            pending: None,
            connection: None,
            stream: 0,
            read: Vec::new(),
            notes: VecDeque::new(),
            uncertain: false,
            reply_entered: false,
        };
        Ok(Self {
            state: ImsInbound::new(io.scope(), path)?,
            io,
        })
    }

    pub(super) fn scope(&self) -> Scope {
        self.io.scope
    }
    pub(super) fn notes(&mut self, out: &mut Vec<(Note, Option<sip::Error>)>) {
        for note in self.io.notes.drain(..) {
            let why = self.state.framing_error();
            out.push((note, why.filter(|_| note == Note::FramingError)));
        }
    }
    pub(super) fn uncertain(&self) -> bool {
        self.io.uncertain || self.state.uncertain()
    }
    pub(super) fn sockets(&self) -> impl Iterator<Item = &Socket> {
        self.io
            .link
            .iter()
            .chain(&self.io.forward)
            .chain(self.io.ingress.socket())
            .chain(&self.io.connection)
            .chain(self.io.pending.iter().map(|p| &p.socket))
    }
    pub(super) fn readers(&self) -> impl Iterator<Item = RawFd> + '_ {
        self.io
            .link
            .iter()
            .filter(|_| self.state.readers().contains(&Reader::Link))
            .chain(self.io.ingress.socket())
            .chain(self.io.connection.iter())
            .map(Socket::id)
    }
    pub(super) fn buffered(&self) -> bool {
        self.has_messages()
            || (self.io.pending.is_some() && self.state.readers().contains(&Reader::Listener))
    }
    pub(super) fn has_messages(&self) -> bool {
        self.state.pending() != 0
    }
    pub(super) fn live(&self, stream: u64) -> bool {
        self.io.connection.is_some() && self.state.epoch() == stream && !self.uncertain()
    }
    pub(super) fn input(&mut self, channel: u64, socket: Socket) -> Result<(), Error> {
        if self.io.link.is_none() || self.uncertain() {
            return Err(Error::Aborted);
        }
        if channel != self.io.endpoint.channel {
            return Err(Error::Stale);
        }
        if !matches!(self.io.ingress, Ingress::Unset) {
            return Err(Error::InProgress);
        }
        self.io.ingress = Ingress::Socket(socket);
        Ok(())
    }
    pub(super) fn retire_listener(&mut self) {
        self.io.pending = None;
        if self.io.connection.is_none() {
            self.io.ingress = Ingress::Unset;
        }
    }
    pub(super) fn offer(&mut self, peer: Peer, stream: Socket) -> Result<(), Error> {
        if self.io.link.is_none() || self.uncertain() {
            return Err(Error::Aborted);
        }
        if self.io.pending.is_some() {
            return Err(Error::InProgress);
        }
        self.io.pending = Some(Offer {
            socket: stream,
            peer,
            selected: false,
        });
        Ok(())
    }
    pub(super) fn receive(
        &mut self,
        now: u64,
        channel: u64,
        data: &[u8],
        timing: Option<Arrival>,
    ) -> Result<(), Error> {
        if self.io.link.is_none() || self.uncertain() {
            return Err(Error::Aborted);
        }
        if self.io.ingress.socket().is_some() {
            return Err(Error::InProgress);
        }
        if channel != self.io.endpoint.channel {
            return Ok(());
        }
        self.io.ingress = Ingress::Owner;
        self.io.now = now;
        self.state.receive(&mut self.io, channel, data, timing)?;
        if self.uncertain() {
            return Err(Error::Aborted);
        }
        Ok(())
    }
    fn read_input(&mut self, ready: &[RawFd]) -> Result<(), Error> {
        let Some(socket) = self.io.ingress.socket().filter(|s| ready.contains(&s.id())) else {
            return Ok(());
        };
        let mut bytes = vec![0; usize::from(u16::MAX)];
        let n = match socket.recv(&mut bytes, false) {
            Ok(Some(n)) => n,
            Ok(None) => return Ok(()),
            Err(error) => {
                self.io.note(Note::IoError)?;
                self.close()?;
                return Err(error);
            }
        };
        let channel = self.io.endpoint.channel;
        self.state
            .receive(&mut self.io, channel, &bytes[..n], None)?;
        if self.uncertain() {
            return Err(Error::Aborted);
        }
        Ok(())
    }
    pub(super) fn take(
        &mut self,
        now: u64,
        ready: &[RawFd],
    ) -> Result<Option<(Route, Arrived)>, Error> {
        self.io.now = now;
        // Consume an existing SIP batch before accepting additional bytes.
        if self.state.pending() == 0 {
            let mut inputs = Vec::with_capacity(3);
            for &reader in self.state.readers() {
                let active = match reader {
                    Reader::Listener => self.io.pending.is_some(),
                    Reader::Link => self
                        .io
                        .link
                        .as_ref()
                        .is_some_and(|s| ready.contains(&s.id())),
                    Reader::Connection => self
                        .io
                        .connection
                        .as_ref()
                        .is_some_and(|s| ready.contains(&s.id())),
                };
                if active {
                    inputs.push(reader);
                }
            }
            if !inputs.is_empty() {
                self.state
                    .process(&mut self.io, self.state.epoch(), &inputs)?;
            }
            if !self.has_messages() {
                self.read_input(ready)?;
            }
        }
        let route = Route {
            path: self.io.scope.path,
            stream: Some(self.state.epoch()),
        };
        Ok(self
            .state
            .take(&mut self.io, Arrived::new)?
            .map(|(_, packet)| (route, packet)))
    }
    pub(super) fn answer(&mut self, now: u64, stream: u64, text: &str) -> Outcome {
        if !self.live(stream) {
            return Outcome::Rejected;
        }
        self.io.now = now;
        self.io.reply_entered = false;
        match self.state.answer(&mut self.io, text) {
            Ok(true) => Outcome::Confirmed,
            _ if self.io.reply_entered || self.uncertain() => {
                // A failed post-write flush must not be a new send opportunity.
                self.io.uncertain = true;
                Outcome::Unknown
            }
            _ => Outcome::Rejected,
        }
    }
    pub(super) fn close(&mut self) -> Result<(), Error> {
        self.state.close(&mut self.io)?;
        // There may be admitted descriptors even before the first open event.
        self.io.release(Reader::Listener);
        self.io.release(Reader::Link);
        Ok(())
    }
}
