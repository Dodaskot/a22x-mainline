// SPDX-License-Identifier: GPL-2.0-or-later
//! Isolated compatibility worker. Bind both names to their unique owners,
//! subscribe before taking a snapshot, then drain changes before granting.
use crate::bus::{exact, Bus, DBUS, PROPS, ROOT};
#[cfg(feature = "native-r")]
use crate::native_r::{self, Probe, Seal, Snapshot, AUTHORITY, OTHER};
use crate::process::{parent, poll};
use crate::screen::Feed;
use crate::{invalid, stopping, Result};
use dbus::arg::{prop_cast, PropMap};
use dbus::{Message, MessageType, Path};
use std::time::{Duration, Instant};

const SENSOR: &str = "net.hadess.SensorProxy";
const OBJECT: &str = "/net/hadess/SensorProxy";
const MM: &str = "org.freedesktop.ModemManager1";
const BASE: &str = "/org/freedesktop/ModemManager1";
const MODEM: &str = "/org/freedesktop/ModemManager1/Modem/0";
const VOICE: &str = "org.freedesktop.ModemManager1.Modem.Voice";
const CALL: &str = "org.freedesktop.ModemManager1.Call";
const AUDIO: &str = "org.a22x.CallAudio";
pub(crate) const OUTPUT: &[&str] = &[
    "Speaker",
    "BluetoothRequested",
    "BluetoothActive",
    "BluetoothBlocked",
];
const TICK: Duration = Duration::from_millis(550);
const SETTLE: Duration = Duration::from_millis(45);

#[cfg(not(feature = "native-r"))]
fn single_call(calls: &[Path<'static>]) -> bool {
    let [path] = calls else { return false };
    path.strip_prefix("/org/freedesktop/ModemManager1/Call/")
        .is_some_and(|id| (1..=10).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_digit()))
}

fn relevant(kind: &str, values: &PropMap, lost: &[String], active: bool) -> bool {
    let fields: &[&str] = match kind {
        SENSOR => &["HasProximity", "ProximityNear"],
        AUDIO => OUTPUT,
        VOICE => &["Calls"],
        CALL => &["State"],
        _ => return false,
    };
    fields.iter().any(|key| {
        if lost.iter().any(|s| s == key) {
            return true;
        }
        if !values.contains_key(*key) {
            return false;
        }
        let value = prop_cast::<bool>(values, key).copied();
        !(active
            && ((kind == SENSOR && value == Some(true)) || (kind == AUDIO && value == Some(false))))
    })
}

struct Signals {
    bus: Bus,
    mm: String,
    sensor: String,
    owner_pid: u32,
    voice_pid: u32,
    #[cfg(not(feature = "native-r"))]
    modern: bool,
    #[cfg(feature = "native-r")]
    seal: Seal,
}
impl Signals {
    fn connect(bus: Bus, owner_pid: u32, modern: bool) -> Result<Self> {
        let voice_pid = parent();
        let mm = bus.owner(MM)?;
        #[cfg(feature = "native-r")]
        if !modern || !native_r::initial_owner(&bus, &mm, owner_pid)? {
            return Err(invalid("unexpected audio profile"));
        }
        let s = Self {
            mm,
            sensor: bus.owner(SENSOR)?,
            bus,
            owner_pid,
            voice_pid,
            #[cfg(not(feature = "native-r"))]
            modern,
            #[cfg(feature = "native-r")]
            seal: Seal::open(owner_pid, voice_pid)?,
        };
        s.owned()?;
        Ok(s)
    }
    fn owned(&self) -> Result<()> {
        let (pid,): (u32,) = self.bus.call(
            DBUS,
            ROOT,
            DBUS,
            "GetConnectionUnixProcessID",
            (&self.mm,),
            220,
        )?;
        if self.voice_pid <= 1
            || parent() != self.voice_pid
            || pid != self.owner_pid
            || self.bus.owner(MM)? != self.mm
            || self.bus.owner(SENSOR)? != self.sensor
        {
            return Err(invalid("proximity owner changed"));
        }
        #[cfg(feature = "native-r")]
        {
            let (uid,): (u32,) =
                self.bus
                    .call(DBUS, ROOT, DBUS, "GetConnectionUnixUser", (&self.mm,), 220)?;
            self.seal.verify(uid, pid, parent())?;
        }
        Ok(())
    }
    #[cfg(not(feature = "native-r"))]
    fn requested(&self) -> Result<bool> {
        self.owned()?;
        let calls: Vec<Path<'static>> = self.bus.property(&self.mm, MODEM, VOICE, "Calls", 220)?;
        if !single_call(&calls)
            || self
                .bus
                .property::<i32>(&self.mm, &calls[0], CALL, "State", 220)?
                != 4
        {
            return Ok(false);
        }
        for key in if self.modern { OUTPUT } else { &OUTPUT[..1] } {
            if self.bus.property::<bool>(&self.mm, BASE, AUDIO, key, 220)? {
                return Ok(false);
            }
        }
        for key in ["HasProximity", "ProximityNear"] {
            if !self
                .bus
                .property::<bool>(&self.sensor, OBJECT, SENSOR, key, 220)?
            {
                return Ok(false);
            }
        }
        self.owned()?;
        Ok(true)
    }
    #[cfg(feature = "native-r")]
    fn requested(&self) -> Result<bool> {
        native_r::requested(self)
    }
    fn subscribe(&self) -> Result<()> {
        let add = |rule: String| {
            self.bus
                .0
                .add_match_no_cb(&rule)
                .map_err(|_| invalid("proximity subscription"))
        };
        for name in [MM, SENSOR] {
            add(format!("type='signal',sender='{DBUS}',interface='{DBUS}',member='NameOwnerChanged',path='{ROOT}',arg0='{name}'"))?;
        }
        #[cfg(feature = "native-r")]
        add(format!(
            "type='signal',sender='{}',interface='{AUTHORITY}',member='Changed',path='{BASE}'",
            self.mm
        ))?;
        for (sender, path, kind) in [
            (&self.sensor, Some(OBJECT), SENSOR),
            (&self.mm, Some(BASE), AUDIO),
            (&self.mm, Some(MODEM), VOICE),
            #[cfg(feature = "native-r")]
            (&self.mm, Some(OTHER), VOICE),
            (&self.mm, None, CALL),
        ] {
            let filter = path.map_or(String::new(), |p| format!(",path='{p}'"));
            add(format!("type='signal',sender='{sender}',interface='{PROPS}',member='PropertiesChanged',arg0='{kind}'{filter}"))?;
        }
        add(format!(
            "type='signal',sender='{}',interface='{CALL}',member='StateChanged'",
            self.mm
        ))
    }
    fn claim(&self, on: bool) -> Result<()> {
        let (method, ms) = if on {
            ("ClaimProximity", 2400)
        } else {
            ("ReleaseProximity", 500)
        };
        self.bus.call(&self.sensor, OBJECT, SENSOR, method, (), ms)
    }
    fn event(&self, msg: &Message, active: bool) -> Result<bool> {
        if msg.msg_type() != MessageType::Signal {
            return Ok(false);
        }
        let (Some(sender), Some(path), Some(iface), Some(member)) =
            (msg.sender(), msg.path(), msg.interface(), msg.member())
        else {
            return Ok(false);
        };
        match (&*sender, &*iface, &*member) {
            (DBUS, DBUS, "NameOwnerChanged") if &*path == ROOT => {
                let (name, _, _): (String, String, String) = exact(msg)?;
                if matches!(name.as_str(), MM | SENSOR) {
                    return Err(invalid("proximity endpoint changed"));
                }
                Ok(false)
            }
            (s, CALL, "StateChanged") if s == self.mm => Ok(true),
            #[cfg(feature = "native-r")]
            (s, AUTHORITY, "Changed") if s == self.mm && &*path == BASE => Ok(true),
            (s, PROPS, "PropertiesChanged") if s == self.mm || s == self.sensor => {
                let (kind, values, lost): (String, PropMap, Vec<String>) = exact(msg)?;
                let valid = match kind.as_str() {
                    SENSOR => s == self.sensor && &*path == OBJECT,
                    AUDIO => s == self.mm && &*path == BASE,
                    VOICE => s == self.mm && modem_path(&path),
                    CALL => s == self.mm,
                    _ => false,
                };
                Ok(valid && relevant(&kind, &values, &lost, active))
            }
            _ => Ok(false),
        }
    }
    fn drain(&self, active: bool, timeout: Duration) -> Result<bool> {
        let channel = self.bus.0.channel();
        channel
            .read_write(Some(timeout))
            .map_err(|_| invalid("proximity connection"))?;
        let mut changed = false;
        while let Some(event) = channel.pop_message() {
            changed |= self.event(&event, active)?;
        }
        if !channel.is_connected() {
            return Err(invalid("proximity disconnected"));
        }
        Ok(changed)
    }
    fn monitor(&self, link: &mut Feed) -> Result<()> {
        self.owned()?;
        link.send(false)?;
        let mut active = false;
        let mut check = Some(Instant::now() + SETTLE);
        let mut renewal = Instant::now() + TICK;
        while !stopping() {
            let mut voice = libc::pollfd {
                fd: 0,
                events: 0,
                revents: 0,
            };
            poll(std::slice::from_mut(&mut voice), 0)?;
            if voice.revents != 0 || parent() != self.voice_pid {
                break;
            }
            link.alive()?;
            let next = check.map_or(renewal, |at: Instant| at.min(renewal));
            if self.drain(active, next.saturating_duration_since(Instant::now()))? {
                active = false;
                link.send(false)?;
                check.get_or_insert_with(|| Instant::now() + SETTLE);
            }
            let due = Instant::now() >= renewal;
            if check.is_some_and(|t| Instant::now() >= t)
                || (cfg!(feature = "native-r") && active && due)
            {
                check = None;
                #[cfg(not(feature = "native-r"))]
                let near = self.requested().unwrap_or(false);
                #[cfg(feature = "native-r")]
                let near = self.requested()?;
                // A Far, termination or owner change arriving during a
                // blocking query wins over a stale positive snapshot.
                if self.drain(false, Duration::ZERO)? {
                    check = Some(Instant::now() + SETTLE);
                    active = false;
                } else {
                    active = near && parent() == self.voice_pid && !stopping();
                }
                link.send(active)?;
            }
            if due {
                link.send(active && !stopping())?;
                renewal = Instant::now() + TICK;
            }
        }
        Ok(())
    }
}

fn modem_path(path: &str) -> bool {
    #[cfg(feature = "native-r")]
    if path == OTHER {
        return true;
    }
    path == MODEM
}

#[cfg(feature = "native-r")]
impl Probe for Signals {
    fn owned(&self) -> Result<()> {
        self.owned()
    }
    fn snapshot(&self) -> Result<Snapshot> {
        let msg = self
            .bus
            .request(&self.mm, BASE, AUTHORITY, "GetSnapshot", (), 220)?;
        Snapshot::read(&msg)
    }
    fn calls(&self, modem: &str) -> Result<Vec<Path<'static>>> {
        let reply = self
            .bus
            .request(&self.mm, modem, PROPS, "Get", (VOICE, "Calls"), 220)?;
        native_r::read_calls(&reply)
    }
    fn state(&self, call: &str) -> Result<i32> {
        self.bus.property(&self.mm, call, CALL, "State", 220)
    }
    fn audio(&self, key: &str) -> Result<bool> {
        self.bus.property(&self.mm, BASE, AUDIO, key, 220)
    }
    fn proximity(&self, key: &str) -> Result<bool> {
        self.bus.property(&self.sensor, OBJECT, SENSOR, key, 220)
    }
}

pub fn run(owner_pid: u32, modern: bool, panel: impl FnOnce() -> Result<Feed>) -> Result<()> {
    let bus = Bus::system()?;
    let s = Signals::connect(bus, owner_pid, modern)?;
    s.subscribe()?;
    let mut link = panel()?;
    s.claim(true)?;
    let result = s.monitor(&mut link);
    let _ = link.send(false);
    let _ = s.claim(false);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(feature = "native-r"))]
    use crate::tests::{private_bus, scenario};
    use dbus::arg::Variant;

    #[cfg(not(feature = "native-r"))]
    #[test]
    fn only_a_single_known_call_path_is_allowed() {
        let path = |id: &str| {
            Path::new(format!("{BASE}/Call/{id}"))
                .unwrap()
                .into_static()
        };
        assert!(single_call(&[path("1234567890")]));
        assert!(!single_call(&[path("12345678901")]));
        assert!(!single_call(&[path("x")]));
        assert!(!single_call(&[path("2"), path("3")]));
        assert!(!single_call(&[]));
    }

    #[test]
    fn changes_ignore_unrelated_properties_but_not_invalidations() {
        let mut fields = PropMap::new();
        fields.insert("Mute".to_owned(), Variant(Box::new(true)));
        assert!(!relevant(AUDIO, &fields, &[], true));
        fields.insert("Speaker".to_owned(), Variant(Box::new(false)));
        assert!(!relevant(AUDIO, &fields, &[], true));
        assert!(relevant(AUDIO, &fields, &["Speaker".to_owned()], true));
        fields.insert("Speaker".to_owned(), Variant(Box::new(0u32)));
        assert!(relevant(AUDIO, &fields, &[], true));
        fields.insert("ProximityNear".to_owned(), Variant(Box::new(true)));
        assert!(!relevant(SENSOR, &fields, &[], true));
        fields.insert("ProximityNear".to_owned(), Variant(Box::new(false)));
        assert!(relevant(SENSOR, &fields, &[], true));
    }

    #[cfg(not(feature = "native-r"))]
    #[test]
    #[ignore = "requires tests/private_bus.py with private MM and sensor owners"]
    fn private_signals() {
        let pid = std::env::var("A22X_VOICE_FIXTURE_PID")
            .unwrap()
            .parse::<u32>()
            .unwrap();
        assert!(Signals::connect(private_bus(), pid + 1, true).is_err());
        let mut s = Signals::connect(private_bus(), pid, true).unwrap();
        s.subscribe().unwrap();
        s.claim(true).unwrap();
        scenario(&s.bus, "home");
        assert!(s.requested().unwrap());
        for case in [
            "far",
            "no-sensor",
            "empty",
            "simultaneous",
            "unknown",
            "inactive-call",
            "speaker",
            "requested",
            "bluetooth",
            "blocked",
        ] {
            scenario(&s.bus, case);
            assert!(!s.requested().unwrap(), "unexpected grant {case}");
        }
        scenario(&s.bus, "malformed-state");
        assert!(s.requested().is_err());
        scenario(&s.bus, "malformed-speaker");
        assert!(s.requested().is_err());
        s.modern = false;
        scenario(&s.bus, "bluetooth");
        assert!(s.requested().unwrap());
        s.modern = true;
        scenario(&s.bus, "home");
        s.drain(true, Duration::ZERO).unwrap();
        scenario(&s.bus, "unrelated");
        assert!(!s.drain(true, Duration::from_millis(10)).unwrap());
        for case in ["invalidate", "emit-speaker", "emit-far", "emit-state"] {
            scenario(&s.bus, case);
            assert!(
                s.drain(true, Duration::from_millis(30)).unwrap(),
                "missed {case}"
            );
        }
        scenario(&s.bus, "stale-near");
        assert!(s.requested().unwrap());
        assert!(
            s.drain(false, Duration::ZERO).unwrap(),
            "queued Far must win"
        );
        s.claim(false).unwrap();
        scenario(&s.bus, "replace-sensor");
        assert!(s.drain(true, Duration::from_millis(30)).is_err());
        assert!(s.owned().is_err());
    }
}
