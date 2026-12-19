// SPDX-License-Identifier: GPL-2.0-or-later
mod retirement;
use crate::{drop_in, need, Result, BAD, BUSY, CHANGED, TIMEOUT};
use dbus::arg::{Arg, ArgType, Get, Variant};
use dbus::channel::Channel;
use dbus::{Message, MessageType, Path};
use std::time::{Duration, Instant};

const DRIVER: &str = "org.freedesktop.DBus";
const DRIVER_PATH: &str = "/org/freedesktop/DBus";
const MM: &str = "org.freedesktop.ModemManager1";
const OFONO: &str = "org.ofono";
const SYSTEMD: &str = "org.freedesktop.systemd1";
const UNIT_PATH: &str = "/org/freedesktop/systemd1/unit/a22x_2dmodemd_2eservice";
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const SERVICE: &str = "org.freedesktop.systemd1.Service";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const LAUNCH: &str = "/run/a22x/libexec/a22x-mm-launch";
const DROP_IN: &str = "/run/systemd/system/a22x-modemd.service.d/00-a22x-boot-layout.conf";
const FRAGMENT: &str = "/run/systemd/system/a22x-modemd.service";
const TIME: Duration = Duration::from_secs(12);
const PER_CALL: Duration = Duration::from_millis(1500);
pub(super) const SAMPLE: Duration = Duration::from_millis(60);
type Exec<F = bool> = (String, Vec<String>, F, u64, u64, u64, u64, u32, i32, i32);

pub(super) trait Port {
    fn elapsed(&self) -> Duration;
    fn wait(&self, pace: Duration);
    fn send(&self, m: Message) -> Result<u32>;
    fn receive(&self, timeout: Duration) -> Result<Option<Message>>;
    /// A type-wide drop-in systemd lists on our unit (drop_in rule),
    /// checked as a file under the trusted root.
    fn shared_drop_in(&self, path: &str) -> Result<()>;
}
pub(super) struct Link(pub Instant, pub Channel);
impl Port for Link {
    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }
    fn wait(&self, pace: Duration) {
        std::thread::sleep(pace)
    }
    fn send(&self, m: Message) -> Result<u32> {
        self.1.send(m).map_err(|_| BAD)
    }
    fn receive(&self, timeout: Duration) -> Result<Option<Message>> {
        self.1.blocking_pop_message(timeout).map_err(|_| BAD)
    }
    fn shared_drop_in(&self, path: &str) -> Result<()> {
        crate::local::shared_drop_in(path)
    }
}
#[derive(PartialEq, Eq)]
pub(super) struct Identity {
    id: String,
    manager: String,
    pub mm: String,
    pub pid: u32,
}
fn unique(name: &str) -> bool {
    name.strip_prefix(":1.").is_some_and(|s| {
        !s.is_empty()
            && s.len() <= 10
            && (s == "0" || !s.starts_with('0'))
            && s.bytes().all(|b| b.is_ascii_digit())
            && s.parse::<u32>().is_ok()
    })
}
pub(super) fn one<T: Arg + for<'a> Get<'a>>(message: &Message) -> Result<T> {
    let mut args = message.iter_init();
    need(
        args.arg_type() != ArgType::Invalid && args.signature() == T::signature() && !args.next(),
        BAD,
    )?;
    message.read1::<T>().map_err(|_| BAD)
}

pub(super) struct Bus<P> {
    port: P,
    local: String,
    acquired: Option<String>,
}
impl<P: Port> Bus<P> {
    pub fn open(port: P) -> Result<Self> {
        let mut bus = Self {
            port,
            local: String::new(),
            acquired: None,
        };
        let hello = bus.driver("Hello", None)?;
        let local: String = one(&hello)?;
        need(
            unique(&local) && hello.destination().as_deref() == Some(&*local),
            BAD,
        )?;
        bus.local = local;
        let filter =
            format!("type='signal',sender='{DRIVER}',interface='{DRIVER}',path='{DRIVER_PATH}'");
        for name in [SYSTEMD, MM, OFONO] {
            let rule = format!("{filter},member='NameOwnerChanged',arg0='{name}'");
            let reply = bus.driver("AddMatch", Some(&rule))?;
            need(reply.iter_init().arg_type() == ArgType::Invalid, BAD)?;
        }
        let local = bus.local.clone();
        need(
            bus.query::<u32>("GetConnectionUnixUser", Some(&local))? == 0,
            BAD,
        )?;
        bus.drain()?;
        Ok(bus)
    }
    fn signal(&mut self, m: &Message) -> Result<()> {
        need(
            self.acquired.is_none()
                && m.msg_type() == MessageType::Signal
                && m.sender().as_deref() == Some(DRIVER)
                && m.path().as_deref() == Some(DRIVER_PATH)
                && m.interface().as_deref() == Some(DRIVER)
                && m.member().as_deref() == Some("NameAcquired"),
            CHANGED,
        )?;
        let name: String = one(m)?;
        need(
            unique(&name) && m.destination().as_deref() == Some(&*name),
            CHANGED,
        )?;
        self.acquired = Some(name);
        Ok(())
    }
    fn drain(&mut self) -> Result<()> {
        while let Some(m) = self.port.receive(Duration::ZERO)? {
            self.signal(&m)?
        }
        need(
            self.acquired.as_deref() == Some(self.local.as_str()),
            CHANGED,
        )
    }
    pub fn pause(&mut self) -> Result<()> {
        need(self.port.elapsed() < TIME - SAMPLE, TIMEOUT)?;
        self.port.wait(SAMPLE);
        self.drain()
    }
    /// Return authenticated MethodReturn or Error. Only the authority
    /// reader may interpret the specific initial WrongState error.
    pub fn exchange(&mut self, dest: &str, mut req: Message) -> Result<Message> {
        let now = self.port.elapsed();
        need(now < TIME, TIMEOUT)?;
        let stop = TIME.min(now + PER_CALL);
        req.set_auto_start(false);
        let serial = self.port.send(req)?;
        need(serial != 0, BAD)?;
        loop {
            let left = stop.saturating_sub(self.port.elapsed());
            need(!left.is_zero(), TIMEOUT)?;
            let Some(answer) = self.port.receive(left)? else {
                continue;
            };
            need(self.port.elapsed() < stop, TIMEOUT)?;
            if answer.msg_type() == MessageType::Signal {
                self.signal(&answer)?;
                continue;
            }
            need(
                matches!(
                    answer.msg_type(),
                    MessageType::MethodReturn | MessageType::Error
                ) && answer.get_reply_serial() == Some(serial)
                    && answer.sender().as_deref() == Some(dest)
                    && (self.local.is_empty()
                        || answer.destination().as_deref() == Some(&*self.local)),
                BAD,
            )?;
            return Ok(answer);
        }
    }
    pub fn call(&mut self, dest: &str, m: Message) -> Result<Message> {
        let reply = self.exchange(dest, m)?;
        need(reply.msg_type() == MessageType::MethodReturn, BAD)?;
        Ok(reply)
    }
    fn driver(&mut self, method: &'static str, arg: Option<&str>) -> Result<Message> {
        let m = Message::new_method_call(DRIVER, DRIVER_PATH, DRIVER, method).map_err(|_| BAD)?;
        self.call(
            DRIVER,
            match arg {
                Some(v) => m.append1(v),
                None => m,
            },
        )
    }
    fn query<T: Arg + for<'a> Get<'a>>(
        &mut self,
        method: &'static str,
        arg: Option<&str>,
    ) -> Result<T> {
        one(&self.driver(method, arg)?)
    }
    fn peer(&mut self, name: &str) -> Result<(String, u32)> {
        let owner: String = self.query("GetNameOwner", Some(name))?;
        need(unique(&owner) && owner != self.local, BAD)?;
        let pid = self.query("GetConnectionUnixProcessID", Some(&owner))?;
        let uid: u32 = self.query("GetConnectionUnixUser", Some(&owner))?;
        need(uid == 0, BAD)?;
        Ok((owner, pid))
    }
    pub fn identity(&mut self) -> Result<Identity> {
        let id: String = self.query("GetId", None)?;
        need(
            id.len() == 32
                && id.bytes().all(|b| b.is_ascii_hexdigit())
                && id.bytes().any(|b| b != b'0'),
            BAD,
        )?;
        need(!self.query::<bool>("NameHasOwner", Some(OFONO))?, BUSY)?;
        let names: Vec<String> = self.query("ListActivatableNames", None)?;
        need(!names.iter().any(|s| s == OFONO), BUSY)?;
        let (manager, pid) = self.peer(SYSTEMD)?;
        need(pid == 1, BAD)?;
        let (mm, pid) = self.peer(MM)?;
        need(mm != manager && pid > 1 && pid != u32::MAX, BAD)?;
        Ok(Identity {
            id,
            manager,
            mm,
            pid,
        })
    }
    pub fn finish(&mut self, expected: &Identity) -> Result<()> {
        need(self.query::<String>("GetId", None)? == expected.id, CHANGED)?;
        self.drain()?;
        need(self.port.elapsed() < TIME, TIMEOUT)
    }
    pub fn property<T: Arg + for<'a> Get<'a>>(
        &mut self,
        owner: &str,
        path: &str,
        iface: &str,
        key: &str,
    ) -> Result<T> {
        let m = Message::new_method_call(owner, path, PROPS, "Get")
            .map_err(|_| BAD)?
            .append2(iface, key);
        let reply = self.call(owner, m)?;
        let mut inner = reply.iter_init().recurse(ArgType::Variant).ok_or(BAD)?;
        need(
            inner.arg_type() != ArgType::Invalid && inner.signature() == T::signature(),
            BAD,
        )?;
        let Variant(value) = one::<Variant<T>>(&reply)?;
        Ok(value)
    }
    /// Our own drop-ins exactly; a distribution's type-wide ones only as
    /// verified files.
    fn drop_ins(&self, paths: &[String], ours: &[&str]) -> Result<()> {
        for path in drop_in::split(paths, ours).ok_or(BAD)? {
            self.port.shared_drop_in(path)?;
        }
        Ok(())
    }
    fn unit(&mut self, dest: &str, name: &str, path: &str) -> Result<()> {
        let m = Message::new_method_call(
            dest,
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
            "GetUnit",
        )
        .map_err(|_| BAD)?
        .append1(name);
        let p: Path<'static> = one(&self.call(dest, m)?)?;
        need(&*p == path, BAD)
    }
    pub fn service(&mut self, id: &Identity) -> Result<()> {
        let dest = id.manager.as_str();
        self.unit(dest, "a22x-modemd.service", UNIT_PATH)?;
        for (iface, key, expected) in [
            (UNIT, "Id", "a22x-modemd.service"),
            (UNIT, "LoadState", "loaded"),
            (UNIT, "ActiveState", "active"),
            (UNIT, "FragmentPath", FRAGMENT),
            (SERVICE, "Type", "dbus"),
            (SERVICE, "BusName", MM),
            (SERVICE, "Restart", "on-failure"),
        ] {
            need(
                self.property::<String>(dest, UNIT_PATH, iface, key)? == expected,
                BAD,
            )?;
        }
        let dirs: Vec<String> = self.property(dest, UNIT_PATH, UNIT, "DropInPaths")?;
        self.drop_ins(&dirs, &[DROP_IN])?;
        for (key, value) in [("MainPID", id.pid), ("ControlPID", 0)] {
            need(
                self.property::<u32>(dest, UNIT_PATH, SERVICE, key)? == value,
                BAD,
            )?;
        }
        let start: Vec<Exec> = self.property(dest, UNIT_PATH, SERVICE, "ExecStart")?;
        let post: Vec<Exec> = self.property(dest, UNIT_PATH, SERVICE, "ExecStartPost")?;
        need(
            matches!(start.as_slice(),[cmd] if cmd.0==LAUNCH && cmd.1==[LAUNCH] && !cmd.2)
                && post.is_empty(),
            BAD,
        )
    }
}
