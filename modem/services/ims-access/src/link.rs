// SPDX-License-Identifier: GPL-2.0-or-later
//! One path between the scheduler and the P-CSCF. The scheduler reads and
//! writes plain SIP datagrams on its end of a private socket pair. This
//! module owns the other end and the bounded queues between both sides.
use crate::{
    agreement::{Client, Server},
    carriage::Carriage,
    digest::Version,
    esp::Esp,
    outbound::Outbound,
    secret::Sensitive,
    sip,
    stream::Inbound,
    Socket,
};
use std::{
    collections::VecDeque,
    io::ErrorKind,
    net::Ipv6Addr,
    os::{
        fd::{AsRawFd, OwnedFd, RawFd},
        unix::net::UnixDatagram,
    },
};

/// The reader behind the scheduler refuses anything longer, and an invalid
/// datagram there ends the whole service. Filter it here instead.
const MAX_PACKET: usize = 2 * sip::MAX_HEADER;
const QUEUE: usize = 64;

/// The associations of one accepted or tentative registration path.
pub(crate) struct Association {
    pub(crate) client: Client,
    pub(crate) server: Server,
    /// The complete Security-Server list, returned as Security-Verify, or
    /// UNSECURED.
    pub(crate) verify: String,
    /// None: the operator does without associations, SIP is plain.
    pub(crate) esp: Option<Esp>,
    pub(crate) realm: String,
    pub(crate) nonce: String,
    pub(crate) password: Sensitive,
    pub(crate) version: Version,
    pub(crate) count: u32,
    pub(crate) inbound: Inbound,
    pub(crate) outbound: Option<Outbound>,
    /// The operator never opened a connection of this registration.
    pub(crate) deaf: Deaf,
}

/// What a connection that never opened has already cost.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Deaf {
    #[default]
    No,
    /// An operator with TCP alone: asked for a second connection.
    Again,
    /// Its long requests go as datagrams until the next registration.
    Datagrams,
}

pub(crate) enum Way {
    /// Unprotected, for REGISTER only. One socket can own port 5060, so it
    /// is opened with the first request and closed with the challenge. An
    /// operator with TCP alone has a connection instead.
    Offer(Option<Box<dyn Socket>>, Option<Outbound>),
    Protected(Box<Association>),
}

pub(crate) struct Link {
    pub(crate) id: u64,
    pub(crate) peer: Ipv6Addr,
    pub(crate) way: Way,
    pub(crate) until_ns: Option<u64>,
    local: UnixDatagram,
    remote: Option<OwnedFd>,
    incoming: VecDeque<Vec<u8>>,
    pub(crate) outgoing: VecDeque<Sensitive>,
    /// Via of the last INVITE, with the access value it was sent with.
    pub(crate) invite: Option<(String, Option<String>)>,
    pub(crate) gone: bool,
    pub(crate) carriage: Carriage,
}

impl Link {
    pub(crate) fn new(id: u64, peer: Ipv6Addr, way: Way) -> std::io::Result<Self> {
        let (local, remote) = UnixDatagram::pair()?;
        local.set_nonblocking(true)?;
        Ok(Self {
            id,
            peer,
            way,
            until_ns: None,
            local,
            remote: Some(remote.into()),
            incoming: VecDeque::new(),
            outgoing: VecDeque::new(),
            invite: None,
            gone: false,
            carriage: Carriage::default(),
        })
    }

    /// The scheduler's end, exactly once.
    pub(crate) fn take_remote(&mut self) -> Option<OwnedFd> {
        self.remote.take()
    }

    pub(crate) fn fd(&self) -> RawFd {
        self.local.as_raw_fd()
    }

    /// Text for the scheduler. Keep-alives and broken datagrams stop here.
    pub(crate) fn deliver(&mut self, text: &str) {
        if text.len() <= MAX_PACKET
            && text.contains("\r\n\r\n")
            && !text.contains('\0')
            && self.incoming.len() < QUEUE
        {
            self.incoming.push_back(text.as_bytes().to_vec());
        }
    }

    /// Move whatever the socket pair takes now. A full peer is not an error,
    /// its reader consumes one datagram per turn.
    pub(crate) fn flush(&mut self) {
        while let Some(packet) = self.incoming.front() {
            match self.local.send(packet) {
                Ok(_) => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                    return
                }
                // The scheduler retired this path and closed its end.
                Err(_) => {
                    self.gone = true;
                    self.incoming.clear();
                    return;
                }
            }
            self.incoming.pop_front();
        }
    }

    pub(crate) fn blocked(&self) -> bool {
        !self.incoming.is_empty()
    }

    /// Everything the scheduler has written. Reading it at once keeps the
    /// descriptor quiet while a request waits for its access value.
    pub(crate) fn collect(&mut self, buffer: &mut [u8]) {
        while self.outgoing.len() < QUEUE {
            match self.local.recv(buffer) {
                Ok(n) if n > 0 => self
                    .outgoing
                    .push_back(Sensitive::new(buffer[..n].to_vec())),
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    }

    pub(crate) fn owns(&self, packet: &[u8]) -> bool {
        matches!(&self.way, Way::Protected(a) if a.esp.as_ref().is_some_and(|e| e.owns(packet)))
    }

    pub(crate) fn association(&mut self) -> Option<&mut Association> {
        match &mut self.way {
            Way::Protected(a) => Some(a),
            Way::Offer(..) => None,
        }
    }
}
