// SPDX-License-Identifier: GPL-2.0-or-later
//! SIP over TCP from the P-CSCF to our protected server port. Linux owns the
//! connection state inside a private network namespace with one TUN device.
//! Only segments of the negotiated association cross its border.
//!
//! The scheduler has its own reader for such a stream. This module supplies
//! the local ends it wants: a link for IP packets, one for outgoing and one
//! for incoming segments, and a Unix stream per accepted connection.
use crate::esp::Esp;
use std::{
    collections::VecDeque,
    io::{self, ErrorKind, Read, Write},
    net::{Ipv6Addr, SocketAddrV6},
    os::{
        fd::{AsRawFd, OwnedFd, RawFd},
        unix::net::{UnixDatagram, UnixStream},
    },
};

const RETRY_NS: u64 = 30_000_000_000;
pub(crate) const OPEN_TICK_NS: u64 = 20_000_000;
const BATCH: usize = 32;
const PREFIX: usize = 40;

/// A started helper. It must finish or fail by itself within a few seconds.
pub trait Opening {
    fn poll(&mut self) -> Option<io::Result<Box<dyn Tunnel>>>;
}

pub trait Stream: Read + Write + AsRawFd {}
impl<T: Read + Write + AsRawFd> Stream for T {}

/// One TUN and one listening socket in their own namespace, nonblocking.
pub trait Tunnel {
    fn fds(&self) -> [RawFd; 2];
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<Option<usize>>;
    fn send(&mut self, packet: &[u8]) -> io::Result<()>;
    fn accept(&mut self) -> io::Result<Option<(Box<dyn Stream>, SocketAddrV6)>>;
}

/// What the scheduler attaches, in this order. Channels are ours to name.
pub enum Event {
    Attach {
        input_channel: u64,
        output_channel: u64,
        peer_port: u16,
        link: OwnedFd,
        forward: OwnedFd,
    },
    Input {
        channel: u64,
        socket: OwnedFd,
    },
    Connected {
        peer: Ipv6Addr,
        port: u16,
        stream: OwnedFd,
    },
}

struct Pipe {
    peer: Box<dyn Stream>,
    local: UnixStream,
    to_peer: Vec<u8>,
    to_local: Vec<u8>,
}

struct Open {
    tunnel: Box<dyn Tunnel>,
    link: UnixDatagram,
    forward: UnixDatagram,
    input: UnixDatagram,
    pipe: Option<Pipe>,
}

enum State {
    Idle,
    Opening(Box<dyn Opening>),
    Open(Box<Open>),
}

pub(crate) struct Inbound {
    state: State,
    events: VecDeque<Event>,
    segments: VecDeque<Vec<u8>>,
    retry_ns: u64,
}

fn blocked(e: &io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
}

fn pair() -> io::Result<(UnixDatagram, OwnedFd)> {
    let (ours, theirs) = UnixDatagram::pair()?;
    ours.set_nonblocking(true)?;
    Ok((ours, theirs.into()))
}

/// False once this direction has ended. A short write keeps the rest.
fn copy(
    from: &mut dyn Read,
    to: &mut dyn Write,
    held: &mut Vec<u8>,
    buffer: &mut [u8],
) -> io::Result<()> {
    for _ in 0..BATCH {
        if held.is_empty() {
            match from.read(buffer) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(n) => held.extend_from_slice(&buffer[..n]),
                Err(e) if blocked(&e) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        match to.write(held) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => drop(held.drain(..n)),
            Err(e) if blocked(&e) => return Ok(()),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

impl Inbound {
    pub(crate) fn new() -> Self {
        Self {
            state: State::Idle,
            events: VecDeque::new(),
            segments: VecDeque::new(),
            retry_ns: 0,
        }
    }

    /// A verified segment. Only a first SYN can ask for the listener, and
    /// only once in 30 s after a failure. TCP itself repeats a lost one.
    /// Returns whether the owner has to start a helper now.
    pub(crate) fn segment(&mut self, now_ns: u64, bytes: &[u8]) -> bool {
        let start = matches!(self.state, State::Idle);
        if start && (bytes[13] & 0x17 != 0x02 || now_ns < self.retry_ns) {
            return false;
        }
        if self.segments.len() < BATCH {
            self.segments.push_back(bytes.to_vec());
        }
        start
    }

    pub(crate) fn opened(&mut self, now_ns: u64, helper: io::Result<Box<dyn Opening>>) {
        self.retry_ns = now_ns.saturating_add(RETRY_NS);
        match helper {
            Ok(helper) => self.state = State::Opening(helper),
            Err(_) => self.close(),
        }
    }

    fn close(&mut self) {
        self.state = State::Idle;
        self.events.clear();
        self.segments.clear();
    }

    pub(crate) fn take(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    /// Progress without any readable descriptor: a helper which still runs,
    /// or a socket which did not take everything yet.
    pub(crate) fn ticking(&self) -> bool {
        match &self.state {
            State::Idle => false,
            State::Opening(_) => true,
            State::Open(o) => {
                !self.segments.is_empty()
                    || o.pipe
                        .as_ref()
                        .is_some_and(|p| !p.to_peer.is_empty() || !p.to_local.is_empty())
            }
        }
    }

    pub(crate) fn fds(&self, out: &mut Vec<RawFd>) {
        if let State::Open(o) = &self.state {
            out.extend(o.tunnel.fds());
            out.extend([o.link.as_raw_fd(), o.forward.as_raw_fd()]);
            if let Some(p) = &o.pipe {
                // A full side has no reader interest until it drains.
                out.extend(p.to_local.is_empty().then(|| p.peer.as_raw_fd()));
                out.extend(p.to_peer.is_empty().then(|| p.local.as_raw_fd()));
            }
        }
    }

    fn start(&mut self, tunnel: Box<dyn Tunnel>, peer_port: u16, channel: u64) -> io::Result<()> {
        let (link, link_remote) = pair()?;
        let (forward, forward_remote) = pair()?;
        let (input, input_remote) = pair()?;
        self.events.push_back(Event::Attach {
            input_channel: channel,
            output_channel: channel + 1,
            peer_port,
            link: link_remote,
            forward: forward_remote,
        });
        self.events.push_back(Event::Input {
            channel,
            socket: input_remote,
        });
        self.state = State::Open(Box::new(Open {
            tunnel,
            link,
            forward,
            input,
            pipe: None,
        }));
        Ok(())
    }

    /// Move everything that is ready. send gets one sealed segment.
    pub(crate) fn poll(
        &mut self,
        (peer, peer_port): (Ipv6Addr, u16),
        (esp, spi): (&mut Esp, u32),
        channel: u64,
        buffer: &mut [u8],
        send: &mut dyn FnMut(&[u8]),
    ) {
        if let State::Opening(helper) = &mut self.state {
            let Some(result) = helper.poll() else { return };
            if result
                .and_then(|tunnel| self.start(tunnel, peer_port, channel))
                .is_err()
            {
                self.close();
            }
        }
        let State::Open(open) = &mut self.state else {
            return;
        };
        if open
            .pump(
                (peer, peer_port),
                (esp, spi),
                &mut self.segments,
                &mut self.events,
                buffer,
                send,
            )
            .is_err()
        {
            self.close();
        }
    }
}

impl Open {
    fn pump(
        &mut self,
        (peer, peer_port): (Ipv6Addr, u16),
        (esp, spi): (&mut Esp, u32),
        segments: &mut VecDeque<Vec<u8>>,
        events: &mut VecDeque<Event>,
        buffer: &mut [u8],
        send: &mut dyn FnMut(&[u8]),
    ) -> io::Result<()> {
        while let Some(segment) = segments.front() {
            match self.input.send(segment) {
                Ok(_) => segments.pop_front(),
                Err(e) if blocked(&e) => break,
                Err(e) => return Err(e),
            };
        }
        for _ in 0..BATCH {
            match self.link.recv(buffer) {
                Ok(n) if n > PREFIX => match self.tunnel.send(&buffer[..n]) {
                    Err(e) if !blocked(&e) => return Err(e),
                    _ => {}
                },
                Ok(_) => {}
                Err(e) if blocked(&e) => break,
                Err(e) => return Err(e),
            }
        }
        for _ in 0..BATCH {
            let Some(n) = self.tunnel.recv(buffer)? else {
                break;
            };
            // The consumer checks addresses, ports and length again. A full
            // queue is a lost packet, which TCP repairs.
            match self.link.send(&buffer[..n]) {
                Err(e) if !blocked(&e) => return Err(e),
                _ => {}
            }
        }
        for _ in 0..BATCH {
            match self.forward.recv(buffer) {
                Ok(n) if n >= 20 => {
                    if let Some(packet) = esp.seal(spi, crate::esp::TCP, &buffer[..n]) {
                        send(&packet);
                    }
                }
                Ok(_) => {}
                Err(e) if blocked(&e) => break,
                Err(e) => return Err(e),
            }
        }
        while let Some((stream, from)) = self.tunnel.accept()? {
            if self.pipe.is_some() || (*from.ip(), from.port()) != (peer, peer_port) {
                continue;
            }
            let (local, remote) = UnixStream::pair()?;
            local.set_nonblocking(true)?;
            events.push_back(Event::Connected {
                peer,
                port: peer_port,
                stream: remote.into(),
            });
            self.pipe = Some(Pipe {
                peer: stream,
                local,
                to_peer: Vec::new(),
                to_local: Vec::new(),
            });
        }
        if let Some(p) = &mut self.pipe {
            let received = copy(&mut *p.peer, &mut p.local, &mut p.to_local, buffer);
            let sent = copy(&mut p.local, &mut *p.peer, &mut p.to_peer, buffer);
            if received.and(sent).is_err() {
                // Both ends see the close. The next connection is a new one.
                self.pipe = None;
            }
        }
        Ok(())
    }
}
