// SPDX-License-Identifier: GPL-2.0-or-later
//! The only system calls of this crate. All sockets belong to the IMS
//! interface of one SIM, so no packet can leave through another bearer.
use crate::{
    stream::{Opening, Stream, Tunnel},
    Entropy, Error, Net, Socket,
};
use a22x_ims_core::address::{ipv4, same_version, usable};
use a22x_ims_worker::{session::interface, Slot};
use std::{
    fs::File,
    io::{self, ErrorKind, Read, Write},
    mem::{size_of, size_of_val, zeroed},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6, TcpListener, TcpStream, UdpSocket},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::fs::OpenOptionsExt,
    },
    sync::mpsc::{sync_channel, Receiver, TryRecvError},
    time::{Duration, Instant},
};

use crate::agreement::SIP;
const ESP: libc::c_int = 50;
/// Room for ESP, IPv6 and TCP headers inside the bearer's 1280 bytes.
const MSS: libc::c_int = 1120;
const MTU: u32 = 1280;
/// The IPv6 header in front of every segment on both sides of a Tunnel.
const FRAME: usize = 40;

fn last() -> io::Error {
    io::Error::last_os_error()
}

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(last())
    } else {
        Ok(result)
    }
}

fn open(domain: libc::c_int, kind: libc::c_int, protocol: libc::c_int) -> io::Result<OwnedFd> {
    let flags = libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
    // SAFETY: a plain call. The returned descriptor is new and only ours.
    unsafe {
        let fd = check(libc::socket(domain, kind | flags, protocol))?;
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

fn option<T>(
    fd: &OwnedFd,
    level: libc::c_int,
    name: libc::c_int,
    value: &T,
    size: usize,
) -> io::Result<()> {
    assert!(size <= size_of_val(value));
    // SAFETY: value is live for the call and has at least size bytes.
    check(unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            level,
            name,
            (value as *const T).cast(),
            size as libc::socklen_t,
        )
    })
    .map(drop)
}

/// The socket family of an address, see a22x_ims_core::address.
fn family(ip: Ipv6Addr) -> libc::c_int {
    if ipv4(ip).is_some() {
        libc::AF_INET
    } else {
        libc::AF_INET6
    }
}

fn target(ip: Ipv6Addr, port: u16) -> SocketAddr {
    match ipv4(ip) {
        Some(v4) => SocketAddr::from((v4, port)),
        None => SocketAddr::from((ip, port)),
    }
}

/// The far end of a socket, in the one address type.
fn origin(from: SocketAddr) -> SocketAddrV6 {
    match from {
        SocketAddr::V4(v4) => SocketAddrV6::new(v4.ip().to_ipv6_mapped(), v4.port(), 0, 0),
        SocketAddr::V6(v6) => v6,
    }
}

type Attach =
    unsafe extern "C" fn(libc::c_int, *const libc::sockaddr, libc::socklen_t) -> libc::c_int;

fn attach(call: Attach, fd: &OwnedFd, ip: Ipv6Addr, port: u16) -> io::Result<()> {
    let result = if let Some(v4) = ipv4(ip) {
        // SAFETY: an all-zero sockaddr_in is a valid value.
        let mut target: libc::sockaddr_in = unsafe { zeroed() };
        target.sin_family = libc::AF_INET as libc::sa_family_t;
        target.sin_port = port.to_be();
        target.sin_addr.s_addr = u32::from_ne_bytes(v4.octets());
        // SAFETY: bind and connect only read the complete address given here.
        unsafe {
            call(
                fd.as_raw_fd(),
                (&target as *const libc::sockaddr_in).cast(),
                size_of::<libc::sockaddr_in>() as libc::socklen_t,
            )
        }
    } else {
        // SAFETY: an all-zero sockaddr_in6 is a valid value.
        let mut target: libc::sockaddr_in6 = unsafe { zeroed() };
        target.sin6_family = libc::AF_INET6 as libc::sa_family_t;
        target.sin6_port = port.to_be();
        target.sin6_addr.s6_addr = ip.octets();
        // SAFETY: as above.
        unsafe {
            call(
                fd.as_raw_fd(),
                (&target as *const libc::sockaddr_in6).cast(),
                size_of::<libc::sockaddr_in6>() as libc::socklen_t,
            )
        }
    };
    check(result).map(drop)
}

/// std's socket type only supplies recv and send. It is also used for the
/// raw ESP socket, which is connected and so has the same two operations.
struct Datagram {
    socket: UdpSocket,
    /// A raw IPv4 socket, unlike an IPv6 one, also returns the IP header.
    headed: bool,
}

impl Datagram {
    fn open(
        device: &str,
        (kind, protocol): (libc::c_int, libc::c_int),
        (local, peer): (Ipv6Addr, Ipv6Addr),
        port: u16,
    ) -> io::Result<Box<dyn Socket>> {
        let fd = open(family(local), kind, protocol)?;
        on_device(&fd, device)?;
        attach(libc::bind, &fd, local, port)?;
        attach(libc::connect, &fd, peer, port)?;
        Ok(Box::new(Self {
            socket: fd.into(),
            headed: kind == libc::SOCK_RAW && ipv4(local).is_some(),
        }))
    }
}

fn only_v6(fd: &OwnedFd, local: Ipv6Addr) -> io::Result<()> {
    if ipv4(local).is_some() {
        return Ok(());
    }
    let on: libc::c_int = 1;
    option(
        fd,
        libc::IPPROTO_IPV6,
        libc::IPV6_V6ONLY,
        &on,
        size_of_val(&on),
    )
}

/// Keep a socket on the interface of this SIM.
fn on_device(fd: &OwnedFd, device: &str) -> io::Result<()> {
    let mut name = [0u8; libc::IFNAMSIZ];
    name[..device.len()].copy_from_slice(device.as_bytes());
    option(
        fd,
        libc::SOL_SOCKET,
        libc::SO_BINDTODEVICE,
        &name,
        device.len() + 1,
    )
}

/// SIP without associations. The proxy may send from another port than the
/// one it listens on, so the address is checked here and not by connect().
struct Plain {
    socket: UdpSocket,
    peer: Ipv6Addr,
}

impl Socket for Plain {
    fn fd(&self) -> RawFd {
        self.socket.as_raw_fd()
    }
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        loop {
            match self.socket.recv_from(buffer) {
                Ok((n, from)) if *origin(from).ip() == self.peer => return Ok(Some(n)),
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(None),
                Err(e) => return Err(e),
            }
        }
    }
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.socket.send_to(bytes, target(self.peer, SIP)).map(drop)
    }
}

/// The TCP counterpart, on the interface itself: there is no packet to seal.
struct Direct(Endpoint);

impl Tunnel for Direct {
    fn fds(&self) -> [RawFd; 2] {
        [self.0.fd(); 2]
    }
    fn client(&mut self) -> io::Result<Option<&mut dyn Stream>> {
        self.0.client()
    }
    fn recv(&mut self, _: &mut [u8]) -> io::Result<Option<usize>> {
        Ok(None)
    }
    fn send(&mut self, _: &[u8]) -> io::Result<()> {
        Ok(())
    }
    fn accept(&mut self) -> io::Result<Option<(Box<dyn Stream>, SocketAddrV6)>> {
        self.0.accept()
    }
}

struct Ready(Option<Direct>);

impl Opening for Ready {
    fn poll(&mut self) -> Option<io::Result<Box<dyn Tunnel>>> {
        Some(
            self.0
                .take()
                .map(|d| Box::new(d) as Box<dyn Tunnel>)
                .ok_or(ErrorKind::NotConnected.into()),
        )
    }
}

fn direct(
    device: &str,
    local: Ipv6Addr,
    port: u16,
    peer: Option<Ipv6Addr>,
) -> io::Result<Box<dyn Opening>> {
    let fd = open(family(local), libc::SOCK_STREAM, 0)?;
    on_device(&fd, device)?;
    only_v6(&fd, local)?;
    for (level, name) in [
        (libc::SOL_SOCKET, libc::SO_REUSEADDR),
        (libc::IPPROTO_TCP, libc::TCP_NODELAY),
    ] {
        option(&fd, level, name, &1, size_of::<libc::c_int>())?;
    }
    attach(libc::bind, &fd, local, port)?;
    let socket = match peer {
        Some(peer) => {
            if let Err(e) = attach(libc::connect, &fd, peer, SIP) {
                if e.raw_os_error() != Some(libc::EINPROGRESS) {
                    return Err(e);
                }
            }
            Endpoint::Dial(fd.into())
        }
        None => {
            // SAFETY: a plain call on our own bound socket.
            check(unsafe { libc::listen(fd.as_raw_fd(), 1) })?;
            Endpoint::Listen(fd.into())
        }
    };
    Ok(Box::new(Ready(Some(Direct(socket)))))
}

impl Socket for Datagram {
    fn fd(&self) -> RawFd {
        self.socket.as_raw_fd()
    }
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        match self.socket.recv(buffer) {
            Ok(n) if self.headed => {
                let size = usize::from(buffer[0] & 15) * 4;
                // The kernel has checked it. An odd one is an empty packet.
                if !(20..=n).contains(&size) {
                    return Ok(Some(0));
                }
                buffer.copy_within(size..n, 0);
                Ok(Some(n - size))
            }
            Ok(n) => Ok(Some(n)),
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.socket.send(bytes).map(drop)
    }
}

/// The network of one SIM.
pub struct Linux {
    device: String,
}

impl Linux {
    pub fn new(slot: Slot) -> Self {
        Self::on(interface(slot))
    }

    /// Another interface is only useful for a test in its own namespace.
    pub fn on(device: &str) -> Self {
        assert!((1..libc::IFNAMSIZ).contains(&device.len()));
        Self {
            device: device.into(),
        }
    }
}

/// The two UDP sockets of an SWu path. Both are bound to one interface by
/// its index, so a path never moves to another uplink or a mobile bearer.
#[cfg(feature = "swu")]
pub struct Uplink([UdpSocket; 2]);

#[cfg(feature = "swu")]
impl Uplink {
    pub fn open(index: std::num::NonZeroU32, gateway: std::net::IpAddr) -> io::Result<Self> {
        Self::to(index, gateway, [500, 4500])
    }

    /// Other ports are only useful for a test on the loopback interface.
    pub fn to(
        index: std::num::NonZeroU32,
        gateway: std::net::IpAddr,
        ports: [u16; 2],
    ) -> io::Result<Self> {
        let family = if gateway.is_ipv4() {
            libc::AF_INET
        } else {
            libc::AF_INET6
        };
        // Bind to the interface before the socket has any address.
        let connect = |port| {
            let fd = open(family, libc::SOCK_DGRAM, 0)?;
            option(
                &fd,
                libc::SOL_SOCKET,
                libc::SO_BINDTOIFINDEX,
                &index.get(),
                size_of::<u32>(),
            )?;
            let socket = UdpSocket::from(fd);
            socket.connect((gateway, port))?;
            Ok::<_, io::Error>(socket)
        };
        Ok(Self([connect(ports[0])?, connect(ports[1])?]))
    }
}

#[cfg(feature = "swu")]
impl crate::swu::Outer for Uplink {
    fn fds(&self) -> [RawFd; 2] {
        self.0.each_ref().map(AsRawFd::as_raw_fd)
    }
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<Option<(bool, usize)>> {
        for (floated, socket) in [(true, &self.0[1]), (false, &self.0[0])] {
            match socket.recv(buffer) {
                Ok(size) => return Ok(Some((floated, size))),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }
    fn send(&mut self, floated: bool, bytes: &[u8]) -> io::Result<()> {
        self.0[usize::from(floated)].send(bytes).map(drop)
    }
    fn ends(&self) -> Option<(std::net::SocketAddr, std::net::SocketAddr)> {
        let socket = &self.0[1];
        socket.local_addr().ok().zip(socket.peer_addr().ok())
    }
}

impl Net for Linux {
    fn offer(&mut self, local: Ipv6Addr, peer: Ipv6Addr) -> io::Result<Box<dyn Socket>> {
        Datagram::open(&self.device, (libc::SOCK_DGRAM, 0), (local, peer), SIP)
    }
    fn esp(&mut self, local: Ipv6Addr, peer: Ipv6Addr) -> io::Result<Box<dyn Socket>> {
        Datagram::open(&self.device, (libc::SOCK_RAW, ESP), (local, peer), 0)
    }
    fn stream(
        &mut self,
        local: Ipv6Addr,
        peer: Ipv6Addr,
        port: u16,
    ) -> io::Result<Box<dyn Opening>> {
        helper(move || private(local, peer, port))
    }

    fn connect(
        &mut self,
        local: Ipv6Addr,
        peer: Ipv6Addr,
        (client, server): (u16, u16),
    ) -> io::Result<Box<dyn Opening>> {
        helper(move || endpoint(local, peer, client, Some(server)))
    }

    fn plain(&mut self, local: Ipv6Addr, peer: Ipv6Addr, port: u16) -> io::Result<Box<dyn Socket>> {
        let fd = open(family(local), libc::SOCK_DGRAM, 0)?;
        on_device(&fd, &self.device)?;
        attach(libc::bind, &fd, local, port)?;
        Ok(Box::new(Plain {
            socket: fd.into(),
            peer,
        }))
    }

    fn plain_stream(
        &mut self,
        local: Ipv6Addr,
        _peer: Ipv6Addr,
        port: u16,
    ) -> io::Result<Box<dyn Opening>> {
        direct(&self.device, local, port, None)
    }

    fn plain_connect(&mut self, local: Ipv6Addr, peer: Ipv6Addr) -> io::Result<Box<dyn Opening>> {
        direct(&self.device, local, 0, Some(peer))
    }
}

fn helper(
    open_endpoint: impl FnOnce() -> io::Result<Private> + Send + 'static,
) -> io::Result<Box<dyn Opening>> {
    let (done, result) = sync_channel(1);
    // unshare() moves only the calling thread. It ends with the setup,
    // its two descriptors keep the namespace alive.
    std::thread::Builder::new()
        .name("a22x-ims-link".into())
        .stack_size(128 << 10)
        .spawn(move || {
            let _ = done.send(open_endpoint());
        })?;
    Ok(Box::new(Helper {
        result,
        limit: Instant::now() + Duration::from_secs(3),
    }))
}

struct Helper {
    result: Receiver<io::Result<Private>>,
    limit: Instant,
}

impl Opening for Helper {
    fn poll(&mut self) -> Option<io::Result<Box<dyn Tunnel>>> {
        match self.result.try_recv() {
            Ok(result) => Some(result.map(|p| Box::new(p) as Box<dyn Tunnel>)),
            Err(TryRecvError::Empty) if Instant::now() < self.limit => None,
            Err(_) => Some(Err(ErrorKind::TimedOut.into())),
        }
    }
}

/// Both users of this TUN frame a segment as in an IPv6 packet, with mapped
/// addresses for IPv4. The checksum of TCP is the same for both forms, only
/// the header has to become a real one here.
fn frame_to_v4(frame: &[u8]) -> Option<Vec<u8>> {
    let (head, segment) = frame.split_first_chunk::<FRAME>()?;
    let ip = |at: usize| {
        ipv4(Ipv6Addr::from(
            <[u8; 16]>::try_from(&head[at..at + 16]).ok()?,
        ))
    };
    let (from, to) = (ip(8)?, ip(24)?);
    let length = u16::try_from(20 + segment.len()).ok()?;
    let mut out = Vec::with_capacity(usize::from(length));
    out.extend_from_slice(&[0x45, 0]);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(&[0, 0, 0x40, 0, head[7], head[6], 0, 0]);
    out.extend_from_slice(&from.octets());
    out.extend_from_slice(&to.octets());
    let sum = crate::esp::checksum(&[&out]);
    out[10..12].copy_from_slice(&sum.to_be_bytes());
    out.extend_from_slice(segment);
    Some(out)
}

/// The reverse, in place. None for anything but one complete packet.
fn v4_to_frame(buffer: &mut [u8], n: usize) -> Option<usize> {
    let size = usize::from(buffer[0] & 15) * 4;
    let length = usize::from(u16::from_be_bytes([buffer[2], buffer[3]]));
    let fragment = u16::from_be_bytes([buffer[6], buffer[7]]) & 0x3fff;
    if size < 20 || n != length || length < size || fragment != 0 {
        return None;
    }
    let body = length - size;
    if FRAME + body > buffer.len() {
        return None;
    }
    let ip = |at: usize| {
        let octets = <[u8; 4]>::try_from(&buffer[at..at + 4]).ok()?;
        Some(Ipv4Addr::from(octets).to_ipv6_mapped().octets())
    };
    let (from, to) = (ip(12)?, ip(16)?);
    let (ttl, protocol) = (buffer[8], buffer[9]);
    buffer.copy_within(size..length, FRAME);
    buffer[..4].copy_from_slice(&[0x60, 0, 0, 0]);
    buffer[4..6].copy_from_slice(&u16::try_from(body).ok()?.to_be_bytes());
    buffer[6..8].copy_from_slice(&[protocol, ttl]);
    buffer[8..24].copy_from_slice(&from);
    buffer[24..40].copy_from_slice(&to);
    Some(FRAME + body)
}

struct Private {
    tun: File,
    socket: Endpoint,
}

enum Endpoint {
    Listen(TcpListener),
    Dial(TcpStream),
}

impl Endpoint {
    fn fd(&self) -> RawFd {
        match self {
            Self::Listen(s) => s.as_raw_fd(),
            Self::Dial(s) => s.as_raw_fd(),
        }
    }
    fn client(&mut self) -> io::Result<Option<&mut dyn Stream>> {
        let Self::Dial(socket) = self else {
            return Err(ErrorKind::Unsupported.into());
        };
        if let Some(error) = socket.take_error()? {
            return Err(error);
        }
        match socket.peer_addr() {
            Ok(_) => Ok(Some(socket)),
            Err(e) if e.kind() == ErrorKind::NotConnected => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn accept(&mut self) -> io::Result<Option<(Box<dyn Stream>, SocketAddrV6)>> {
        let Self::Listen(listener) = self else {
            return Err(ErrorKind::Unsupported.into());
        };
        match listener.accept() {
            Ok((stream, from)) => {
                stream.set_nonblocking(true)?;
                Ok(Some((Box::new(stream), origin(from))))
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl Tunnel for Private {
    fn fds(&self) -> [RawFd; 2] {
        [self.tun.as_raw_fd(), self.socket.fd()]
    }
    fn client(&mut self) -> io::Result<Option<&mut dyn Stream>> {
        self.socket.client()
    }
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        match self.tun.read(buffer) {
            Ok(0) => Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) if buffer[0] >> 4 == 4 => Ok(Some(v4_to_frame(buffer, n).unwrap_or(0))),
            Ok(n) => Ok(Some(n)),
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn send(&mut self, packet: &[u8]) -> io::Result<()> {
        let v4 = frame_to_v4(packet);
        let packet = v4.as_deref().unwrap_or(packet);
        if self.tun.write(packet)? != packet.len() {
            return Err(ErrorKind::WriteZero.into());
        }
        Ok(())
    }
    fn accept(&mut self) -> io::Result<Option<(Box<dyn Stream>, SocketAddrV6)>> {
        self.socket.accept()
    }
}

fn attribute(out: &mut Vec<u8>, kind: u16, bytes: &[u8]) {
    out.extend_from_slice(&((bytes.len() + 4) as u16).to_ne_bytes());
    out.extend_from_slice(&kind.to_ne_bytes());
    out.extend_from_slice(bytes);
    out.resize(out.len().next_multiple_of(4), 0);
}

/// One acknowledged rtnetlink request in the namespace of this thread.
fn change(kind: u16, flags: libc::c_int, body: &[u8]) -> io::Result<()> {
    const HEADER: usize = 16;
    let fd = open(libc::AF_NETLINK, libc::SOCK_RAW, libc::NETLINK_ROUTE)?;
    let limit = libc::timeval {
        tv_sec: 1,
        tv_usec: 0,
    };
    option(
        &fd,
        libc::SOL_SOCKET,
        libc::SO_RCVTIMEO,
        &limit,
        size_of_val(&limit),
    )?;
    let mut message = Vec::with_capacity(HEADER + body.len());
    message.extend_from_slice(&((HEADER + body.len()) as u32).to_ne_bytes());
    message.extend_from_slice(&kind.to_ne_bytes());
    let flags = (flags | libc::NLM_F_REQUEST | libc::NLM_F_ACK) as u16;
    message.extend_from_slice(&flags.to_ne_bytes());
    message.extend_from_slice(&1u32.to_ne_bytes());
    message.extend_from_slice(&0u32.to_ne_bytes());
    message.extend_from_slice(body);
    let mut reply = [0u8; 4096];
    // SAFETY: both buffers are live and have the given lengths. An unbound
    // netlink socket sends to the kernel and receives only its answer. The
    // kernel answers before send returns, so a nonblocking read is enough.
    let n = unsafe {
        let sent = libc::send(
            fd.as_raw_fd(),
            message.as_ptr().cast(),
            message.len(),
            libc::MSG_NOSIGNAL,
        );
        if sent != message.len() as isize {
            return Err(last());
        }
        libc::recv(fd.as_raw_fd(), reply.as_mut_ptr().cast(), reply.len(), 0)
    };
    if n < 0 {
        return Err(last());
    }
    let word = |at: usize| i32::from_ne_bytes(reply[at..at + 4].try_into().unwrap_or_default());
    let error = libc::NLMSG_ERROR as u16;
    if (n as usize) < HEADER + 4 || reply[4..6] != error.to_ne_bytes() {
        return Err(ErrorKind::InvalidData.into());
    }
    match word(HEADER) {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(-code)),
    }
}

const CREATE: libc::c_int = libc::NLM_F_CREATE | libc::NLM_F_EXCL;

fn enable(index: u32) -> io::Result<()> {
    let up = (libc::IFF_UP as u32).to_ne_bytes();
    let mut link = vec![0; 4];
    link.extend_from_slice(&index.to_ne_bytes());
    link.extend_from_slice(&up);
    link.extend_from_slice(&up);
    attribute(&mut link, libc::IFLA_MTU, &MTU.to_ne_bytes());
    change(libc::RTM_NEWLINK, 0, &link)
}

/// The bytes of an address in netlink, and the length of a host prefix.
fn binary(ip: Ipv6Addr) -> (Vec<u8>, u8) {
    match ipv4(ip) {
        Some(v4) => (v4.octets().to_vec(), 32),
        None => (ip.octets().to_vec(), 128),
    }
}

fn own(index: u32, local: Ipv6Addr) -> io::Result<()> {
    let (octets, bits) = binary(local);
    let mut own = vec![
        family(local) as u8,
        bits,
        libc::IFA_F_NODAD as u8,
        libc::RT_SCOPE_UNIVERSE,
    ];
    own.extend_from_slice(&index.to_ne_bytes());
    attribute(&mut own, libc::IFA_LOCAL, &octets);
    attribute(&mut own, libc::IFA_ADDRESS, &octets);
    change(libc::RTM_NEWADDR, CREATE, &own)
}

/// ip route add PEER dev INDEX src LOCAL advmss 1120
fn route(index: u32, local: Ipv6Addr, peer: Ipv6Addr) -> io::Result<()> {
    const ADVMSS: u16 = 8;
    let (to, bits) = binary(peer);
    let mut route = vec![
        family(peer) as u8,
        bits,
        0,
        0,
        libc::RT_TABLE_MAIN,
        libc::RTPROT_BOOT,
        libc::RT_SCOPE_UNIVERSE,
        libc::RTN_UNICAST,
        0,
        0,
        0,
        0,
    ];
    attribute(&mut route, libc::RTA_DST, &to);
    attribute(&mut route, libc::RTA_OIF, &index.to_ne_bytes());
    attribute(&mut route, libc::RTA_PREFSRC, &binary(local).0);
    let mut metrics = Vec::new();
    attribute(&mut metrics, ADVMSS, &MSS.to_ne_bytes());
    attribute(&mut route, libc::RTA_METRICS, &metrics);
    change(libc::RTM_NEWROUTE, CREATE, &route)
}

fn unicast(ip: Ipv6Addr) -> bool {
    usable(ip) && !ip.is_unicast_link_local()
}

/// Move this thread into a fresh network namespace, which has nothing but
/// lo, one nonpersistent TUN and one host route.
fn isolated(local: Ipv6Addr, peer: Ipv6Addr) -> io::Result<File> {
    let here = || std::fs::read_link("/proc/thread-self/ns/net");
    let before = here()?;
    // SAFETY: CLONE_NEWNET affects the network namespace of this thread only.
    check(unsafe { libc::unshare(libc::CLONE_NEWNET) })?;
    if here()? == before {
        return Err(ErrorKind::Unsupported.into());
    }
    let tun = File::options()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open("/dev/net/tun")?;
    // SAFETY: an all-zero ifreq is valid, TUNSETIFF reads and writes exactly
    // one, and the name below is NUL-terminated.
    let index = unsafe {
        let mut request: libc::ifreq = zeroed();
        for (to, from) in request.ifr_name.iter_mut().zip(b"imslink") {
            *to = *from as libc::c_char;
        }
        request.ifr_ifru.ifru_flags = (libc::IFF_TUN | libc::IFF_NO_PI) as libc::c_short;
        check(libc::ioctl(tun.as_raw_fd(), libc::TUNSETIFF, &mut request))?;
        libc::if_nametoindex(request.ifr_name.as_ptr())
    };
    if index == 0 {
        return Err(last());
    }
    enable(index)?;
    own(index, local)?;
    route(index, local, peer)?;
    Ok(tun)
}

fn private(local: Ipv6Addr, peer: Ipv6Addr, port: u16) -> io::Result<Private> {
    endpoint(local, peer, port, None)
}

fn endpoint(
    local: Ipv6Addr,
    peer: Ipv6Addr,
    port: u16,
    server: Option<u16>,
) -> io::Result<Private> {
    if local == peer
        || !same_version(local, peer)
        || port == 0
        || server == Some(0)
        || !unicast(local)
        || !unicast(peer)
    {
        return Err(ErrorKind::InvalidInput.into());
    }
    let tun = isolated(local, peer)?;
    let fd = open(family(local), libc::SOCK_STREAM, 0)?;
    only_v6(&fd, local)?;
    for (level, name, value) in [
        (libc::IPPROTO_TCP, libc::TCP_MAXSEG, MSS),
        (libc::IPPROTO_TCP, libc::TCP_NODELAY, 1),
    ] {
        option(&fd, level, name, &value, size_of_val(&value))?;
    }
    attach(libc::bind, &fd, local, port)?;
    let socket = if let Some(remote) = server {
        if let Err(e) = attach(libc::connect, &fd, peer, remote) {
            if e.raw_os_error() != Some(libc::EINPROGRESS) {
                return Err(e);
            }
        }
        Endpoint::Dial(fd.into())
    } else {
        // SAFETY: a plain call on our own bound socket.
        check(unsafe { libc::listen(fd.as_raw_fd(), 1) })?;
        Endpoint::Listen(fd.into())
    };
    Ok(Private { tun, socket })
}

/// SPIs, Call-IDs, tags, branches and client nonces.
pub struct Urandom(File);

impl Urandom {
    pub fn open() -> io::Result<Self> {
        File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open("/dev/urandom")
            .map(Self)
    }
}

impl Entropy for Urandom {
    fn word(&mut self) -> crate::Result<u64> {
        let mut bytes = [0; 8];
        self.0.read_exact(&mut bytes).map_err(|_| Error::Io)?;
        Ok(u64::from_ne_bytes(bytes))
    }
}

#[cfg(test)]
#[path = "../tests/unit/linux.rs"]
mod tests;
