// SPDX-License-Identifier: GPL-2.0-or-later
//! The only OS boundary. Interface and sysctl directory descriptors remain
//! pinned while a controller owns a lane. No shell, tool paths or raw ICMP.
use crate::{
    controller::drive,
    netlink::{self, Request},
    Alias, Binding, Exit, Facts, Fault, Identity, Leases, Match, Mode, Port, Result, Route,
    Setting,
};
use std::{
    ffi::CStr,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    mem::{size_of, zeroed},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed)
}

fn signals() -> Result<()> {
    // SAFETY: the handler performs only a lock-free atomic store. We install
    // it in this single-threaded executable before opening any link.
    unsafe {
        let mut action: libc::sigaction = zeroed();
        action.sa_sigaction = stop as *const () as usize;
        if libc::sigemptyset(&mut action.sa_mask) != 0
            || libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut()) != 0
            || libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut()) != 0
        {
            return Err(Fault::Invalid);
        }
    }
    Ok(())
}

fn unavailable(_: io::Error) -> Fault {
    Fault::Missing
}

struct Directory {
    path: String,
    file: File,
    dev: u64,
    ino: u64,
}
impl Directory {
    fn open(path: String, magic: libc::c_long, symlink: bool) -> Result<Self> {
        // /sys/class/net/<fixed name> is a kernel-owned class symlink.
        let flags =
            libc::O_DIRECTORY | libc::O_CLOEXEC | if symlink { 0 } else { libc::O_NOFOLLOW };
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(&path)
            .map_err(unavailable)?;
        let md = file.metadata().map_err(|_| Fault::Invalid)?;
        // SAFETY: fstatfs writes into the supplied statfs for this open fd.
        let valid_fs = unsafe {
            let mut stat: libc::statfs = zeroed();
            // f_type is i64 in glibc and u64 in musl: compare the bits.
            libc::fstatfs(file.as_raw_fd(), &mut stat) == 0 && stat.f_type as u64 == magic as u64
        };
        if !valid_fs || md.uid() != 0 || !md.is_dir() {
            return Err(Fault::Invalid);
        }
        Ok(Self {
            path,
            file,
            dev: md.dev(),
            ino: md.ino(),
        })
    }

    fn current(&self) -> Result<()> {
        let md = std::fs::metadata(&self.path).map_err(unavailable)?;
        if md.dev() != self.dev || md.ino() != self.ino || !md.is_dir() {
            return Err(Fault::Stale);
        }
        Ok(())
    }

    fn child(&self, name: &'static CStr, write: bool) -> Result<File> {
        let flags = libc::O_CLOEXEC
            | libc::O_NOFOLLOW
            | libc::O_NONBLOCK
            | if write {
                libc::O_WRONLY
            } else {
                libc::O_RDONLY
            };
        // SAFETY: every name passed here is fixed and relative to this
        // directory. No create.
        let fd = unsafe { libc::openat(self.file.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(
                if io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
                    Fault::Missing
                } else {
                    Fault::Invalid
                },
            );
        }
        // SAFETY: openat returned a new, exclusively owned descriptor.
        let file = unsafe { File::from_raw_fd(fd) };
        let md = file.metadata().map_err(|_| Fault::Invalid)?;
        if !md.is_file() || md.dev() != self.dev || md.uid() != 0 || md.mode() & 0o022 != 0 {
            return Err(Fault::Invalid);
        }
        Ok(file)
    }

    fn read<'a>(&self, name: &'static CStr, buf: &'a mut [u8]) -> Result<&'a [u8]> {
        let n = self
            .child(name, false)?
            .read(buf)
            .map_err(|_| Fault::Invalid)?;
        if n == buf.len() {
            return Err(Fault::Invalid);
        }
        Ok(&buf[..n])
    }

    fn number(&self, name: &'static CStr) -> Result<u32> {
        let mut buf = [0; 32];
        let text = std::str::from_utf8(self.read(name, &mut buf)?)
            .map_err(|_| Fault::Invalid)?
            .strip_suffix('\n')
            .ok_or(Fault::Invalid)?;
        if let Some(hex) = text.strip_prefix("0x").filter(|_| name == c"flags") {
            return u32::from_str_radix(hex, 16).map_err(|_| Fault::Invalid);
        }
        if text.is_empty()
            || text.len() > 1 && text.starts_with('0')
            || !text.bytes().all(|c| c.is_ascii_digit())
        {
            return Err(Fault::Invalid);
        }
        text.parse().map_err(|_| Fault::Invalid)
    }
}

fn knob(s: Setting) -> Result<&'static CStr> {
    Ok(match s {
        Setting::NoDefault => c"accept_ra_defrtr",
        Setting::NoRouterPreference => c"accept_ra_rtr_pref",
        Setting::Prefix => c"accept_ra_pinfo",
        Setting::Autoconf => c"autoconf",
        Setting::AcceptRa => c"accept_ra",
        Setting::Again => c"router_solicitation_interval",
        Setting::Pause | Setting::Rest => c"router_solicitation_max_interval",
        Setting::Up => return Err(Fault::Invalid),
    })
}

struct Linux {
    link: Directory,
    conf: Directory,
    index: u32,
}
// A zero-byte EAGAIN from this node alone is a pending receipt.
// Partial reads, missing nodes, malformed rows and netlink errors are final.
fn primary_row(reader: impl Read, index: u32) -> Result<crate::cid3::Receipt> {
    let mut bytes = Vec::new();
    if let Err(e) = reader.take(512).read_to_end(&mut bytes) {
        return Err(
            if bytes.is_empty() && e.raw_os_error() == Some(libc::EAGAIN) {
                Fault::ReceiptPending
            } else {
                Fault::Invalid
            },
        );
    }
    if bytes.len() >= 512 {
        return Err(Fault::Invalid);
    }
    crate::cid3::Receipt::parse(&bytes, index).ok_or(Fault::Invalid)
}

impl Linux {
    fn open(mode: Mode) -> Result<Self> {
        let dev = mode.name();
        let link = Directory::open(format!("/sys/class/net/{dev}"), libc::SYSFS_MAGIC, true)?;
        // SAFETY: flock borrows the live directory descriptor. No lock file.
        if unsafe { libc::flock(link.file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(Fault::Busy);
        }
        let index = link.number(c"ifindex")?;
        if index == 0 || index > i32::MAX as u32 {
            return Err(Fault::Invalid);
        }
        let conf = Directory::open(
            format!("/proc/sys/net/ipv6/conf/{dev}"),
            libc::PROC_SUPER_MAGIC,
            false,
        )?;
        let port = Self { link, conf, index };
        port.current()?;
        Ok(port)
    }

    fn primary_receipt(&self) -> Result<crate::cid3::Receipt> {
        if self.link.path != "/sys/class/net/a22x1" {
            return Err(Fault::Stale);
        }
        const DEBUGFS_MAGIC: libc::c_long = 0x6462_6720;
        let dir = Directory::open("/sys/kernel/debug/a22x_sms".into(), DEBUGFS_MAGIC, false)?;
        let file = dir.child(c"ims1_session_v1", false)?;
        if file.metadata().map_err(unavailable)?.mode() & 0o7777 != 0o400 {
            return Err(Fault::Invalid);
        }
        let receipt = primary_row(file, self.index);
        dir.current()?;
        receipt
    }

    fn rp_filter(&self, write: bool) -> Result<File> {
        let dev = self.link.path.rsplit('/').next().ok_or(Fault::Invalid)?;
        let conf = Directory::open(
            format!("/proc/sys/net/ipv4/conf/{dev}"),
            libc::PROC_SUPER_MAGIC,
            false,
        )?;
        conf.child(c"rp_filter", write)
    }

    fn current(&self) -> Result<()> {
        self.link.current()?;
        self.conf.current()?;
        if self.link.number(c"ifindex")? != self.index {
            return Err(Fault::Stale);
        }
        Ok(())
    }
}

impl Port for Linux {
    fn attached(&self) -> bool {
        self.current().is_ok()
    }
    fn binding(&self) -> Result<Binding> {
        self.current()?;
        if self.conf.number(c"disable_ipv6")? != 0 {
            return Err(Fault::Invalid);
        }
        let mut bytes = [0; 258];
        let raw = self.link.read(c"ifalias", &mut bytes)?;
        let alias = if raw.is_empty() {
            None
        } else {
            Alias::parse(raw)?
        };
        self.current()?;
        Ok(Binding {
            iface: Identity {
                device: self.link.dev,
                inode: self.link.ino,
                index: self.index,
            },
            alias,
        })
    }
    fn setting(&self, which: Setting) -> Result<u32> {
        if which == Setting::Up {
            return Ok(self.link.number(c"flags")? & libc::IFF_UP as u32);
        }
        match self.conf.number(knob(which)?) {
            // Kernels without CONFIG_IPV6_ROUTER_PREF have no such feature.
            Err(Fault::Missing) if which == Setting::NoRouterPreference => Ok(0),
            value => value,
        }
    }
    fn configure(&mut self, which: Setting) -> Result<()> {
        if which == Setting::Up {
            return exchange(netlink::up(self.index), |_| Err(Fault::Invalid));
        }
        let value = match which.value() {
            0 => &b"0\n"[..],
            1 => b"1\n",
            2 => b"2\n",
            60 => &b"60\n"[..],
            _ => return Err(Fault::Invalid),
        };
        let mut f = self.conf.child(knob(which)?, true)?;
        if f.write(value).map_err(|_| Fault::Unknown)? != value.len() {
            return Err(Fault::Unknown);
        }
        Ok(())
    }
    fn leases(&self, owner: &Binding) -> Result<Leases> {
        let mut selected = netlink::Selection::default();
        exchange(netlink::addresses(self.index), |row| {
            selected.inspect(owner, row)
        })?;
        Ok(Leases {
            multiple: selected.multiple,
            usable: selected.finish(),
        })
    }
    fn route(&self, target: Route) -> Result<Match> {
        if self.index != target.iface.index {
            return Err(Fault::Stale);
        }
        let mut seen = Match::Missing;
        exchange(netlink::routes(self.index, target.peer), |row| {
            netlink::inspect_route(target, row, &mut seen)
        })?;
        Ok(seen)
    }
    fn add(&mut self, target: Route, valid_s: u32) -> Result<()> {
        exchange(netlink::change(target, Some(valid_s)), |_| {
            Err(Fault::Invalid)
        })
    }
    fn refresh(&mut self, target: Route, valid_s: u32) -> Result<()> {
        exchange(netlink::refresh(target, valid_s), |_| Err(Fault::Invalid))
    }
    fn remove(&mut self, target: Route) -> Result<()> {
        exchange(netlink::change(target, None), |_| Err(Fault::Invalid))
    }
    fn v4_address(&self, owner: &Binding, own: std::net::Ipv6Addr) -> Result<Match> {
        if self.index != owner.iface.index {
            return Err(Fault::Stale);
        }
        let mut seen = Match::Missing;
        exchange(netlink::v4_addresses(self.index), |row| {
            netlink::inspect_v4_address(self.index, own, row, &mut seen)
        })?;
        Ok(seen)
    }
    fn v4_loose(&self) -> Result<bool> {
        self.current()?;
        let mut text = String::new();
        self.rp_filter(false)?
            .take(8)
            .read_to_string(&mut text)
            .map_err(|_| Fault::Invalid)?;
        // 2 is RFC 3704 loose mode. The kernel takes the larger one of this
        // and conf/all, so no other value here is certain.
        Ok(text == "2\n")
    }
    fn set_v4_loose(&mut self) -> Result<()> {
        self.current()?;
        match self.rp_filter(true)?.write(b"2\n") {
            Ok(2) => Ok(()),
            _ => Err(Fault::Unknown),
        }
    }
    fn v4_leftover(
        &self,
        owner: &Binding,
        own: std::net::Ipv6Addr,
    ) -> Result<Option<std::net::Ipv6Addr>> {
        if self.index != owner.iface.index {
            return Err(Fault::Stale);
        }
        let mut old = None;
        exchange(netlink::v4_addresses(self.index), |row| {
            netlink::inspect_v4_leftover(self.index, own, row, &mut old)
        })?;
        Ok(old)
    }
    fn set_v4_address(&mut self, own: std::net::Ipv6Addr, present: bool) -> Result<()> {
        exchange(netlink::v4_address(self.index, own, present), |_| {
            Err(Fault::Invalid)
        })
    }
    fn primary_capture(&self, owner: &Binding) -> Result<crate::cid3::Snapshot> {
        let before = self.primary_receipt()?;
        if self.binding()? != *owner {
            return Err(Fault::Stale);
        }
        let mut rows = crate::cid3::Addresses::default();
        exchange(netlink::addresses(self.index), |msg| rows.read(owner, msg))?;
        if self.binding()? != *owner {
            return Err(Fault::Stale);
        }
        crate::cid3::Snapshot::new(before, rows, self.primary_receipt()?).ok_or(Fault::Stale)
    }

    fn retire(&mut self, owner: &Binding, plan: &crate::cid3::Plan) -> Result<()> {
        let old = plan.remove();
        if self.link.path != "/sys/class/net/a22x1"
            || self.index != owner.iface.index
            || !plan.targets(self.index)
            || self.binding()? != *owner
            || !crate::unicast(old.address)
            || self.stopping()
        {
            return Err(Fault::Stale);
        }
        exchange(netlink::retire(self.index, old), |_| Err(Fault::Invalid))
    }

    fn stopping(&self) -> bool {
        STOP.load(Ordering::Relaxed)
    }

    fn facts(&self) -> Option<Facts> {
        let mut facts = Facts::default();
        exchange(netlink::addresses(self.index), |row| {
            netlink::count(self.index, row, &mut facts)
        })
        .ok()?;
        facts.rx = self.link.number(c"statistics/rx_packets").ok()?;
        facts.tx = self.link.number(c"statistics/tx_packets").ok()?;
        facts.dropped = self.link.number(c"statistics/tx_dropped").ok()?;
        Some(facts)
    }
}

/// Local NETLINK_ROUTE only. No multicast groups. One request per socket,
/// one send, and a bounded number of kernel-originated replies.
fn exchange(req: Request, mut row: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
    // SAFETY: all pointers refer to initialized buffers of the indicated
    // lengths. sockaddr_nl values are zeroed before filling public fields.
    unsafe {
        let fd = libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
            libc::NETLINK_ROUTE,
        );
        if fd < 0 {
            return Err(Fault::Missing);
        }
        let _sock = File::from_raw_fd(fd);
        let mut kernel: libc::sockaddr_nl = zeroed();
        kernel.nl_family = libc::AF_NETLINK as _;
        let size = size_of::<libc::sockaddr_nl>() as libc::socklen_t;
        let to = (&kernel as *const libc::sockaddr_nl).cast::<libc::sockaddr>();
        if libc::bind(fd, to, size) != 0 {
            return Err(Fault::Invalid);
        }
        let mut local: libc::sockaddr_nl = zeroed();
        let mut len = size;
        if libc::getsockname(fd, (&mut local as *mut libc::sockaddr_nl).cast(), &mut len) != 0
            || len != size
            || local.nl_pid == 0
        {
            return Err(Fault::Invalid);
        }
        let timeout = libc::timeval {
            tv_sec: 1,
            tv_usec: 0,
        };
        for option in [libc::SO_SNDTIMEO, libc::SO_RCVTIMEO] {
            if libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                option,
                (&timeout as *const libc::timeval).cast(),
                size_of::<libc::timeval>() as _,
            ) != 0
            {
                return Err(Fault::Invalid);
            }
        }
        let strict = 1_i32;
        if libc::setsockopt(
            fd,
            libc::SOL_NETLINK,
            libc::NETLINK_GET_STRICT_CHK,
            (&strict as *const i32).cast(),
            size_of::<i32>() as _,
        ) != 0
            && io::Error::last_os_error().raw_os_error() != Some(libc::ENOPROTOOPT)
        {
            return Err(Fault::Invalid);
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        let count = libc::sendto(fd, req.bytes.as_ptr().cast(), req.bytes.len(), 0, to, size);
        if count != req.bytes.len() as isize {
            return Err(Fault::Invalid);
        }
        let mut buf = vec![0u8; 65536];
        for _ in 0..128 {
            if Instant::now() >= deadline {
                return Err(Fault::Invalid);
            }
            let mut from: libc::sockaddr_nl = zeroed();
            let mut len = size;
            let n = libc::recvfrom(
                fd,
                buf.as_mut_ptr().cast(),
                buf.len(),
                libc::MSG_TRUNC,
                (&mut from as *mut libc::sockaddr_nl).cast(),
                &mut len,
            );
            if n <= 0
                || n as usize > buf.len()
                || len != size
                || from.nl_pid != 0
                || from.nl_groups != 0
                || from.nl_family != kernel.nl_family
            {
                return Err(Fault::Invalid);
            }
            if req.consume(&buf[..n as usize], local.nl_pid, &mut row)? {
                return Ok(());
            }
        }
        Err(Fault::Invalid)
    }
}

/// Changes of links and IPv6 addresses, as the kernel reports them. Only a
/// reason to look again: every look reads the state itself, and the pause
/// stays the limit when nothing is reported.
struct Events(Option<File>);

impl Events {
    fn open() -> Self {
        // SAFETY: the address is zeroed before its public fields are set, and
        // the descriptor is owned as soon as it exists.
        unsafe {
            let fd = libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                libc::NETLINK_ROUTE,
            );
            if fd < 0 {
                return Self(None);
            }
            let sock = File::from_raw_fd(fd);
            let mut me: libc::sockaddr_nl = zeroed();
            me.nl_family = libc::AF_NETLINK as _;
            me.nl_groups = (libc::RTMGRP_LINK | libc::RTMGRP_IPV6_IFADDR) as u32;
            let size = size_of::<libc::sockaddr_nl>() as libc::socklen_t;
            let bound = libc::bind(fd, (&me as *const libc::sockaddr_nl).cast(), size) == 0;
            Self(bound.then_some(sock))
        }
    }

    /// Whether something was reported.
    fn wait(&self, pause: std::time::Duration) -> bool {
        /// The module names the session right after it reports the link.
        const SETTLE: std::time::Duration = std::time::Duration::from_millis(100);
        let Some(sock) = &self.0 else {
            std::thread::sleep(pause);
            return false;
        };
        let mut fd = libc::pollfd {
            fd: sock.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = pause.as_millis().min(60_000) as libc::c_int;
        // SAFETY: one initialized descriptor of a live socket.
        if unsafe { libc::poll(&mut fd, 1, ms) } <= 0 {
            return false;
        }
        // Also the bound for a link which never stands still.
        std::thread::sleep(SETTLE.min(pause));
        let mut buf = [0u8; 8192];
        // SAFETY: the buffer outlives each call. What it holds is not read.
        while unsafe { libc::recv(fd.fd, buf.as_mut_ptr().cast(), buf.len(), 0) } > 0 {}
        true
    }
}

pub(super) fn run(mode: Mode) -> Exit {
    if signals().is_err() {
        return Exit::Unavailable;
    }
    let start = Instant::now();
    let events = Events::open();
    drive(
        mode,
        Linux::open,
        || STOP.load(Ordering::Relaxed),
        |pause| events.wait(pause),
        || start.elapsed(),
    )
}

#[cfg(test)]
mod primary_tests {
    use super::*;

    struct Fails(i32);
    impl Read for Fails {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::from_raw_os_error(self.0))
        }
    }

    #[test]
    fn a_wait_ends_with_its_pause_and_without_a_socket() {
        use std::time::Duration;
        let pause = Duration::from_millis(30);
        for events in [Events(None), Events::open()] {
            let start = Instant::now();
            events.wait(pause);
            assert!(start.elapsed() < Duration::from_secs(5));
            assert!(events.0.is_some() || start.elapsed() >= pause);
        }
    }

    #[test]
    fn only_a_zero_byte_eagain_can_schedule_a_passive_receipt_recheck() {
        assert_eq!(
            primary_row(Fails(libc::EAGAIN), 3).err(),
            Some(Fault::ReceiptPending)
        );
        for code in [libc::ENOENT, libc::ENODATA, libc::EACCES, libc::EIO] {
            assert_eq!(primary_row(Fails(code), 3).err(), Some(Fault::Invalid));
        }
        let partial = &b"version=1 channel=193"[..];
        assert_eq!(
            primary_row(partial.chain(Fails(libc::EAGAIN)), 3).err(),
            Some(Fault::Invalid)
        );
        assert_eq!(primary_row(io::empty(), 3).err(), Some(Fault::Invalid));
        assert_eq!(primary_row(&[b'0'; 512][..], 3).err(), Some(Fault::Invalid));
    }
}
