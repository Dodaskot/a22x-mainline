// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{need, Name, Result, BAD, BUSY, CHANGED};
use dbus::arg::{Arg, ArgType, Get, Variant};
use dbus::channel::Channel;
use dbus::{Message, MessageType, Path};
use std::time::{Duration, Instant};

const DRIVER: &str = "org.freedesktop.DBus";
const PATH: &str = "/org/freedesktop/DBus";
const MM: &str = "org.freedesktop.ModemManager1";
const OFONO: &str = "org.ofono";
const SYSTEMD: &str = "org.freedesktop.systemd1";
const ROOT: &str = "/org/freedesktop/systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const UNIT_PATHS: [&str; 2] = [
    "/org/freedesktop/systemd1/unit/dbus_2eservice",
    "/org/freedesktop/systemd1/unit/dbus_2dbroker_2eservice",
];
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const SERVICE: &str = "org.freedesktop.systemd1.Service";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const TIMEOUT: Duration = Duration::from_millis(1500);
const PHASE: Duration = Duration::from_secs(5);
// How long systemd may take to join the bus after the bus has started.
const JOIN: Duration = Duration::from_secs(20);
const STEP: Duration = Duration::from_millis(100);

/// A fresh connection with a private input queue. A method reply is never
/// allowed to obscure a change of ownership queued before that reply.
pub(super) trait Wire {
    fn send(&self, m: Message) -> Result<u32>;
    fn receive(&self, timeout: Duration) -> Result<Option<Message>>;
}
impl Wire for Channel {
    fn send(&self, m: Message) -> Result<u32> {
        Channel::send(self, m).map_err(|_| BAD)
    }
    fn receive(&self, timeout: Duration) -> Result<Option<Message>> {
        self.blocking_pop_message(timeout).map_err(|_| BAD)
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Available {
    pub activatable: bool,
    free: bool,
}
impl Available {
    pub fn owner(&self) -> Name<'static> {
        if self.free {
            Name::Free
        } else {
            Name::Unknown
        }
    }
}
#[derive(PartialEq, Eq)]
pub(super) struct Identity {
    pub id: String,
    pub owner: String,
    pub pid: u32,
    pub uid: u32,
    pub daemon: u32,
    pub names: [Available; 2],
}
#[derive(PartialEq, Eq)]
pub(super) struct Status {
    pub load: String,
    pub active: String,
    pub main_pid: u32,
    pub kind: String,
    pub fragment: String,
    pub drop_ins: Vec<String>,
}

fn unique(name: &str) -> bool {
    name.strip_prefix(":1.").is_some_and(|s| {
        !s.is_empty()
            && s.len() <= 10
            && (s == "0" || !s.starts_with('0'))
            && s.bytes().all(|c| c.is_ascii_digit())
            && s.parse::<u32>().is_ok()
    })
}
fn get<T: Arg + for<'a> Get<'a>>(message: &Message) -> Result<T> {
    let mut args = message.iter_init();
    need(
        args.arg_type() != ArgType::Invalid && args.signature() == T::signature() && !args.next(),
        BAD,
    )?;
    message.read1::<T>().map_err(|_| BAD)
}

pub(super) struct Session<L> {
    link: L,
    local: String,
    acquired: Option<String>,
    deadline: Instant,
}

impl<L: Wire> Session<L> {
    pub fn open(link: L) -> Result<Self> {
        let mut s = Self {
            link,
            local: String::new(),
            acquired: None,
            deadline: Instant::now() + PHASE,
        };
        // Explicit Hello lets us bound the registration exchange and disable
        // auto-start even on the first message.
        let hello = s.driver("Hello", None)?;
        let local: String = get(&hello)?;
        need(
            unique(&local) && hello.destination().as_deref() == Some(&*local),
            BAD,
        )?;
        s.local = local;
        // At boot this runs a moment after the bus starts, sometimes before
        // systemd has taken its own name. Wait for it here, while a change
        // of owner is not yet watched and so is not yet a failure.
        s.joined(SYSTEMD)?;
        let filter = format!("type='signal',sender='{DRIVER}',interface='{DRIVER}',path='{PATH}'");
        for name in [SYSTEMD, MM, OFONO] {
            s.subscribe(&format!("{filter},member='NameOwnerChanged',arg0='{name}'"))?;
        }
        s.subscribe(&format!("{filter},member='ActivatableServicesChanged'"))?;
        Ok(s)
    }
    fn joined(&mut self, name: &str) -> Result<()> {
        let until = Instant::now() + JOIN;
        loop {
            self.deadline = Instant::now() + PHASE;
            if self.query::<bool>("NameHasOwner", Some(name))? {
                return Ok(());
            }
            need(Instant::now() < until, BAD)?;
            std::thread::sleep(STEP);
        }
    }
    pub fn link(&self) -> &L {
        &self.link
    }
    pub fn resume(&mut self) -> Result<()> {
        self.deadline = Instant::now() + PHASE;
        self.drain()
    }
    fn subscribe(&mut self, rule: &str) -> Result<()> {
        let reply = self.driver("AddMatch", Some(rule))?;
        need(reply.iter_init().arg_type() == ArgType::Invalid, BAD)
    }
    fn signal(&mut self, m: &Message) -> Result<()> {
        // Fail closed on every other signal, including owner changes, loss
        // of the bus, altered activatable services or a malformed sender.
        need(
            self.acquired.is_none()
                && m.msg_type() == MessageType::Signal
                && m.sender().as_deref() == Some(DRIVER)
                && m.path().as_deref() == Some(PATH)
                && m.interface().as_deref() == Some(DRIVER)
                && m.member().as_deref() == Some("NameAcquired"),
            CHANGED,
        )?;
        let name: String = get(m)?;
        need(
            unique(&name) && m.destination().as_deref() == Some(&*name),
            CHANGED,
        )?;
        self.acquired = Some(name);
        Ok(())
    }
    fn drain(&mut self) -> Result<()> {
        while let Some(m) = self.link.receive(Duration::ZERO)? {
            self.signal(&m)?;
        }
        need(
            self.acquired.as_deref() == Some(self.local.as_str()),
            CHANGED,
        )
    }
    fn call(&mut self, dest: &str, mut message: Message) -> Result<Message> {
        let until = self.deadline.min(Instant::now() + TIMEOUT);
        need(Instant::now() < until, BAD)?;
        message.set_auto_start(false);
        let serial = self.link.send(message)?;
        need(serial != 0, BAD)?;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            need(!left.is_zero(), BAD)?;
            let Some(answer) = self.link.receive(left)? else {
                continue;
            };
            need(Instant::now() < until, BAD)?;
            if answer.msg_type() == MessageType::Signal {
                self.signal(&answer)?;
                continue;
            }
            need(
                answer.msg_type() == MessageType::MethodReturn
                    && answer.get_reply_serial() == Some(serial)
                    && answer.sender().as_deref() == Some(dest)
                    && (self.local.is_empty()
                        || answer.destination().as_deref() == Some(self.local.as_str())),
                BAD,
            )?;
            return Ok(answer);
        }
    }
    fn driver(&mut self, method: &'static str, arg: Option<&str>) -> Result<Message> {
        let m = Message::new_method_call(DRIVER, PATH, DRIVER, method).map_err(|_| BAD)?;
        let m = match arg {
            Some(v) => m.append1(v),
            None => m,
        };
        self.call(DRIVER, m)
    }
    fn query<T: Arg + for<'a> Get<'a>>(
        &mut self,
        method: &'static str,
        arg: Option<&str>,
    ) -> Result<T> {
        get(&self.driver(method, arg)?)
    }
    pub fn barrier(&mut self, id: &str) -> Result<()> {
        need(self.query::<String>("GetId", None)? == id, CHANGED)?;
        self.drain()
    }
    pub fn identity(&mut self) -> Result<Identity> {
        let id: String = self.query("GetId", None)?;
        need(
            id.len() == 32
                && id.bytes().all(|b| b.is_ascii_hexdigit())
                && id.bytes().any(|b| b != b'0'),
            BAD,
        )?;
        let daemon: u32 = self.query("GetConnectionUnixProcessID", Some(DRIVER))?;
        need(daemon > 1, BAD)?;
        let owner: String = self.query("GetNameOwner", Some(SYSTEMD))?;
        need(unique(&owner) && owner != self.local, "bad-unique-name")?;
        let pid = self.query("GetConnectionUnixProcessID", Some(&owner))?;
        let uid = self.query("GetConnectionUnixUser", Some(&owner))?;
        need(pid == 1 && uid == 0, "wrong-service-owner")?;
        let listed: Vec<String> = self.query("ListActivatableNames", None)?;
        let mut available = |name| -> Result<Available> {
            let free = !self.query::<bool>("NameHasOwner", Some(name))?;
            need(free, BUSY)?;
            let count = listed.iter().filter(|n| n.as_str() == name).count();
            need(count <= 1, BAD)?;
            Ok(Available {
                activatable: count == 1,
                free,
            })
        };
        let names = [available(MM)?, available(OFONO)?];
        Ok(Identity {
            id,
            daemon,
            owner,
            pid,
            uid,
            names,
        })
    }
    fn property<T: Arg + for<'a> Get<'a>>(
        &mut self,
        owner: &str,
        unit: &str,
        iface: &str,
        key: &str,
    ) -> Result<T> {
        let m = Message::new_method_call(owner, unit, PROPERTIES, "Get")
            .map_err(|_| BAD)?
            .append2(iface, key);
        let reply = self.call(owner, m)?;
        let mut inner = reply.iter_init().recurse(ArgType::Variant).ok_or(BAD)?;
        need(
            inner.arg_type() != ArgType::Invalid && inner.signature() == T::signature(),
            BAD,
        )?;
        let Variant(value) = get::<Variant<T>>(&reply)?;
        Ok(value)
    }
    pub fn status(&mut self, identity: &Identity) -> Result<Status> {
        let dest = &identity.owner;
        let m = Message::new_method_call(dest.as_str(), ROOT, MANAGER, "GetUnit")
            .map_err(|_| BAD)?
            .append1("dbus.service");
        let p: Path<'static> = get(&self.call(dest, m)?)?;
        // dbus.service, or dbus-broker.service under its alias dbus.service.
        need(UNIT_PATHS.contains(&&*p), BAD)?;
        let path = p.to_string();
        // dbus.service itself, or the alias of dbus-broker.service.
        need(
            matches!(
                self.property::<String>(dest, &path, UNIT, "Id")?.as_str(),
                "dbus.service" | "dbus-broker.service"
            ),
            BAD,
        )?;
        let status = Status {
            load: self.property(dest, &path, UNIT, "LoadState")?,
            active: self.property(dest, &path, UNIT, "ActiveState")?,
            main_pid: self.property(dest, &path, SERVICE, "MainPID")?,
            kind: self.property(dest, &path, SERVICE, "Type")?,
            fragment: self.property(dest, &path, UNIT, "FragmentPath")?,
            drop_ins: self.property(dest, &path, UNIT, "DropInPaths")?,
        };
        // The unit as the distribution ships it: from its package directory,
        // drop-ins only from there too. Which process is the bus is checked
        // with the process itself (it may be the main process's child).
        need(
            status.load == "loaded"
                && status.active == "active"
                && status.main_pid > 1
                && matches!(status.kind.as_str(), "notify" | "notify-reload")
                && vendor(&status.fragment)
                && status.drop_ins.iter().all(|d| vendor(d)),
            BAD,
        )?;
        Ok(status)
    }
}

/// A unit file of the distribution's packages, not of the administrator.
pub(super) fn vendor(path: &str) -> bool {
    ["/usr/lib/systemd/system/", "/lib/systemd/system/"]
        .iter()
        .any(|dir| {
            path.strip_prefix(dir)
                .is_some_and(|rest| !rest.is_empty() && !rest.contains(".."))
        })
}
