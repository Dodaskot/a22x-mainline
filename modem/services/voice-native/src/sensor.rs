// SPDX-License-Identifier: GPL-2.0-or-later
//! Isolated screen worker. Bind both names to their unique owners,
//! subscribe before taking a snapshot, then drain changes before granting.
//!
//! "Near" alone is not an ear. The sensor must have read "far" at least once
//! in this voice session, so a covered or stuck sensor never darkens the
//! screen. Phosh applies the same rule to its own black layer.
use crate::bus::{exact, Bus, DBUS, PROPS, ROOT};
use crate::native_r::{self, Probe, Snapshot, AUTHORITY, OTHER};
use crate::owner::Owner;
use crate::process::{parent, poll};
use crate::screen::Feed;
use crate::{invalid, stopping, Result};
use dbus::arg::{prop_cast, PropMap};
use dbus::{Message, MessageType, Path};
use std::cell::Cell;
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
/// Changes arrive as signals. This full check while near is a backstop.
const VERIFY: Duration = Duration::from_millis(1500);
/// The service answers nobody while it closes a call or waits for the modem.
const RETRY: Duration = Duration::from_millis(500);

/// What a sensor message says about "far": seen, or no longer known.
fn far(values: &PropMap, lost: &[String]) -> Option<bool> {
    let read = |key| prop_cast::<bool>(values, key).copied();
    let near = read("ProximityNear");
    if values.contains_key("HasProximity") {
        // The device came or went. Its first value counts only if it is far.
        return Some(read("HasProximity") == Some(true) && near == Some(false));
    }
    if lost.iter().any(|s| s == "HasProximity") {
        return Some(false);
    }
    (near == Some(false)).then_some(true)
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
    owner: Owner,
    far: Cell<bool>,
    near: Cell<bool>,
    /// A far reading that the panel writer has not been told about.
    news: Cell<bool>,
}
impl Signals {
    fn connect(bus: Bus, owner_pid: u32, voice_pid: u32) -> Result<Self> {
        let s = Self {
            mm: bus.owner(MM)?,
            sensor: bus.owner(SENSOR)?,
            bus,
            owner_pid,
            voice_pid,
            owner: Owner::open(owner_pid, voice_pid)?,
            far: Cell::new(false),
            near: Cell::new(false),
            news: Cell::new(false),
        };
        s.owned()?;
        Ok(s)
    }
    fn owned(&self) -> Result<()> {
        let ask = |method| {
            self.bus
                .call::<_, (u32,)>(DBUS, ROOT, DBUS, method, (&self.mm,), 220)
        };
        let (pid,) = ask("GetConnectionUnixProcessID")?;
        let (uid,) = ask("GetConnectionUnixUser")?;
        if pid != self.owner_pid
            || parent() != self.voice_pid
            || self.bus.owner(MM)? != self.mm
            || self.bus.owner(SENSOR)? != self.sensor
        {
            return Err(invalid("proximity owner changed"));
        }
        self.owner.verify(uid, pid, self.voice_pid)
    }
    fn note(&self, far: bool) {
        self.far.set(far);
        self.news.set(far);
    }
    /// Our claim returns after a fresh reading, so this value is current.
    fn first_reading(&self) -> Result<()> {
        let near = self.proximity("ProximityNear")?;
        self.near.set(near);
        if self.proximity("HasProximity")? && !near {
            self.note(true);
        }
        Ok(())
    }
    fn requested(&self) -> Result<bool> {
        if !self.far.get() {
            self.owned()?;
            return Ok(false);
        }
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
        add(format!(
            "type='signal',sender='{}',interface='{AUTHORITY}',member='Changed',path='{BASE}'",
            self.mm
        ))?;
        for (sender, path, kind) in [
            (&self.sensor, Some(OBJECT), SENSOR),
            (&self.mm, Some(BASE), AUDIO),
            (&self.mm, Some(MODEM), VOICE),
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
            (s, AUTHORITY, "Changed") if s == self.mm && &*path == BASE => Ok(true),
            (s, PROPS, "PropertiesChanged") if s == self.mm || s == self.sensor => {
                let (kind, values, lost): (String, PropMap, Vec<String>) = exact(msg)?;
                let valid = match kind.as_str() {
                    SENSOR => s == self.sensor && &*path == OBJECT,
                    AUDIO => s == self.mm && &*path == BASE,
                    VOICE => s == self.mm && matches!(&*path, MODEM | OTHER),
                    CALL => s == self.mm,
                    _ => false,
                };
                if valid && kind == SENSOR {
                    if let Some(near) = prop_cast::<bool>(&values, "ProximityNear") {
                        self.near.set(*near);
                    }
                    if let Some(seen) = far(&values, &lost) {
                        self.note(seen);
                    }
                }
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
    /// Pass a revocation on. A far reading also ends a dismissal by the user.
    fn revoke(&self, link: &mut Feed) -> Result<()> {
        if self.news.take() {
            link.far()
        } else {
            link.send(false)
        }
    }
    fn voice_gone(&self) -> Result<bool> {
        let mut voice = libc::pollfd {
            fd: 0,
            events: 0,
            revents: 0,
        };
        poll(std::slice::from_mut(&mut voice), 0)?;
        Ok(voice.revents != 0 || parent() != self.voice_pid)
    }
    fn monitor(&self, link: &mut Feed) -> Result<()> {
        self.owned()?;
        // Without this reading only a later far message can start the rule.
        let _ = self.first_reading();
        self.revoke(link)?;
        let mut active = false;
        // False while the last check got no answer. The lease then runs out.
        let mut confirmed = false;
        let mut check = Some(Instant::now() + SETTLE);
        let mut renewal = Instant::now() + TICK;
        while !stopping() {
            if self.voice_gone()? {
                break;
            }
            link.alive()?;
            let next = check.map_or(renewal, |at: Instant| at.min(renewal));
            if self.drain(active, next.saturating_duration_since(Instant::now()))? {
                active = false;
                self.revoke(link)?;
                check = Some(Instant::now() + SETTLE);
            }
            if check.is_some_and(|t| Instant::now() >= t) {
                let answer = self.requested();
                // A Far, termination or owner change arriving during a
                // blocking query wins over a stale positive snapshot.
                if self.drain(false, Duration::ZERO)? {
                    active = false;
                    self.revoke(link)?;
                    check = Some(Instant::now() + SETTLE);
                } else if let Ok(near) = answer {
                    active = near && parent() == self.voice_pid && !stopping();
                    confirmed = active;
                    link.send(active)?;
                    // Not every reason to refuse ends with a signal.
                    let again = self.far.get() && self.near.get();
                    check = again.then(|| Instant::now() + VERIFY);
                } else {
                    // A changed owner is final, a late answer is not.
                    self.owned()?;
                    confirmed = false;
                    check = Some(Instant::now() + RETRY);
                }
            }
            if Instant::now() >= renewal {
                if active && confirmed && !stopping() {
                    link.send(true)?;
                }
                renewal = Instant::now() + TICK;
            }
        }
        Ok(())
    }
}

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

pub fn run(owner_pid: u32, panel: impl FnOnce() -> Result<Feed>) -> Result<()> {
    let s = Signals::connect(Bus::system()?, owner_pid, parent())?;
    s.subscribe()?;
    let mut link = panel()?;
    s.claim(true)?;
    // The panel helper watches the same voice and can leave a moment earlier.
    // That is the end of the call and no failure.
    let result = match s.monitor(&mut link) {
        Err(_) if s.voice_gone().unwrap_or(false) => Ok(()),
        result => result,
    };
    let _ = link.send(false);
    let _ = s.claim(false);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{private_bus, scenario};
    use dbus::arg::Variant;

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

    #[test]
    fn only_a_real_far_reading_starts_the_rule() {
        let map = |fields: &[(&str, bool)]| {
            let mut out = PropMap::new();
            for (key, value) in fields {
                out.insert((*key).to_owned(), Variant(Box::new(*value)));
            }
            out
        };
        let near = "ProximityNear";
        let has = "HasProximity";
        assert_eq!(far(&map(&[(near, false)]), &[]), Some(true));
        assert_eq!(far(&map(&[(near, true)]), &[]), None);
        assert_eq!(far(&map(&[]), &[near.to_owned()]), None);
        // The device vanished, or came back already covered.
        assert_eq!(far(&map(&[]), &[has.to_owned()]), Some(false));
        assert_eq!(far(&map(&[(has, false)]), &[]), Some(false));
        assert_eq!(far(&map(&[(has, true), (near, true)]), &[]), Some(false));
        assert_eq!(far(&map(&[(has, true)]), &[]), Some(false));
        assert_eq!(far(&map(&[(has, true), (near, false)]), &[]), Some(true));
        let mut odd = PropMap::new();
        odd.insert(near.to_owned(), Variant(Box::new(0_u32)));
        assert_eq!(far(&odd, &[]), None);
    }

    #[test]
    #[ignore = "requires tests/private_bus.py with private MM and sensor owners"]
    fn private_signals() {
        // The fixture is the service, its shell child stands for the voice
        // process, and this harness for the worker.
        let pid = std::env::var("A22X_VOICE_FIXTURE_PID")
            .unwrap()
            .parse::<u32>()
            .unwrap();
        assert_ne!(parent(), pid);
        assert!(Signals::connect(private_bus(), pid + 1, parent()).is_err());
        assert!(Signals::connect(private_bus(), pid, pid).is_err());
        let s = Signals::connect(private_bus(), pid, parent()).unwrap();
        s.subscribe().unwrap();
        scenario(&s.bus, "home");
        s.claim(true).unwrap();
        s.first_reading().unwrap();
        assert!(!s.far.get() && s.near.get());
        assert!(!s.requested().unwrap(), "near from the start is no ear");
        scenario(&s.bus, "emit-far");
        assert!(s.drain(true, Duration::from_millis(30)).unwrap());
        assert!(s.far.get() && s.news.take());
        for case in ["home", "second-sim", "old-call", "sms-uncertain"] {
            scenario(&s.bus, case);
            assert!(s.requested().unwrap(), "missing grant {case}");
        }
        for case in [
            "far",
            "no-sensor",
            "empty",
            "simultaneous",
            "waiting",
            "other-sim-waiting",
            "ringing",
            "dialing",
            "held",
            "pending",
            "roster",
            "inactive-call",
            "speaker",
            "requested",
            "bluetooth",
            "blocked",
        ] {
            scenario(&s.bus, case);
            assert!(!s.requested().unwrap(), "unexpected grant {case}");
        }
        for case in ["malformed-state", "malformed-speaker", "malformed-snapshot"] {
            scenario(&s.bus, case);
            assert!(s.requested().is_err(), "accepted {case}");
        }
        scenario(&s.bus, "home");
        s.drain(true, Duration::ZERO).unwrap();
        scenario(&s.bus, "unrelated");
        assert!(!s.drain(true, Duration::from_millis(10)).unwrap());
        for case in [
            "invalidate",
            "emit-speaker",
            "emit-far",
            "emit-state",
            "emit-changed",
            "emit-other-sim",
        ] {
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
        scenario(&s.bus, "covered-device");
        assert!(s.drain(false, Duration::from_millis(30)).unwrap());
        assert!(!s.far.get() && !s.requested().unwrap());
        s.claim(false).unwrap();
        scenario(&s.bus, "replace-sensor");
        assert!(s.drain(true, Duration::from_millis(30)).is_err());
        assert!(s.owned().is_err());
    }
}
