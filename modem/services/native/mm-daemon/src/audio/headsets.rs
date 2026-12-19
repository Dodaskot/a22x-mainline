//! Optional, read-only HFP discovery on MM's existing bus. Route changes
//! still go through the ordinary voice lease and its acknowledgement.
use a22x_audio_core::{hands_free, HFP_PROBE_MS, HFP_RESCAN_NS};
use dbus::{
    arg::{ArgType, Iter},
    channel::Sender,
    strings::BusName,
    Message, MessageType,
};

#[cfg(test)]
#[path = "headsets_tests.rs"]
mod tests;

const BUS: &str = "org.freedesktop.DBus";
const BLUEZ: &str = "org.bluez";
const MANAGER: &str = "org.freedesktop.DBus.ObjectManager";

fn device(mut props: Iter<'_>) -> Option<bool> {
    let (mut connected, mut hf) = (None, None);
    while let Some(mut item) = props.recurse(ArgType::DictEntry) {
        match item.read::<&str>().ok()? {
            "Connected" => {
                let value = item.recurse(ArgType::Variant)?.get::<bool>()?;
                if connected.replace(value).is_some() {
                    return None;
                }
            }
            "UUIDs" => {
                let mut value = item.recurse(ArgType::Variant)?;
                if &*value.signature() != "as" || hf.is_some() {
                    return None;
                }
                let mut list = value.recurse(ArgType::Array)?;
                let mut found = false;
                while let Some(role) = list.get::<&str>() {
                    found |= hands_free(true, &[role]);
                    list.next();
                }
                hf = Some(found);
            }
            _ => (),
        }
        props.next();
    }
    Some(connected == Some(true) && hf == Some(true))
}

// Never collect paths, addresses, names or arbitrary variants. Connected
// and the HF UUID must occur on the same Device1 interface.
fn hfp_headset_connected(reply: &Message) -> Option<bool> {
    let mut args = reply.iter_init();
    if args.arg_type() != ArgType::Array || &*args.signature() != "a{oa{sa{sv}}}" {
        return None;
    }
    let mut graph = args.recurse(ArgType::Array)?;
    if args.next() {
        return None;
    }
    let mut found = false;
    while let Some(mut object) = graph.recurse(ArgType::DictEntry) {
        object.next(); // object path
        let mut ifaces = object.recurse(ArgType::Array)?;
        let mut seen = false;
        while let Some(mut interface) = ifaces.recurse(ArgType::DictEntry) {
            if interface.read::<&str>().ok()? == "org.bluez.Device1" {
                if seen {
                    return None;
                }
                seen = true;
                found |= device(interface.recurse(ArgType::Array)?)?;
            }
            ifaces.next();
        }
        graph.next();
    }
    Some(found)
}

fn send(bus: &impl Sender, mut request: Message) -> Option<u32> {
    request.set_auto_start(false);
    bus.send(request).ok().filter(|s| *s != 0)
}

fn owner_request(bus: &impl Sender) -> Option<u32> {
    let request =
        Message::new_method_call(BUS, "/org/freedesktop/DBus", BUS, "GetNameOwner").ok()?;
    send(bus, request.append1(BLUEZ))
}

fn owner(reply: &Message) -> Option<BusName<'static>> {
    if reply.sender().as_deref() != Some(BUS) {
        return None;
    }
    let mut args = reply.iter_init();
    let name = args.read::<&str>().ok()?;
    if !name.starts_with(':') || args.arg_type() != ArgType::Invalid {
        return None;
    }
    BusName::new(name).ok().map(BusName::into_static)
}

enum Step {
    Owner,
    Graph(BusName<'static>),
    Check(BusName<'static>),
    Found,
}

struct Pending<K> {
    ticket: K,
    expires: u64,
    serial: u32,
    step: Step,
}

pub(super) struct Discovery<K> {
    pending: Option<Pending<K>>,
    next: u64,
}

impl<K: Copy + Eq> Discovery<K> {
    #[cfg(any(not(feature = "guest"), test))]
    pub(super) fn new() -> Self {
        Self {
            pending: None,
            next: 0,
        }
    }

    pub(super) fn cancel(&mut self) {
        self.pending = None;
    }

    pub(super) fn poll(&mut self, bus: &impl Sender, now: u64, current: Option<K>) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| now >= p.expires || current != Some(p.ticket))
        {
            self.cancel();
        }
        if self.pending.is_some() || now < self.next {
            return;
        }
        if let Some(ticket) = current {
            self.next = now.saturating_add(HFP_RESCAN_NS);
            self.pending = owner_request(bus).map(|serial| Pending {
                ticket,
                expires: now.saturating_add(u64::from(HFP_PROBE_MS) * 1_000_000),
                serial,
                step: Step::Owner,
            });
        }
    }

    // One deadline for owner, graph and recheck. An absent service, error,
    // expired or malformed reply cannot fail the call or choose an endpoint.
    pub(super) fn reply(&mut self, bus: &impl Sender, now: u64, msg: &Message) {
        if !matches!(
            msg.msg_type(),
            MessageType::MethodReturn | MessageType::Error
        ) || !self.pending.as_ref().is_some_and(|p| {
            !matches!(p.step, Step::Found) && msg.get_reply_serial() == Some(p.serial)
        }) {
            return;
        }
        self.pending = self.pending.take().and_then(|mut p| {
            if now >= p.expires || msg.msg_type() != MessageType::MethodReturn {
                return None;
            }
            p.step = match p.step {
                Step::Owner => {
                    let unique = owner(msg)?;
                    let request =
                        Message::new_method_call(unique.clone(), "/", MANAGER, "GetManagedObjects")
                            .ok()?;
                    p.serial = send(bus, request)?;
                    Step::Graph(unique)
                }
                Step::Graph(unique) => {
                    if msg.sender().as_deref() != Some(&*unique) || !hfp_headset_connected(msg)? {
                        return None;
                    }
                    p.serial = owner_request(bus)?;
                    Step::Check(unique)
                }
                Step::Check(unique) if owner(msg)? == unique => Step::Found,
                _ => return None,
            };
            Some(p)
        });
    }

    pub(super) fn confirmed(&mut self, now: u64, current: Option<K>) -> Option<K> {
        let p = self.pending.as_ref()?;
        if now >= p.expires || current != Some(p.ticket) {
            self.cancel();
            return None;
        }
        if matches!(p.step, Step::Found) {
            return self.pending.take().map(|p| p.ticket);
        }
        None
    }
}
