//! Read-only side of the MM authority, shared with the one-shot observer.
//! This module has no mutating D-Bus methods, name claims or endpoint fallback.
use super::{
    contract::*,
    ownership::{self, Peer},
    Fail, Result,
};
use a22x_telephony::subscription::{Binding, Slot};
use dbus::arg::{ArgType, Variant};
use dbus::{blocking::Connection, Message};
use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

pub(super) const EXT: &str = "org.a22x.ModemAuthority1";
pub(super) const DBUS: &str = "org.freedesktop.DBus";
pub(super) const DBUS_PATH: &str = "/org/freedesktop/DBus";
pub(super) const WAIT: Duration = Duration::from_secs(2);
pub(super) const MAX_CHILDREN: usize = 4096;
pub(super) const VOICE_AVAILABLE: u32 = 1;
pub(super) const SMS_AVAILABLE: u32 = 2;
pub(super) const USSD_AVAILABLE: u32 = 4;
pub(super) const USSD_BOUND: u32 = 8;
pub(super) const SMS_BUSY: u32 = 16;
pub(super) const SMS_UNCERTAIN: u32 = 32;
pub(super) const RELEASE_AFTER_ANSWER: u32 = 64;
pub(super) const KNOWN_FLAGS: u32 = 127;

pub(super) type Lines = HashMap<ObjectPath, (ObjectPath, u32, u64, u32)>;
pub(super) type Children = HashMap<ObjectPath, (u32, u64, bool)>;
pub(super) fn uid(bus: &Connection, name: &str) -> Result<u32> {
    let proxy = bus.with_proxy(DBUS, DBUS_PATH, WAIT);
    let (uid,): (u32,) = proxy
        .method_call(DBUS, "GetConnectionUnixUser", (name,))
        .map_err(|_| Fail::Owner)?;
    Ok(uid)
}

pub(super) fn connect(socket: &str) -> Result<(Connection, u32)> {
    use std::{
        os::unix::fs::{FileTypeExt, MetadataExt},
        path::Path,
    };
    let local = std::fs::metadata("/proc/self")
        .map_err(|_| Fail::Owner)?
        .uid();
    let address = if socket == "/run/dbus/system_bus_socket" {
        if local != 0 {
            return Err(Fail::Owner);
        }
        let info = Path::new(socket)
            .symlink_metadata()
            .map_err(|_| Fail::Bus)?;
        if !info.file_type().is_socket() || info.uid() != 0 {
            return Err(Fail::Owner);
        }
        format!("unix:path={socket}")
    } else {
        let selected = ownership::private_address(socket).map_err(|_| Fail::Usage)?;
        for path in [
            Path::new(socket),
            Path::new(socket).parent().ok_or(Fail::Usage)?,
        ] {
            if path.symlink_metadata().map_err(|_| Fail::Bus)?.uid() != local {
                return Err(Fail::Owner);
            }
        }
        selected
    };
    let connection = Connection::new_address(&address).map_err(|_| Fail::Bus)?;
    Ok((connection, local))
}
pub(super) fn binding(slot: u32, generation: u64) -> Result<Binding> {
    let slot = u8::try_from(slot)
        .ok()
        .and_then(|n| Slot::try_from(n).ok())
        .ok_or(Fail::Shape)?;
    if generation == 0 {
        return Err(Fail::Shape);
    }
    Ok(Binding { slot, generation })
}

fn valid_path(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|tail| !tail.is_empty() && !tail.contains('/'))
}

fn validate(lines: &Lines, children: &Children) -> Result<()> {
    if lines.len() > 2 || children.len() > MAX_CHILDREN {
        return Err(Fail::Shape);
    }
    let mut keys = BTreeSet::new();
    let mut cards = BTreeSet::new();
    let mut active = 0;
    for (modem, (sim, slot, gen, flags)) in lines {
        let key = binding(*slot, *gen)?;
        if !valid_path(modem, "/org/freedesktop/ModemManager1/Modem/")
            || !valid_path(sim, "/org/freedesktop/ModemManager1/SIM/")
            || !cards.insert(sim)
            || flags & !KNOWN_FLAGS != 0
            || !keys.insert(key.slot)
            || (flags & RELEASE_AFTER_ANSWER != 0 && flags & VOICE_AVAILABLE == 0)
            || (flags & USSD_BOUND != 0 && flags & USSD_AVAILABLE == 0)
        {
            return Err(Fail::Shape);
        }
        if flags & USSD_BOUND != 0 {
            active += 1
        }
    }
    if active > 1 {
        return Err(Fail::Shape);
    }
    for (path, (slot, generation, _)) in children {
        if !(valid_path(path, "/org/freedesktop/ModemManager1/Call/")
            || valid_path(path, "/org/freedesktop/ModemManager1/SMS/"))
            || !lines
                .values()
                .any(|(_, s, g, _)| slot == s && generation == g)
        {
            return Err(Fail::Shape);
        }
    }
    Ok(())
}

pub(super) fn current(bus: &Connection, peer: &Peer<'_>, message: &Message) -> Result<()> {
    // UID and PID were pinned to this connection at admission. A
    // unique name cannot be transferred to another process. Check
    // the responder and current service association on each return.
    if message.sender().as_deref() != Some(peer.owner) {
        return Err(Fail::Owner);
    }
    let proxy = bus.with_proxy(DBUS, DBUS_PATH, WAIT);
    let (name,): (String,) = proxy
        .method_call(DBUS, "GetNameOwner", (MM,))
        .map_err(|_| Fail::Owner)?;
    if name != peer.owner {
        return Err(Fail::Owner);
    }
    Ok(())
}

pub(super) fn snapshot(bus: &Connection, peer: &Peer<'_>) -> Result<(Lines, Children)> {
    use dbus::blocking::BlockingSender;
    let mut request =
        Message::new_method_call(peer.owner, ROOT, EXT, "GetSnapshot").map_err(|_| Fail::Read)?;
    request.set_auto_start(false);
    let response = bus
        .send_with_reply_and_block(request, WAIT)
        .map_err(|_| Fail::Read)?;
    current(bus, peer, &response)?;
    let mut fields = response.iter_init();
    for expected in ["u", "a{o(outu)}", "a{o(utb)}"] {
        if fields.arg_type() == ArgType::Invalid || &*fields.signature() != expected {
            return Err(Fail::Shape);
        }
        fields.next();
    }
    if fields.arg_type() != ArgType::Invalid {
        return Err(Fail::Shape);
    }
    let (version, lines, children): (u32, Lines, Children) =
        response.read3().map_err(|_| Fail::Shape)?;
    if version != 1 {
        return Err(Fail::Shape);
    }
    validate(&lines, &children)?;
    Ok((lines, children))
}

pub(super) fn emergency(bus: &Connection, peer: &Peer<'_>, sim: &str) -> Result<Vec<String>> {
    let proxy = crate::pinned::proxy(bus, peer.owner, sim);
    let (Variant(numbers),): (Variant<Vec<String>>,) = proxy
        .method_call(PROPS, "Get", (SIM, "EmergencyNumbers"))
        .map_err(|_| Fail::Read)?;
    if numbers.len() > 256
        || numbers
            .iter()
            .any(|n| n.len() > 80 || !n.bytes().all(|c| c.is_ascii_digit()))
    {
        return Err(Fail::Shape);
    }
    Ok(numbers)
}
pub(super) fn ussd_state(bus: &Connection, peer: &Peer<'_>, modem: &str) -> Result<u32> {
    const USSD: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp.Ussd";
    let proxy = crate::pinned::proxy(bus, peer.owner, modem);
    let (Variant(code),): (Variant<u32>,) = proxy
        .method_call(PROPS, "Get", (USSD, "State"))
        .map_err(|_| Fail::Read)?;
    Ok(code)
}
