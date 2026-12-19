// SPDX-License-Identifier: GPL-2.0-or-later
//! The only system calls of this crate. All sockets belong to the IMS
//! interface of one SIM, so no packet can leave through another bearer.
use crate::{
    stream::{Opening, Stream, Tunnel},
    Entropy, Error, Net, Socket,
};
use a22x_ims_worker::{session::interface, Slot};
use std::{
    fs::File,
    io::{self, ErrorKind, Read, Write},
    mem::{size_of, size_of_val, zeroed},
    net::{Ipv6Addr, SocketAddr, SocketAddrV6, TcpListener, UdpSocket},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::fs::OpenOptionsExt,
    },
    sync::mpsc::{sync_channel, Receiver, TryRecvError},
    time::{Duration, Instant},
};

const SIP: u16 = 5060;
const ESP: libc::c_int = 50;
/// Room for ESP, IPv6 and TCP headers inside the bearer's 1280 bytes.
const MSS: libc::c_int = 1120;
const MTU: u32 = 1280;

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

fn address(ip: Ipv6Addr, port: u16) -> libc::sockaddr_in6 {
    // SAFETY: an all-zero sockaddr_in6 is a valid value.
    let mut out: libc::sockaddr_in6 = unsafe { zeroed() };
    out.sin6_family = libc::AF_INET6 as libc::sa_family_t;
    out.sin6_port = port.to_be();
    out.sin6_addr.s6_addr = ip.octets();
    out
}

type Attach =
    unsafe extern "C" fn(libc::c_int, *const libc::sockaddr, libc::socklen_t) -> libc::c_int;

fn attach(call: Attach, fd: &OwnedFd, ip: Ipv6Addr, port: u16) -> io::Result<()> {
    let target = address(ip, port);
    // SAFETY: bind and connect only read the complete address given here.
    check(unsafe {
        call(
            fd.as_raw_fd(),
            (&target as *const libc::sockaddr_in6).cast(),
            size_of::<libc::sockaddr_in6>() as libc::socklen_t,
        )
    })
    .map(drop)
}

/// std's socket type only supplies recv and send. It is also used for the
/// raw ESP socket, which is connected and so has the same two operations.
struct Datagram(UdpSocket);

impl Datagram {
    fn open(
        device: &str,
        (kind, protocol): (libc::c_int, libc::c_int),
        (local, peer): (Ipv6Addr, Ipv6Addr),
        port: u16,
    ) -> io::Result<Box<dyn Socket>> {
        let fd = open(libc::AF_INET6, kind, protocol)?;
        let mut name = [0u8; libc::IFNAMSIZ];
        name[..device.len()].copy_from_slice(device.as_bytes());
        option(
            &fd,
            libc::SOL_SOCKET,
            libc::SO_BINDTODEVICE,
            &name,
            device.len() + 1,
        )?;
        attach(libc::bind, &fd, local, port)?;
        attach(libc::connect, &fd, peer, port)?;
        Ok(Box::new(Self(fd.into())))
    }
}

impl Socket for Datagram {
    fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        match self.0.recv(buffer) {
            Ok(n) => Ok(Some(n)),
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0.send(bytes).map(drop)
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
        let (done, result) = sync_channel(1);
        // unshare() moves only the calling thread. It ends with the setup,
        // its two descriptors keep the namespace alive.
        std::thread::Builder::new()
            .name("a22x-ims-link".into())
            .stack_size(128 << 10)
            .spawn(move || {
                let _ = done.send(private(local, peer, port));
            })?;
        Ok(Box::new(Helper {
            result,
            limit: Instant::now() + Duration::from_secs(3),
        }))
    }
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

struct Private {
    tun: File,
    listener: TcpListener,
}

impl Tunnel for Private {
    fn fds(&self) -> [RawFd; 2] {
        [self.tun.as_raw_fd(), self.listener.as_raw_fd()]
    }
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        match self.tun.read(buffer) {
            Ok(0) => Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => Ok(Some(n)),
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn send(&mut self, packet: &[u8]) -> io::Result<()> {
        if self.tun.write(packet)? != packet.len() {
            return Err(ErrorKind::WriteZero.into());
        }
        Ok(())
    }
    fn accept(&mut self) -> io::Result<Option<(Box<dyn Stream>, SocketAddrV6)>> {
        match self.listener.accept() {
            Ok((stream, SocketAddr::V6(from))) => {
                stream.set_nonblocking(true)?;
                Ok(Some((Box::new(stream), from)))
            }
            Ok(_) => Ok(None),
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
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

const V6: u8 = libc::AF_INET6 as u8;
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

fn own(index: u32, local: Ipv6Addr) -> io::Result<()> {
    let mut own = vec![V6, 128, libc::IFA_F_NODAD as u8, libc::RT_SCOPE_UNIVERSE];
    own.extend_from_slice(&index.to_ne_bytes());
    attribute(&mut own, libc::IFA_LOCAL, &local.octets());
    attribute(&mut own, libc::IFA_ADDRESS, &local.octets());
    change(libc::RTM_NEWADDR, CREATE, &own)
}

/// ip route add PEER/128 dev INDEX src LOCAL advmss 1120
fn route(index: u32, local: Ipv6Addr, peer: Ipv6Addr) -> io::Result<()> {
    const ADVMSS: u16 = 8;
    let mut route = vec![
        V6,
        128,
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
    attribute(&mut route, libc::RTA_DST, &peer.octets());
    attribute(&mut route, libc::RTA_OIF, &index.to_ne_bytes());
    attribute(&mut route, libc::RTA_PREFSRC, &local.octets());
    let mut metrics = Vec::new();
    attribute(&mut metrics, ADVMSS, &MSS.to_ne_bytes());
    attribute(&mut route, libc::RTA_METRICS, &metrics);
    change(libc::RTM_NEWROUTE, CREATE, &route)
}

fn unicast(ip: Ipv6Addr) -> bool {
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        || ip.is_unicast_link_local()
        || ip.to_ipv4_mapped().is_some())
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
    if local == peer || port == 0 || !unicast(local) || !unicast(peer) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let tun = isolated(local, peer)?;
    let fd = open(libc::AF_INET6, libc::SOCK_STREAM, 0)?;
    for (level, name, value) in [
        (libc::IPPROTO_IPV6, libc::IPV6_V6ONLY, 1),
        (libc::IPPROTO_TCP, libc::TCP_MAXSEG, MSS),
        (libc::IPPROTO_TCP, libc::TCP_NODELAY, 1),
    ] {
        option(&fd, level, name, &value, size_of_val(&value))?;
    }
    attach(libc::bind, &fd, local, port)?;
    // SAFETY: a plain call on our own bound socket.
    check(unsafe { libc::listen(fd.as_raw_fd(), 1) })?;
    Ok(Private {
        tun,
        listener: fd.into(),
    })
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
