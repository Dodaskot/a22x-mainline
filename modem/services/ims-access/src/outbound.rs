// SPDX-License-Identifier: GPL-2.0-or-later
//! One client connection, owned by exactly one protected registration.
//! The P-CSCF answers on it and may also send its own requests there.
//! Linux handles TCP, including retransmissions. Only this link's negotiated
//! endpoints can exchange SIP. Never replay a partial request on a new socket.
//! What waited for a connection that never came is given back: the socket
//! has not taken a byte of it.
use crate::{
    sip::{SipRecords, MAX_RECORDS},
    stream::{Opening, Tunnel, OPEN_TICK_NS},
    Sensitive,
};
use std::{
    collections::VecDeque,
    io::{self, ErrorKind},
    net::Ipv6Addr,
    os::fd::RawFd,
};

const HEADER: usize = 40;
const CONNECT_NS: u64 = 6_000_000_000;
/// Under the ports of a registration. Linux has asked four times by then
/// (tcp_syn_linear_timeouts), and a person waits for this call.
pub(crate) const OPEN_NS: u64 = 3_200_000_000;
const MAX_PENDING: usize = 8;
const BATCH: usize = 32;

/// Only progress and error classes are exposed to the owner.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StreamProgress {
    Opening,
    Queued,
    Connected,
    Written,
    Expired,
    Closed,
    Failed,
    Full,
}

enum State {
    Opening(Box<dyn Opening>),
    Open(Box<dyn Tunnel>),
}

struct Write {
    bytes: Sensitive,
    offset: usize,
    until: u64,
}

pub(crate) struct Outbound {
    state: State,
    connected: bool,
    wait: u64,
    queue: VecDeque<Write>,
    records: SipRecords,
}

pub(crate) struct Route {
    pub local: Ipv6Addr,
    pub peer: Ipv6Addr,
    pub ports: (u16, u16),
}

fn blocked(e: &io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
}

impl Outbound {
    pub fn enqueue(
        stream: &mut Option<Self>,
        now: u64,
        wait: Option<u64>,
        message: &[u8],
        open: impl FnOnce() -> io::Result<Box<dyn Opening>>,
    ) -> StreamProgress {
        let start = stream.is_none();
        if start {
            let Ok(helper) = open() else {
                return StreamProgress::Failed;
            };
            *stream = Some(Self {
                state: State::Opening(helper),
                connected: false,
                wait: wait.unwrap_or(CONNECT_NS),
                queue: VecDeque::new(),
                records: SipRecords::both(),
            });
        }
        let Some(client) = stream else {
            return StreamProgress::Failed;
        };
        if client.queue.len() == MAX_PENDING {
            return StreamProgress::Full;
        }
        let wait = if client.connected {
            CONNECT_NS
        } else {
            client.wait
        };
        client.queue.push_back(Write {
            bytes: Sensitive::new(message.to_vec()),
            offset: 0,
            until: now.saturating_add(wait),
        });
        if start {
            StreamProgress::Opening
        } else {
            StreamProgress::Queued
        }
    }

    pub fn fds(&self, out: &mut Vec<RawFd>) {
        if let State::Open(tunnel) = &self.state {
            out.extend(tunnel.fds());
        }
    }

    pub fn wake(&self, now: u64) -> Option<u64> {
        self.queue
            .front()
            .map(|w| w.until.min(now.saturating_add(OPEN_TICK_NS)))
    }

    /// The caller has already checked the inbound association and TCP tuple.
    /// A busy TUN drops a segment. Recovery belongs to TCP, never to SIP.
    pub fn receive(&mut self, local: Ipv6Addr, peer: Ipv6Addr, segment: &[u8]) {
        let State::Open(tunnel) = &mut self.state else {
            return;
        };
        let Ok(length) = u16::try_from(segment.len()) else {
            return;
        };
        let mut frame = vec![0u8; HEADER + segment.len()];
        frame[0] = 0x60;
        frame[4..6].copy_from_slice(&length.to_be_bytes());
        frame[6] = crate::esp::TCP;
        frame[7] = 64;
        frame[8..24].copy_from_slice(&peer.octets());
        frame[24..40].copy_from_slice(&local.octets());
        frame[HEADER..].copy_from_slice(segment);
        let _ = tunnel.send(&frame);
    }

    /// Deliver only complete messages. Keep them if the peer closed in the
    /// same poll after the final response. A dead stream has no write retry.
    /// The result is what never left, and only if there was no connection.
    pub fn poll(
        now: u64,
        stream: &mut Option<Self>,
        route: Route,
        buffer: &mut [u8],
        mut send: impl FnMut(&[u8]),
        replies: &mut Vec<String>,
        progress: &mut Vec<StreamProgress>,
    ) -> Vec<Sensitive> {
        let Some(client) = stream else {
            return Vec::new();
        };
        if client.queue.front().is_some_and(|w| now >= w.until) {
            progress.push(StreamProgress::Expired);
            return Self::unsent(stream);
        }
        if let Err(e) = client.pump(now, route, buffer, &mut send, replies, progress) {
            progress.push(
                if e.kind() == ErrorKind::UnexpectedEof
                    && client.records.is_empty()
                    && client.queue.is_empty()
                {
                    StreamProgress::Closed
                } else {
                    StreamProgress::Failed
                },
            );
            return Self::unsent(stream);
        }
        Vec::new()
    }

    /// Close it. Nothing is written before the first look at a connection,
    /// so without one every message is still whole and here alone.
    fn unsent(stream: &mut Option<Self>) -> Vec<Sensitive> {
        stream
            .take()
            .filter(|client| !client.connected)
            .map(|client| client.queue.into_iter().map(|w| w.bytes).collect())
            .unwrap_or_default()
    }

    fn pump(
        &mut self,
        now: u64,
        route: Route,
        buffer: &mut [u8],
        send: &mut dyn FnMut(&[u8]),
        replies: &mut Vec<String>,
        progress: &mut Vec<StreamProgress>,
    ) -> io::Result<()> {
        if let State::Opening(helper) = &mut self.state {
            let Some(result) = helper.poll() else {
                return Ok(());
            };
            self.state = State::Open(result?);
        }
        let State::Open(tunnel) = &mut self.state else {
            return Ok(());
        };
        let mut eof = false;
        if let Some(socket) = tunnel.client()? {
            if !self.connected {
                progress.push(StreamProgress::Connected);
                self.connected = true;
                for write in &mut self.queue {
                    write.until = now.saturating_add(CONNECT_NS);
                }
            }
            for _ in 0..BATCH {
                let Some(write) = self.queue.front_mut() else {
                    break;
                };
                match socket.write(&write.bytes[write.offset..]) {
                    Ok(0) => return Err(ErrorKind::WriteZero.into()),
                    Ok(n) => write.offset += n,
                    Err(e) if blocked(&e) => break,
                    Err(e) => return Err(e),
                }
                if write.offset == write.bytes.len() {
                    self.queue.pop_front();
                    progress.push(StreamProgress::Written);
                }
            }
            for _ in 0..BATCH {
                match socket.read(buffer) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(n) => {
                        let messages = self
                            .records
                            .feed(&buffer[..n])
                            .map_err(|_| ErrorKind::InvalidData)?;
                        if messages.len() + replies.len() > MAX_RECORDS {
                            return Err(ErrorKind::InvalidData.into());
                        }
                        replies.extend(messages);
                    }
                    Err(e) if blocked(&e) => break,
                    Err(e) => return Err(e),
                }
            }
        }
        for _ in 0..BATCH {
            let Some(n) = tunnel.recv(buffer)? else { break };
            if let Some(segment) = route.segment(&buffer[..n]) {
                send(segment);
            }
        }
        if eof {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }
}

impl Route {
    fn segment<'a>(&self, packet: &'a [u8]) -> Option<&'a [u8]> {
        let segment = packet.get(HEADER..)?;
        (packet[0] >> 4 == 6
            && packet[6] == crate::esp::TCP
            && usize::from(u16::from_be_bytes([packet[4], packet[5]])) == segment.len()
            && packet[8..24] == self.local.octets()
            && packet[24..40] == self.peer.octets()
            && crate::agent::segment_matches(segment, self.ports))
        .then_some(segment)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_bound_client_to_proxy_tuple_leaves_the_tunnel() {
        let route = Route {
            local: "2001:db8:1::1".parse().unwrap(),
            peer: "2001:db8:2::1".parse().unwrap(),
            ports: (5061, 5080),
        };
        let mut frame = [0; HEADER + 20];
        frame[0] = 0x60;
        frame[5] = 20;
        frame[6] = crate::esp::TCP;
        frame[8..24].copy_from_slice(&route.local.octets());
        frame[24..40].copy_from_slice(&route.peer.octets());
        frame[40..42].copy_from_slice(&route.ports.0.to_be_bytes());
        frame[42..44].copy_from_slice(&route.ports.1.to_be_bytes());
        frame[52] = 0x50;
        assert_eq!(route.segment(&frame), Some(&frame[40..]));
        for n in 0..frame.len() {
            assert!(route.segment(&frame[..n]).is_none());
        }
        for n in [0, 4, 5, 6, 8, 23, 24, 39, 40, 41, 42, 43, 52] {
            let mut other = frame;
            other[n] ^= 0x10;
            assert!(route.segment(&other).is_none());
        }
    }

    #[test]
    fn an_opening_client_is_bounded_and_gives_all_pending_data_back_at_expiry() {
        struct Pending;
        impl Opening for Pending {
            fn poll(&mut self) -> Option<io::Result<Box<dyn Tunnel>>> {
                None
            }
        }
        let mut client = None;
        let mut openings = 0;
        for i in 0..=MAX_PENDING {
            let state = Outbound::enqueue(&mut client, i as u64, None, b"synthetic", || {
                openings += 1;
                Ok(Box::new(Pending))
            });
            assert_eq!(
                state,
                match i {
                    0 => StreamProgress::Opening,
                    MAX_PENDING => StreamProgress::Full,
                    _ => StreamProgress::Queued,
                }
            );
        }
        assert_eq!(openings, 1);
        assert_eq!(
            client.as_ref().unwrap().wake(CONNECT_NS - 1),
            Some(CONNECT_NS)
        );
        let mut events = Vec::new();
        let mut messages = Vec::new();
        let unsent = Outbound::poll(
            CONNECT_NS,
            &mut client,
            Route {
                local: "2001:db8::1".parse().unwrap(),
                peer: "2001:db8::2".parse().unwrap(),
                ports: (5061, 5080),
            },
            &mut [0; 1280],
            |_| panic!("late send"),
            &mut messages,
            &mut events,
        );
        assert_eq!(events, [StreamProgress::Expired]);
        assert!(messages.is_empty());
        assert!(client.is_none());
        assert_eq!(unsent.len(), MAX_PENDING);
        assert!(unsent.iter().all(|m| **m == *b"synthetic"));
    }

    /// A connection which was open may have carried any part of what waits,
    /// and the network may act on it. Nothing of it may leave another way.
    #[test]
    fn a_connection_that_breaks_after_it_opened_gives_nothing_back() {
        use std::{io::Write as _, os::unix::net::UnixStream};
        struct Open(UnixStream);
        impl Tunnel for Open {
            fn fds(&self) -> [RawFd; 2] {
                [0; 2]
            }
            fn recv(&mut self, _: &mut [u8]) -> io::Result<Option<usize>> {
                Ok(None)
            }
            fn send(&mut self, _: &[u8]) -> io::Result<()> {
                Ok(())
            }
            fn accept(
                &mut self,
            ) -> io::Result<Option<(Box<dyn crate::stream::Stream>, std::net::SocketAddrV6)>>
            {
                Ok(None)
            }
            fn client(&mut self) -> io::Result<Option<&mut dyn crate::stream::Stream>> {
                Ok(Some(&mut self.0))
            }
        }
        struct Now(Option<Open>);
        impl Opening for Now {
            fn poll(&mut self) -> Option<io::Result<Box<dyn Tunnel>>> {
                self.0.take().map(|t| Ok(Box::new(t) as Box<dyn Tunnel>))
            }
        }
        for expires in [false, true] {
            let (mut near, far) = UnixStream::pair().unwrap();
            near.set_nonblocking(true).unwrap();
            // The first message fits in part or not at all, the second waits.
            while near.write(&[0; 4096]).is_ok() {}
            let mut open = Some(Open(near));
            let mut client = None;
            for message in [&[b'a'; 9000][..], b"second"] {
                Outbound::enqueue(&mut client, 0, Some(OPEN_NS), message, || {
                    Ok(Box::new(Now(open.take())))
                });
            }
            let mut events = Vec::new();
            let mut poll = |now, client: &mut Option<Outbound>| {
                let route = Route {
                    local: "2001:db8::1".parse().unwrap(),
                    peer: "2001:db8::2".parse().unwrap(),
                    ports: (5061, 5080),
                };
                let mut replies = Vec::new();
                Outbound::poll(
                    now,
                    client,
                    route,
                    &mut [0; 1280],
                    |_| (),
                    &mut replies,
                    &mut events,
                )
            };
            assert!(poll(1, &mut client).is_empty());
            assert_eq!(client.as_ref().unwrap().queue.len(), 2);
            let left = if expires {
                poll(1 + CONNECT_NS, &mut client)
            } else {
                drop(far);
                poll(2, &mut client)
            };
            assert!(client.is_none() && left.is_empty());
            let end = if expires {
                StreamProgress::Expired
            } else {
                StreamProgress::Failed
            };
            assert_eq!(events, [StreamProgress::Connected, end]);
        }
    }
}
