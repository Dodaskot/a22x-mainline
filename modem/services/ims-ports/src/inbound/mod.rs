//! One inbound server stream per registered path. The path owner supplies
//! already admitted data, ordinary SIP bytes and synchronous receipts.
//! No handles, authentication operations or credentials enter this module.

pub mod clock;
use super::{sip, Binding, Error, Outcome};
use std::collections::VecDeque;
use std::net::Ipv6Addr;
use std::time::Duration;

const OPEN_INTERVAL_NS: u64 = 30_000_000_000;
const READ_LIMIT: usize = 16_384;
const OUTPUT_LIMIT: usize = 32;
const PREFIX: usize = 40;
const MAX_FRAME: usize = PREFIX + u16::MAX as usize;
const REPLY_TIMEOUT: Duration = Duration::from_millis(250);
const READERS: &[Reader] = &[Reader::Link, Reader::Listener, Reader::Connection];

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Scope {
    pub binding: Binding,
    pub path: u64,
}

/// The channel is an opaque local handle allocated by the path owner.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Endpoint {
    pub peer: u16,
    pub local: u16,
    pub channel: u64,
}

/// Header metadata from the owner, with no associated stream body.
#[derive(Clone, Copy)]
pub struct Header {
    pub endpoint: Endpoint,
    pub header_bytes: usize,
    pub available: usize,
    pub flags: u8,
}

impl Endpoint {
    /// Configure the expected local tuple once per observation window owner.
    pub const fn new(peer: u16, local: u16, channel: u64) -> Self {
        Self {
            peer,
            local,
            channel,
        }
    }

    /// This decision also supplies the local flag to timing::Event::tcp.
    pub fn owns(self, header: Header) -> bool {
        self == header.endpoint
    }
    pub fn matches(self, header: Header) -> bool {
        self.owns(header)
            && (20..=60).contains(&header.header_bytes)
            && header.header_bytes.is_multiple_of(4)
            && header.header_bytes <= header.available
    }
}

impl Header {
    /// Parse only metadata from a data item already admitted by the owner.
    pub fn parse(channel: u64, bytes: &[u8]) -> Option<Self> {
        if !(20..=usize::from(u16::MAX)).contains(&bytes.len()) {
            return None;
        }
        Some(Self {
            endpoint: Endpoint::new(
                u16::from_be_bytes([bytes[0], bytes[1]]),
                u16::from_be_bytes([bytes[2], bytes[3]]),
                channel,
            ),
            header_bytes: usize::from(bytes[12] >> 4) * 4,
            available: bytes.len(),
            flags: bytes[13],
        })
    }
}

/// A typed local path with separately allocated input and output channel IDs.
#[derive(Clone, Copy)]
pub struct Path {
    endpoint: Endpoint,
    output_channel: u64,
    local: Ipv6Addr,
    peer: Ipv6Addr,
}

impl Path {
    pub fn new(
        endpoint: Endpoint,
        output_channel: u64,
        local: &str,
        peer: &str,
    ) -> Result<Self, Error> {
        Ok(Self {
            endpoint,
            output_channel,
            local: local.parse().map_err(|_| Error::InvalidArgs)?,
            peer: peer.parse().map_err(|_| Error::InvalidArgs)?,
        })
    }

    pub fn addresses(&self) -> (Ipv6Addr, Ipv6Addr) {
        (self.local, self.peer)
    }

    /// Keep the fixed local envelope on the stack. The original, already
    /// accepted bytes remain borrowed and need no second allocation.
    fn prefix(self, length: u16) -> [u8; PREFIX] {
        let mut bytes = [0u8; PREFIX];
        bytes[0] = 0x60;
        bytes[4..6].copy_from_slice(&length.to_be_bytes());
        bytes[6] = 6;
        bytes[7] = 64;
        bytes[8..24].copy_from_slice(&self.peer.octets());
        bytes[24..40].copy_from_slice(&self.local.octets());
        bytes
    }

    fn output<'a>(&self, bytes: &'a [u8]) -> Option<&'a [u8]> {
        (bytes.len() >= PREFIX + 20
            && bytes[0] >> 4 == 6
            && bytes[6] == 6
            && bytes[8..24] == self.local.octets()
            && bytes[24..40] == self.peer.octets()
            && usize::from(u16::from_be_bytes([bytes[4], bytes[5]])) == bytes.len() - PREFIX
            && bytes[40..42] == self.endpoint.local.to_be_bytes()
            && bytes[42..44] == self.endpoint.peer.to_be_bytes())
        .then(|| &bytes[PREFIX..])
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Reader {
    Link,
    Listener,
    Connection,
}

pub enum Poll<T> {
    Blocked,
    Failed,
    Ready(T),
}

pub struct Peer {
    pub address: Ipv6Addr,
    pub port: u16,
}

/// Only these labels may reach an observer. No request or absolute timestamp
/// is copied into diagnostic state.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Note {
    Unavailable,
    Listening,
    QueueFull,
    LinkError,
    Connected,
    Closed,
    FramingError,
    IoError,
    Received(&'static str),
    Reply(u16),
    TxError,
}

/// The owner retains all external resources. Each call consumes at most one
/// previously offered item. A blocked or uncertain operation is never replayed
/// by this state machine. Rejected observations have no effect on delivery.
pub trait Port {
    fn scope(&self) -> Scope;
    fn now_ns(&self) -> u64;
    fn note(&mut self, note: Note) -> Result<(), Error>;
    fn begin(&mut self, local: Ipv6Addr, peer: Ipv6Addr, server: u16) -> bool;
    fn enqueue(&mut self, prefix: &[u8; PREFIX], data: &[u8]) -> Poll<usize>;
    fn output(&mut self, limit: usize) -> Poll<Vec<u8>>;
    fn forward(&mut self, channel: u64, data: &[u8]) -> Outcome;
    fn read(&mut self, limit: usize) -> Poll<&[u8]>;
    fn accept(&mut self) -> Poll<Peer>;
    fn select(&mut self, accepted: bool);
    fn reply(&mut self, epoch: u64, message: &str, timeout: Duration) -> Outcome;
    fn release(&mut self, reader: Reader);
}

/// T normally denotes ims_registration::timing::Arrival. Keeping the type
/// generic avoids a dependency cycle with registration's projection of Ports.
pub struct ImsInbound<T> {
    scope: Scope,
    path: Path,
    listening: bool,
    connected: bool,
    epoch: u64,
    next_open: Option<u64>,
    last: Option<T>,
    records: sip::SipRecords,
    pending: VecDeque<(String, Option<T>)>,
    replies: sip::Routes<Binding>,
    uncertain: bool,
    framing: Option<sip::Error>,
}

impl<T: Copy> ImsInbound<T> {
    pub fn new(scope: Scope, path: Path) -> Result<Self, Error> {
        if scope.binding.generation == 0
            || scope.path == 0
            || path.endpoint.local == 0
            || path.endpoint.peer == 0
        {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            scope,
            path,
            listening: false,
            connected: false,
            epoch: 0,
            next_open: None,
            last: None,
            records: sip::SipRecords::new(),
            pending: VecDeque::new(),
            replies: sip::Routes::new(scope.binding, scope.path),
            uncertain: false,
            framing: None,
        })
    }

    /// Why the last FramingError closed its connection. Only the class of the
    /// error is kept, never a byte of the message.
    pub fn framing_error(&self) -> Option<sip::Error> {
        self.framing
    }

    fn check(&mut self, port: &impl Port) -> Result<u64, Error> {
        if self.scope != port.scope() {
            return Err(Error::Stale);
        }
        if self.uncertain {
            return Err(Error::Aborted);
        }
        let now = port.now_ns();
        self.replies
            .expire(self.scope.binding, now)
            .map_err(|_| Error::Stale)?;
        Ok(now)
    }

    pub fn uncertain(&self) -> bool {
        self.uncertain
    }
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
    pub fn pending(&self) -> usize {
        self.pending.len()
    }
    pub fn next_open_ns(&self) -> Option<u64> {
        self.next_open
    }
    pub fn readers(&self) -> &'static [Reader] {
        if !self.listening {
            &[]
        } else if self.connected {
            READERS
        } else {
            &READERS[..2]
        }
    }

    fn note(port: &mut impl Port, label: Note) {
        let _ = port.note(label);
    }

    pub fn disconnect(&mut self, port: &mut impl Port) -> Result<(), Error> {
        if self.scope != port.scope() {
            return Err(Error::Stale);
        }
        if self.connected {
            self.connected = false;
            port.release(Reader::Connection);
            Self::note(port, Note::Closed);
        }
        self.records = sip::SipRecords::new();
        self.pending.clear();
        Ok(())
    }

    pub fn close(&mut self, port: &mut impl Port) -> Result<(), Error> {
        self.disconnect(port)?;
        if self.listening {
            self.listening = false;
            port.release(Reader::Listener);
            port.release(Reader::Link);
        }
        Ok(())
    }

    /// The open delay applies only to a subsequent, independently offered
    /// opening event. No timer queues another attempt for the current item.
    pub fn receive(
        &mut self,
        port: &mut impl Port,
        channel: u64,
        data: &[u8],
        timing: Option<T>,
    ) -> Result<(), Error> {
        let now = self.check(port)?;
        let Some(header) = Header::parse(channel, data) else {
            return Ok(());
        };
        if !self.path.endpoint.matches(header) {
            return Ok(());
        }
        if !self.listening {
            if header.flags & 0x17 != 0x02 || self.next_open.is_some_and(|t| now < t) {
                return Ok(());
            }
            self.next_open = Some(now.checked_add(OPEN_INTERVAL_NS).ok_or(Error::TooMany)?);
            if !port.begin(self.path.local, self.path.peer, self.path.endpoint.local) {
                Self::note(port, Note::Unavailable);
                return Ok(());
            }
            self.listening = true;
            self.next_open = None;
            Self::note(port, Note::Listening);
        }
        let length = u16::try_from(data.len()).map_err(|_| Error::TooMany)?;
        match port.enqueue(&self.path.prefix(length), data) {
            Poll::Ready(count) if count == PREFIX + data.len() => self.last = timing,
            Poll::Blocked => Self::note(port, Note::QueueFull),
            Poll::Ready(_) | Poll::Failed => {
                self.close(port)?;
                Self::note(port, Note::LinkError);
            }
        }
        Ok(())
    }

    fn delivery(&mut self, outcome: Outcome) -> Result<(), Error> {
        match outcome {
            Outcome::Confirmed => Ok(()),
            Outcome::Rejected => Err(Error::Rejected),
            Outcome::Unknown => {
                self.uncertain = true;
                Err(Error::Aborted)
            }
        }
    }

    fn flush(&mut self, port: &mut impl Port) -> Result<(), Error> {
        if !self.listening {
            return Ok(());
        }
        for _ in 0..OUTPUT_LIMIT {
            let data = match port.output(MAX_FRAME) {
                Poll::Blocked => break,
                Poll::Failed => return Err(Error::Rejected),
                Poll::Ready(bytes) if bytes.is_empty() => return Err(Error::Rejected),
                Poll::Ready(bytes) => bytes,
            };
            if let Some(ordinary) = self.path.output(&data) {
                self.delivery(port.forward(self.path.output_channel, ordinary))?;
            }
        }
        Ok(())
    }

    fn process_ready(&mut self, port: &mut impl Port, ready: &[Reader]) -> Result<(), Error> {
        if ready.contains(&Reader::Link) {
            self.flush(port)?;
        }
        if self.connected && ready.contains(&Reader::Connection) {
            match port.read(READ_LIMIT) {
                Poll::Blocked => return Ok(()),
                Poll::Failed => return Err(Error::Rejected),
                Poll::Ready([]) => self.disconnect(port)?,
                Poll::Ready(bytes) => {
                    if bytes.len() > READ_LIMIT {
                        return Err(Error::Protocol);
                    }
                    let messages = self.records.feed(bytes).map_err(|e| {
                        self.framing = Some(e);
                        Error::Protocol
                    })?;
                    if self.pending.len() + messages.len() > sip::MAX_RECORDS {
                        self.framing = Some(sip::Error::TooMany);
                        return Err(Error::Protocol);
                    }
                    self.pending
                        .extend(messages.into_iter().map(|m| (m, self.last)));
                }
            }
        }
        if self.listening && ready.contains(&Reader::Listener) {
            let peer = match port.accept() {
                Poll::Blocked => return Ok(()),
                Poll::Failed => return Err(Error::Rejected),
                Poll::Ready(peer) => peer,
            };
            let accept = !self.connected
                && self.path.peer == peer.address
                && self.path.endpoint.peer == peer.port;
            let next = self.epoch.checked_add(1);
            port.select(accept && next.is_some());
            if accept {
                self.epoch = next.ok_or(Error::TooMany)?;
                self.connected = true;
                Self::note(port, Note::Connected);
            }
        }
        Ok(())
    }

    /// Consume the readiness snapshot from a specific stream generation in
    /// output, input, accept order. A stale snapshot cannot affect a new reader.
    pub fn process(
        &mut self,
        port: &mut impl Port,
        epoch: u64,
        ready: &[Reader],
    ) -> Result<(), Error> {
        self.check(port)?;
        if self.epoch != epoch {
            return Err(Error::Stale);
        }
        match self.process_ready(port, ready) {
            Err(Error::Protocol) => {
                Self::note(port, Note::FramingError);
                self.disconnect(port)
            }
            Err(error @ (Error::Rejected | Error::Aborted)) => {
                Self::note(port, Note::IoError);
                self.close(port)?;
                if error == Error::Aborted {
                    Err(error)
                } else {
                    Ok(())
                }
            }
            result => result,
        }
    }

    /// Dequeue and bind the reply route atomically. Use timing::Arrived::new
    /// as the attachment function to keep timing only on INVITE and CANCEL.
    pub fn take<R>(
        &mut self,
        port: &mut impl Port,
        attach: impl FnOnce(String, Option<T>) -> R,
    ) -> Result<Option<(u64, R)>, Error> {
        let now = self.check(port)?;
        let Some((message, stamp)) = self.pending.pop_front() else {
            return Ok(None);
        };
        let route = sip::Route {
            path: self.scope.path,
            stream: Some(self.epoch),
        };
        if !self
            .replies
            .inbound(self.scope.binding, now, route, &message)
            .map_err(|_| Error::Protocol)?
        {
            return Err(Error::Stale);
        }
        let method = match message.split_once(' ').map(|p| p.0) {
            Some("NOTIFY") => "NOTIFY",
            Some("INVITE") => "INVITE",
            Some("CANCEL") => "CANCEL",
            Some("ACK") => "ACK",
            Some("PRACK") => "PRACK",
            Some("UPDATE") => "UPDATE",
            Some("BYE") => "BYE",
            Some("OPTIONS") => "OPTIONS",
            _ => "other",
        };
        Self::note(port, Note::Received(method));
        Ok(Some((self.path.endpoint.channel, attach(message, stamp))))
    }

    /// An absent transaction may be handled by the owner's datagram port.
    /// A known, expired stream must never silently select that fallback.
    pub fn answer(&mut self, port: &mut impl Port, text: &str) -> Result<bool, Error> {
        self.check(port)?;
        let route = self
            .replies
            .stream_for(self.scope.binding, text)
            .map_err(|_| Error::Protocol)?;
        let Some(route) = route else {
            return Ok(false);
        };
        if !self.connected || route.stream != Some(self.epoch) {
            return Err(Error::Stale);
        }
        let result = self
            .delivery(port.reply(self.epoch, text, REPLY_TIMEOUT))
            .and_then(|_| self.flush(port));
        if let Err(error) = result {
            Self::note(port, Note::TxError);
            self.disconnect(port)?;
            return Err(error);
        }
        Self::note(port, Note::Reply(sip::status(text)));
        Ok(true)
    }
}
