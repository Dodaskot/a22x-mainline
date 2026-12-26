use crate::inbound::{Bridge, Note, Peer, Scope};
use crate::registration::{
    timing::{Arrival, Arrived},
    Reader,
};
use crate::{
    sip,
    socket::{self, Socket},
    Error, Key, Outcome, Route,
};
use std::collections::VecDeque;
use std::os::fd::{OwnedFd, RawFd};

// Same bound as Channel::packet. Never present a truncated datagram to SIP.
const MAX_PACKET: usize = 2 * sip::MAX_HEADER;

struct Stream {
    socket: Socket,
    frames: sip::SipRecords,
    pending: VecDeque<String>,
}

struct Path {
    id: u64,
    datagram: Option<Socket>,
    stream: Option<Stream>,
    inbound: Option<Bridge>,
    stream_epoch: u64,
    ids: Vec<RawFd>,
    prefer_stream: bool,
}
impl Path {
    fn sockets(&self) -> impl Iterator<Item = &Socket> {
        self.datagram
            .iter()
            .chain(self.stream.iter().map(|s| &s.socket))
            .chain(self.inbound.iter().flat_map(Bridge::sockets))
    }
    fn refresh_ids(&mut self) {
        self.ids.clear();
        self.ids.extend(self.datagram.iter().map(Socket::id));
        self.ids.extend(self.stream.iter().map(|s| s.socket.id()));
        self.ids
            .extend(self.inbound.iter().flat_map(Bridge::readers));
    }
    fn socket(&self, stream: Option<u64>) -> Option<&Socket> {
        match stream {
            None => self.datagram.as_ref(),
            Some(epoch) if self.stream_epoch == epoch => self.stream.as_ref().map(|s| &s.socket),
            _ => None,
        }
    }
    fn attach(&mut self, stream: Option<u64>, socket: Socket) -> Result<(), Error> {
        let id = socket.id();
        match stream {
            None if self.datagram.is_none() => self.datagram = Some(socket),
            Some(epoch)
                if self.inbound.is_none() && self.stream.is_none() && epoch > self.stream_epoch =>
            {
                self.stream_epoch = epoch;
                self.stream = Some(Stream {
                    socket,
                    frames: sip::SipRecords::new(),
                    pending: VecDeque::new(),
                });
            }
            _ => return Err(Error::Stale),
        }
        self.ids.push(id);
        Ok(())
    }
    fn detach(&mut self, stream: Option<u64>) -> Result<OwnedFd, Error> {
        let socket = match stream {
            None => self.datagram.take(),
            Some(epoch) if self.stream_epoch == epoch => self.stream.take().map(|s| s.socket),
            _ => None,
        }
        .ok_or(Error::Stale)?;
        self.ids.retain(|&id| id != socket.id());
        Ok(socket.release())
    }
    fn buffered(&self) -> bool {
        self.stream.as_ref().is_some_and(|s| !s.pending.is_empty())
            || self.inbound.as_ref().is_some_and(Bridge::buffered)
    }
    fn datagram(&self, buffer: &mut [u8]) -> Result<Option<Arrived>, Error> {
        let Some(socket) = &self.datagram else {
            return Err(Error::Stale);
        };
        let Some(n) = socket.recv(buffer, false)? else {
            return Ok(None);
        };
        let bytes = &buffer[..n];
        if matches!(bytes, b"" | b"\r\n" | b"\r\n\r\n") {
            return Ok(None);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| Error::Protocol)?;
        if text.contains('\0') || !text.contains("\r\n\r\n") {
            return Err(Error::Protocol);
        }
        Ok(Some(Arrived::new(text.to_owned(), None)))
    }
    fn stream(&mut self, buffer: &mut [u8]) -> Result<Option<Arrived>, Error> {
        let stream = self.stream.as_mut().ok_or(Error::Stale)?;
        if stream.pending.is_empty() {
            let Some(n) = stream.socket.recv(&mut buffer[..sip::MAX_HEADER], true)? else {
                return Ok(None);
            };
            let frames = stream
                .frames
                .feed(&buffer[..n])
                .map_err(|_| Error::Protocol)?;
            if frames
                .iter()
                .any(|m| m.len() > MAX_PACKET || m.contains('\0'))
            {
                return Err(Error::Protocol);
            }
            stream.pending.extend(frames);
        }
        Ok(stream.pending.pop_front().map(|s| Arrived::new(s, None)))
    }
    fn take(&mut self, buffer: &mut [u8], now_ns: u64) -> Result<Option<(Route, Arrived)>, Error> {
        if let Some(inbound) = &mut self.inbound {
            if inbound.has_messages() {
                return inbound.take(now_ns, &[]);
            }
            let ready = socket::ready(&self.ids)?;
            let datagram_ready = self
                .datagram
                .as_ref()
                .is_some_and(|s| ready.contains(&s.id()));
            let inbound_ready =
                inbound.buffered() || inbound.readers().any(|id| ready.contains(&id));
            if inbound_ready && (!datagram_ready || self.prefer_stream) {
                self.prefer_stream = false;
                let result = inbound.take(now_ns, &ready);
                self.refresh_ids();
                return result;
            }
            if !datagram_ready {
                return Ok(None);
            }
            self.prefer_stream = true;
            let result = self.datagram(buffer);
            if matches!(result, Err(Error::Aborted)) {
                let _ = self.detach(None)?;
            }
            return result.map(|item| item.map(|a| (Route::datagram(self.id), a)));
        }
        // Buffered records have already been read once. Never read more
        // bytes from a stream until its bounded batch has been consumed.
        let stream = if self.buffered() {
            true
        } else if self.ids.len() == 2 {
            let ready = socket::ready(&self.ids)?;
            if ready.is_empty() {
                return Ok(None);
            }
            let has_stream = self
                .stream
                .as_ref()
                .is_some_and(|s| ready.contains(&s.socket.id()));
            has_stream && (ready.len() == 1 || self.prefer_stream)
        } else if self.ids.is_empty() {
            return Ok(None);
        } else {
            self.stream.is_some()
        };
        self.prefer_stream = !stream;
        let stream = stream.then_some(self.stream_epoch);
        let route = Route {
            path: self.id,
            stream,
        };
        let packet = if stream.is_some() {
            self.stream(buffer)
        } else {
            self.datagram(buffer)
        };
        match packet {
            Ok(item) => Ok(item.map(|packet| (route, packet))),
            Err(error) => {
                // SipRecords requires disposal after a framing error. A bad
                // datagram is self-contained and has already been consumed.
                if stream.is_some() || error == Error::Aborted {
                    let _ = self.detach(stream)?;
                }
                Err(error)
            }
        }
    }
}

// Kept private so the scheduler cannot obtain a second unscoped reader.
pub(super) struct Channels {
    paths: Vec<Path>,
    buffer: Box<[u8]>,
    pub now_ns: u64,
}

impl Channels {
    pub fn new() -> Self {
        Self {
            paths: Vec::new(),
            buffer: vec![0; MAX_PACKET].into_boxed_slice(),
            now_ns: 0,
        }
    }
    pub fn attach(&mut self, route: Route, fd: OwnedFd) -> Result<(), Error> {
        if route.path == 0 || route.stream == Some(0) {
            return Err(Error::InvalidArgs);
        }
        let socket = Socket::connected(fd, route.stream.is_some())?;
        if self
            .paths
            .iter()
            .flat_map(Path::sockets)
            .any(|s| s.same(&socket))
        {
            return Err(Error::Stale);
        }
        self.entry(route.path)?.attach(route.stream, socket)
    }
    fn entry(&mut self, id: u64) -> Result<&mut Path, Error> {
        if let Some(i) = self.paths.iter().position(|p| p.id == id) {
            return Ok(&mut self.paths[i]);
        }
        // Active path, initial backup, replacement and every retained route.
        if self.paths.len() >= sip::MAX_TRANSACTIONS + 3 {
            return Err(Error::TooMany);
        }
        self.paths.push(Path {
            id,
            datagram: None,
            stream: None,
            inbound: None,
            stream_epoch: 0,
            ids: Vec::with_capacity(3),
            prefer_stream: false,
        });
        self.paths.last_mut().ok_or(Error::TooMany)
    }
    pub fn install(&mut self, bridge: Bridge) -> Result<(), Error> {
        if self
            .paths
            .iter()
            .flat_map(Path::sockets)
            .any(|s| bridge.sockets().any(|i| i.same(s)))
        {
            return Err(Error::Stale);
        }
        let path = self.entry(bridge.scope().path)?;
        // A fresh bridge starts at stream epoch 1. Never collide with
        // transactions from an earlier direct stream on this path.
        if path.inbound.is_some() || path.stream_epoch != 0 {
            return Err(Error::Stale);
        }
        path.inbound = Some(bridge);
        Ok(())
    }
    fn scoped(&mut self, scope: Scope) -> Result<&mut Path, Error> {
        self.paths
            .iter_mut()
            .find(|p| p.id == scope.path && p.inbound.as_ref().is_some_and(|i| i.scope() == scope))
            .ok_or(Error::Stale)
    }
    pub fn bridge(&mut self, scope: Scope) -> Result<&mut Bridge, Error> {
        self.scoped(scope)?.inbound.as_mut().ok_or(Error::Stale)
    }
    pub fn input(&mut self, scope: Scope, channel: u64, socket: Socket) -> Result<(), Error> {
        if self
            .paths
            .iter()
            .flat_map(Path::sockets)
            .any(|s| socket.same(s))
        {
            return Err(Error::Stale);
        }
        let path = self.scoped(scope)?;
        path.inbound
            .as_mut()
            .ok_or(Error::Stale)?
            .input(channel, socket)?;
        path.refresh_ids();
        Ok(())
    }
    pub fn active(&mut self, active: Option<u64>) {
        for path in &mut self.paths {
            if active != Some(path.id) {
                if let Some(bridge) = &mut path.inbound {
                    bridge.retire_listener();
                    path.refresh_ids();
                }
            }
        }
    }
    pub fn offer(&mut self, scope: Scope, peer: Peer, stream: Socket) -> Result<(), Error> {
        if self
            .paths
            .iter()
            .flat_map(Path::sockets)
            .any(|s| stream.same(s))
        {
            return Err(Error::Stale);
        }
        self.bridge(scope)?.offer(peer, stream)
    }
    pub fn receive(
        &mut self,
        scope: Scope,
        now: u64,
        channel: u64,
        data: &[u8],
        timing: Option<Arrival>,
    ) -> Result<(), Error> {
        let path = self.scoped(scope)?;
        let result = path
            .inbound
            .as_mut()
            .ok_or(Error::Stale)?
            .receive(now, channel, data, timing);
        path.refresh_ids();
        result
    }
    pub fn close_inbound(&mut self, scope: Scope) -> Result<(), Error> {
        let path = self.scoped(scope)?;
        path.inbound.as_mut().ok_or(Error::Stale)?.close()?;
        path.refresh_ids();
        Ok(())
    }
    pub fn inbound_fault(&self) -> Option<Key> {
        self.paths
            .iter()
            .filter_map(|p| p.inbound.as_ref())
            .find(|i| i.uncertain())
            .map(|i| i.scope().key)
    }
    pub fn notes(&mut self, out: &mut Vec<(Note, Option<sip::Error>)>) {
        for bridge in self.paths.iter_mut().filter_map(|p| p.inbound.as_mut()) {
            bridge.notes(out);
        }
    }
    pub fn live(&self, route: Route) -> bool {
        self.socket(route).is_some()
            || route.stream.is_some_and(|epoch| {
                self.paths.iter().any(|p| {
                    p.id == route.path && p.inbound.as_ref().is_some_and(|i| i.live(epoch))
                })
            })
    }
    pub fn answer(&mut self, route: Route, message: &str) -> Option<Outcome> {
        let stream = route.stream?;
        let path = self.paths.iter_mut().find(|p| p.id == route.path)?;
        let outcome = path.inbound.as_mut()?.answer(self.now_ns, stream, message);
        path.refresh_ids();
        Some(outcome)
    }
    pub fn detach(&mut self, route: Route) -> Result<OwnedFd, Error> {
        self.paths
            .iter_mut()
            .find(|p| p.id == route.path)
            .ok_or(Error::Stale)?
            .detach(route.stream)
    }
    pub fn retire(&mut self, path: u64) {
        self.paths.retain(|p| p.id != path);
    }
    pub fn socket(&self, route: Route) -> Option<&Socket> {
        self.paths
            .iter()
            .find(|p| p.id == route.path)?
            .socket(route.stream)
    }
    pub fn poll_fds(&self) -> impl Iterator<Item = RawFd> + '_ {
        self.paths.iter().flat_map(|p| p.ids.iter().copied())
    }
    pub fn pending(&self) -> bool {
        self.paths.iter().any(Path::buffered)
    }
    pub fn initial(&mut self, id: u64) -> Result<Option<Arrived>, Error> {
        let path = self
            .paths
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or(Error::Stale)?;
        let packet = path.datagram(&mut self.buffer);
        if matches!(packet, Err(Error::Aborted)) {
            let _ = path.detach(None)?;
        }
        packet
    }
}
impl Reader for Channels {
    type Id = RawFd;
    fn ids(&self, id: u64) -> &[RawFd] {
        self.paths
            .iter()
            .find(|p| p.id == id)
            .map_or(&[], |p| p.ids.as_slice())
    }
    fn buffered(&self, id: u64) -> bool {
        self.paths.iter().any(|p| p.id == id && p.buffered())
    }
    fn ready(&mut self, ids: &[RawFd], _: u64) -> Result<Vec<RawFd>, Error> {
        socket::ready(ids)
    }
    fn take(&mut self, id: u64, _: u64) -> Result<Option<(Route, Arrived)>, Error> {
        let Some(path) = self.paths.iter_mut().find(|p| p.id == id) else {
            return Ok(None);
        };
        path.take(&mut self.buffer, self.now_ns)
    }
}
