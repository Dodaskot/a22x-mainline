// SPDX-License-Identifier: GPL-2.0-or-later
//! Only the bus driver and the verified unique name of PID 1 receive calls.
//! No activation, LoadUnit, signal draining, reconnect or retry.
use crate::ensure;
use a22x_admission_native::{MM_NAME, Result};
use dbus::arg::{Arg, ArgType, Get};
use dbus::channel::Channel;
use dbus::{Message, MessageType, Path};
use std::time::{Duration, Instant};

const DRIVER: &str = "org.freedesktop.DBus";
const DRIVER_PATH: &str = "/org/freedesktop/DBus";
const PID1: &str = "org.freedesktop.systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
pub(super) const UNIT: &str = "org.freedesktop.systemd1.Unit";
pub(super) const SERVICE: &str = "org.freedesktop.systemd1.Service";

pub(super) trait Transport {
    fn exchange(&self, message: Message, timeout: Duration) -> Result<Message>;
}

impl Transport for Channel {
    fn exchange(&self, message: Message, timeout: Duration) -> Result<Message> {
        // libdbus matches the pending request serial to the reply.
        self.send_with_reply_and_block(message, timeout)
            .map_err(|_| "unit-bus-reply")
    }
}

pub(super) struct Bus<'a> {
    transport: &'a dyn Transport,
    deadline: Instant,
}

#[derive(Eq, PartialEq)]
pub(super) struct Peer {
    bus: String,
    owner: String,
}

fn unique(name: &str) -> Result<()> {
    let n = name.strip_prefix(":1.").ok_or("unit-unique-name")?;
    ensure(
        n.len() <= 10
            && n.bytes().all(|b| b.is_ascii_digit())
            && (n == "0" || !n.starts_with('0'))
            && n.parse::<u32>().is_ok(),
        "unit-unique-name",
    )
}

fn request(dest: &str, path: &str, interface: &str, op: &str) -> Result<Message> {
    let mut m = Message::new_method_call(dest, path, interface, op).map_err(|_| "unit-bus-call")?;
    m.set_auto_start(false);
    Ok(m)
}

impl<'a> Bus<'a> {
    pub fn new(transport: &'a dyn Transport) -> Self {
        Self {
            transport,
            deadline: Instant::now() + Duration::from_secs(8),
        }
    }

    fn call<T: Arg + for<'b> Get<'b>>(&self, m: Message, peer: &str, variant: bool) -> Result<T> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        ensure(left >= Duration::from_millis(1), "unit-deadline")?;
        let reply = self
            .transport
            .exchange(m, left.min(Duration::from_secs(1)))?;
        ensure(Instant::now() < self.deadline, "unit-deadline")?;
        ensure(
            reply.msg_type() == MessageType::MethodReturn
                && reply.sender().as_deref() == Some(peer)
                && reply.get_serial().is_some()
                && reply.get_reply_serial().is_some(),
            "unit-envelope",
        )?;
        let mut size = 0;
        reply.marshal(|chunk| {
            size += chunk.len();
            ensure(size <= 16384, "unit-reply-limit")
        })?;
        let mut args = reply.iter_init();
        ensure(
            args.arg_type() != ArgType::Invalid && !args.next(),
            "unit-arity",
        )?;
        let mut fields = reply.iter_init();
        if variant {
            fields = fields.recurse(ArgType::Variant).ok_or("unit-variant")?;
        }
        ensure(
            fields.arg_type() == T::ARG_TYPE && fields.signature() == T::signature(),
            "unit-signature",
        )?;
        fields.get::<T>().ok_or("unit-value")
    }

    fn driver<T: Arg + for<'b> Get<'b>>(&self, op: &str, arg: Option<&str>) -> Result<T> {
        let m = request(DRIVER, DRIVER_PATH, DRIVER, op)?;
        let m = if let Some(value) = arg {
            m.append1(value)
        } else {
            m
        };
        self.call(m, DRIVER, false)
    }

    pub fn hello(&self) -> Result<()> {
        unique(&self.driver::<String>("Hello", None)?)
    }

    pub fn peer(&self) -> Result<Peer> {
        let bus: String = self.driver("GetId", None)?;
        ensure(
            bus.len() == 32
                && bus.bytes().all(|b| b.is_ascii_hexdigit())
                && bus.bytes().any(|b| b != b'0'),
            "unit-bus-id",
        )?;
        let owner: String = self.driver("GetNameOwner", Some(PID1))?;
        unique(&owner)?;
        let pid: u32 = self.driver("GetConnectionUnixProcessID", Some(&owner))?;
        let uid: u32 = self.driver("GetConnectionUnixUser", Some(&owner))?;
        ensure((pid, uid) == (1, 0), "unit-pid1")?;
        for name in [MM_NAME, "org.ofono"] {
            ensure(
                !self.driver::<bool>("NameHasOwner", Some(name))?,
                "unit-busy",
            )?;
        }
        Ok(Peer { bus, owner })
    }

    pub fn unit(&self, peer: &Peer, name: &str) -> Result<Path<'static>> {
        let m = request(&peer.owner, MANAGER_PATH, MANAGER, "GetUnit")?.append1(name);
        let path: Path<'static> = self.call(m, &peer.owner, false)?;
        let escaped = name.replace('-', "_2d").replace('.', "_2e");
        ensure(
            *path == *format!("{MANAGER_PATH}/unit/{escaped}"),
            "unit-object",
        )?;
        Ok(path)
    }

    pub fn property<T: Arg + for<'b> Get<'b>>(
        &self,
        peer: &Peer,
        path: &str,
        interface: &str,
        name: &str,
    ) -> Result<T> {
        let m = request(&peer.owner, path, PROPERTIES, "Get")?.append2(interface, name);
        self.call(m, &peer.owner, true)
    }
}
