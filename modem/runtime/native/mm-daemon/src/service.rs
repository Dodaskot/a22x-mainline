//! Single dispatch loop. All views are derived from the same committed sample.
use crate::{
    bus::*,
    mm_properties,
    source::{Lines, Radio},
    Result,
};
use a22x_telephony::{
    backend::Backend,
    subscription::{Binding, Line, LineState, Slot},
};
use dbus::{blocking::Connection, channel::Sender, Message, MessageType, MethodErr};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::time::Duration;

type Bound = HashMap<ObjectPath, (ObjectPath, u32, u64, u32)>;
type Children = HashMap<ObjectPath, (u32, u64, bool)>;

pub struct Manager<'a> {
    connection: &'a Connection,
    uid: u32,
    radios: Lines,
    backend: Backend,
}

impl<'a> Manager<'a> {
    pub fn new(connection: &'a Connection, uid: u32) -> Result<Self> {
        let serial = connection
            .unique_name()
            .strip_prefix(":1.")
            .ok_or("instance")?
            .parse::<u32>()?;
        let epoch = serial
            .checked_add(1)
            .and_then(NonZeroU32::new)
            .ok_or("epoch")?;
        Ok(Self {
            connection,
            uid,
            radios: [None; 2],
            backend: Backend::new(epoch),
        })
    }
    fn send(&self, m: Message) -> Result<()> {
        self.connection.send(m).map_err(|_| "bus disconnected")?;
        Ok(())
    }
    fn visible(&self) -> impl Iterator<Item = (Slot, Radio)> + '_ {
        Slot::ALL
            .into_iter()
            .filter_map(|s| Some((s, self.radios[s as usize]?)))
    }
    pub fn sensitive(m: &Message) -> bool {
        m.msg_type() == MessageType::MethodCall
            && matches!(
                m.interface().as_deref(),
                Some(EXT | VOICE | MESSAGING | CALL | SMS | USSD)
            )
    }

    fn announce(
        &self,
        slot: Slot,
        old: Option<Radio>,
        new: Option<Radio>,
        replaced: bool,
    ) -> Result<()> {
        if replaced {
            if let Some(previous) = old {
                let interfaces = device(slot, previous).into_keys().collect::<Vec<_>>();
                self.send(signal(ROOT, OM, "InterfacesRemoved").append2(modem(slot), interfaces))?;
            }
            if let Some(current) = new {
                self.send(
                    signal(ROOT, OM, "InterfacesAdded").append2(modem(slot), device(slot, current)),
                )?;
            }
            return Ok(());
        }
        let (Some(a), Some(b)) = (old, new) else {
            return Ok(());
        };
        let changes = |interface: &str, fields: Props| -> Result<()> {
            if !fields.is_empty() {
                self.send(signal(&modem(slot), PROPS, "PropertiesChanged").append3(
                    interface,
                    fields,
                    Vec::<String>::new(),
                ))?;
            }
            Ok(())
        };
        let mut fields = Props::new();
        if a.state() != b.state() {
            fields.insert("State".into(), value(b.state()));
        }
        if a.unlock != b.unlock {
            fields.insert("UnlockRequired".into(), value(b.unlock));
        }
        if a.access != b.access {
            fields.insert("AccessTechnologies".into(), value(b.access));
        }
        if a.quality != b.quality {
            fields.insert("SignalQuality".into(), value(b.quality));
        }
        changes(MODEM, fields)?;
        let mut fields = Props::new();
        if a.registration != b.registration {
            fields.insert("RegistrationState".into(), value(b.registration));
        }
        if a.packet != b.packet {
            fields.insert("PacketServiceState".into(), value(b.packet));
        }
        changes(REG, fields)?;
        if a.state() != b.state() {
            self.send(signal(&modem(slot), MODEM, "StateChanged").append3(
                a.state(),
                b.state(),
                0u32,
            ))?;
        }
        Ok(())
    }

    pub fn update(&mut self, lines: Lines, notify: bool) -> Result<()> {
        let previous = self.radios;
        if previous == lines {
            return Ok(());
        }
        let mut replaced = [false; 2];
        for slot in Slot::ALL {
            let i = slot as usize;
            if previous[i] == lines[i] {
                continue;
            }
            let prior = self.backend.line(slot);
            let fresh = lines[i].map(|r| r.owner) != previous[i].map(|r| r.owner);
            replaced[i] = fresh;
            let generation = prior
                .owner
                .generation
                .checked_add(u64::from(fresh))
                .ok_or("epoch exhausted")?;
            self.backend
                .update_line(Line {
                    owner: Binding { slot, generation },
                    state: lines[i].map_or(LineState::Absent, |r| r.status),
                })
                .map_err(|_| "unconfirmed transition")?;
        }
        self.radios = lines;
        self.backend.drain().for_each(drop);
        if notify {
            for slot in Slot::ALL {
                let i = slot as usize;
                if previous[i] != lines[i] {
                    self.announce(slot, previous[i], lines[i], replaced[i])?;
                }
            }
            if replaced.contains(&true) {
                self.send(signal(ROOT, EXT, "Changed"))?;
            }
        }
        Ok(())
    }

    fn managed(&self) -> Managed {
        self.visible()
            .map(|(slot, info)| (modem(slot), device(slot, info)))
            .collect()
    }
    fn snapshot(&self) -> (Bound, Children) {
        let bindings = self
            .visible()
            .filter(|(_, r)| r.status.unlocked())
            .map(|(slot, _)| {
                let binding = self.backend.line(slot).owner;
                (
                    modem(slot),
                    (
                        sim(slot),
                        u32::from(slot.number()),
                        binding.generation,
                        0u32,
                    ),
                )
            })
            .collect();
        (bindings, Children::new())
    }

    fn allowed(&self, request: &Message, mutating: bool) -> bool {
        let Some(sender) = request.sender().filter(|name| name.starts_with(':')) else {
            return false;
        };
        let proxy = self
            .connection
            .with_proxy(DBUS, DBUS_PATH, Duration::from_millis(800));
        let Ok((uid,)) =
            proxy.method_call::<(u32,), _, _, _>(DBUS, "GetConnectionUnixUser", (&*sender,))
        else {
            return false;
        };
        if uid != self.uid {
            return false;
        }
        if !mutating {
            return true;
        }
        let Ok((owner,)) = proxy.method_call::<(String,), _, _, _>(DBUS, "GetNameOwner", (OFONO,))
        else {
            return false;
        };
        owner == *sender
    }

    fn discover(&self, path: &str) -> std::result::Result<(Interfaces, Vec<String>), MethodErr> {
        if path == ROOT {
            return Ok((root(), vec!["Modem".into(), "SIM".into()]));
        }
        for (slot, info) in self.visible() {
            if path == &*modem(slot) {
                return Ok((device(slot, info), vec![]));
            }
            if path == &*sim(slot) {
                return Ok((card(slot), vec![]));
            }
        }
        if matches!(path.strip_prefix(ROOT), Some("/Modem" | "/SIM")) {
            return Ok((
                Interfaces::new(),
                self.visible()
                    .map(|(slot, _)| (slot.number() - 1).to_string())
                    .collect(),
            ));
        }
        Err(MethodErr::no_path(&ObjectPath::from(path.to_owned())))
    }

    fn reply(&mut self, request: &Message) -> Reply {
        let path = request.path().ok_or_else(invalid)?;
        let iface = request.interface().ok_or_else(invalid)?;
        let member = request.member().ok_or_else(invalid)?;
        let (mut fields, children) = self.discover(&path)?;
        if !fields.is_empty() {
            fields.insert(PROPS.into(), Props::new());
        }
        fields.insert(INTROSPECT.into(), Props::new());
        fields.insert(PEER.into(), Props::new());
        if !fields.contains_key(&*iface) {
            return Err(MethodErr::no_interface(&*iface));
        }
        validate_with(request, &iface, &member, methods)?;
        if &*iface == EXT && !self.allowed(request, &*member == "Invoke") {
            return Err(failure("Unauthorized"));
        }
        let ret = request.method_return();
        match (&*iface, &*member) {
            (INTROSPECT, "Introspect") => {
                Ok(ret.append1(describe(&fields, &children, methods, signals)))
            }
            (PEER, "Ping") => Ok(ret),
            (PROPS, _) => mm_properties::property(request, &member, fields),
            (OM, "GetManagedObjects") => Ok(ret.append1(self.managed())),
            (EXT, "GetSnapshot") => {
                let (lines, objects) = self.snapshot();
                Ok(ret.append3(1u32, lines, objects))
            }
            (SIMPLE, "GetStatus") => {
                Ok(ret.append1(mm_properties::simple_status(fields).map_err(|e| failure(e.mm()))?))
            }
            (MODEM, "ListBearers") => Ok(ret.append1(Vec::<ObjectPath>::new())),
            _ => Err(failure("Unsupported")),
        }
    }
    pub fn accept(&mut self, m: Message) -> Result<()> {
        if m.msg_type() == MessageType::MethodCall && !m.get_no_reply() {
            let reply = self.reply(&m).unwrap_or_else(|e| e.to_message(&m));
            self.send(reply)?;
        }
        Ok(())
    }
}
