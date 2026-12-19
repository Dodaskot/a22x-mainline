// Shared by MM and standalone in-memory D-Bus clients.
pub use super::contract::*;
use super::mm_signatures;
use a22x_telephony::subscription::Slot;
use dbus::MethodErr;

pub const AUDIO: &str = "org.a22x.CallAudio";
pub const EXT: &str = "org.a22x.ModemAuthority1";
pub const BEARER: &str = "org.freedesktop.ModemManager1.Bearer";
pub const SIMPLE: &str = "org.freedesktop.ModemManager1.Modem.Simple";
pub const VOICE: &str = "org.freedesktop.ModemManager1.Modem.Voice";
pub const MESSAGING: &str = "org.freedesktop.ModemManager1.Modem.Messaging";
pub const CALL: &str = "org.freedesktop.ModemManager1.Call";
pub(crate) const CAN_HOLD: &str = "A22xCanHold";
pub const SMS: &str = "org.freedesktop.ModemManager1.Sms";
pub const USSD: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp.Ussd";
#[cfg(not(feature = "guest"))]
pub(crate) const CELL: &str = "org.freedesktop.ModemManager1.Modem.CellBroadcast";
pub const DBUS: &str = "org.freedesktop.DBus";
pub const DBUS_PATH: &str = "/org/freedesktop/DBus";

macro_rules! properties {
    ($($key:expr => $data:expr),* $(,)?)=>{
        Props::from([$(($key.to_owned(),value($data))),*])
    }
}

pub(crate) use properties;

#[path = "../../src/bin/shared/mm_child.rs"]
mod shared;
pub use shared::mm_child;

pub fn modem(slot: Slot) -> ObjectPath {
    match slot {
        Slot::One => "/org/freedesktop/ModemManager1/Modem/0",
        Slot::Two => "/org/freedesktop/ModemManager1/Modem/1",
    }
    .into()
}
pub fn sim(slot: Slot) -> ObjectPath {
    match slot {
        Slot::One => "/org/freedesktop/ModemManager1/SIM/0",
        Slot::Two => "/org/freedesktop/ModemManager1/SIM/1",
    }
    .into()
}

/// A read of one public service on an exact modem path. Discovery of
/// everything else (including Set) stays with the ordinary MM dispatcher.
#[derive(Clone, Copy)]
pub(crate) struct ServiceRead<'a> {
    pub slot: Slot,
    pub interface: &'static str,
    pub key: Option<&'a str>,
}

impl<'a> ServiceRead<'a> {
    pub(crate) fn target(request: &'a dbus::Message) -> Option<Self> {
        if request.msg_type() != dbus::MessageType::MethodCall
            || request.interface().as_deref() != Some(PROPS)
        {
            return None;
        }
        let path = request.path()?;
        let slot = Slot::ALL.into_iter().find(|&slot| path == modem(slot))?;
        let (interface, key) = match request.member().as_deref()? {
            "Get" => {
                let (interface, key) = request.read2::<&str, &str>().ok()?;
                (interface, Some(key))
            }
            "GetAll" => (request.read1::<&str>().ok()?, None),
            _ => return None,
        };
        let interface = match interface {
            VOICE => VOICE,
            MESSAGING => MESSAGING,
            USSD => USSD,
            _ => return None,
        };
        Some(Self {
            slot,
            interface,
            key,
        })
    }

    pub(crate) fn member(self) -> &'static str {
        if self.key.is_some() {
            "Get"
        } else {
            "GetAll"
        }
    }
}

// Keep list collection lazy. An unrelated Get must not validate the inbox
// or materialize child paths. A complete export always requests both lists.
pub(crate) fn voice_fields(
    management: bool,
    key: Option<&str>,
    calls: impl FnOnce() -> Vec<ObjectPath>,
) -> Props {
    let mut fields = properties! {"EmergencyOnly"=>false,"A22xCallManagement"=>management};
    if key.is_none_or(|k| k == "Calls") {
        fields.insert("Calls".into(), value(calls()));
    }
    fields
}

// Standard MM methods keep their signatures and normal Unsupported reply.
// Only the A22x extension depends on the selected management profile.
pub(crate) fn voice_methods(management: bool) -> fn(&str) -> &'static [Method] {
    if !management {
        return methods;
    }
    |interface| {
        if interface != CALL {
            return methods(interface);
        }
        static WITH_HOLD: std::sync::LazyLock<Vec<Method>> = std::sync::LazyLock::new(|| {
            let mut list = methods(CALL).to_vec();
            list.push(("A22xSetHeld", "b", ""));
            list
        });
        WITH_HOLD.as_slice()
    }
}

// Reads and deltas share this phase check. In particular a terminal call
// has no live bearer to query, even when it stays visible until DeleteCall.
pub(crate) fn hold_value(
    phase: a22x_telephony::backend::CallState,
    available: impl FnOnce() -> bool,
) -> bool {
    use a22x_telephony::backend::CallState::{Active, Held};
    matches!(phase, Active | Held) && available()
}

pub(crate) fn hold_changed(path: &str, before: bool, after: bool) -> Option<dbus::Message> {
    (before != after).then(|| {
        signal(path, PROPS, "PropertiesChanged").append3(
            CALL,
            properties! {CAN_HOLD=>after},
            Vec::<String>::new(),
        )
    })
}

pub(crate) fn messaging_fields(
    storage: Option<u32>,
    key: Option<&str>,
    messages: impl FnOnce() -> Vec<ObjectPath>,
) -> Props {
    let mut fields = properties! {"DefaultStorage"=>storage.unwrap_or_default(),
    "SupportedStorages"=>storage.into_iter().collect::<Vec<_>>()};
    if key.is_none_or(|k| k == "Messages") {
        fields.insert("Messages".into(), value(messages()));
    }
    fields
}

pub fn failure(code: &str) -> MethodErr {
    (format!("{MM}.Error.Core.{code}"), "operation refused").into()
}
pub fn methods(interface: &str) -> &'static [Method] {
    match interface {
        #[cfg(not(feature = "guest"))]
        CELL => &[
            ("List", "", "ao"),
            ("Delete", "o", ""),
            ("SetChannels", "a(uu)", ""),
        ],
        INTROSPECT | PEER => base_methods(interface),
        PROPS => &[
            ("Get", "s s", "v"),
            ("GetAll", "s", "a{sv}"),
            ("Set", "s s v", ""),
        ],
        OM => &[("GetManagedObjects", "", "a{oa{sa{sv}}}")],
        EXT => &[
            ("GetSnapshot", "", "u a{o(outu)} a{o(utb)}"),
            ("Invoke", "o t o s av", "av"),
        ],
        BEARER => &[("Connect", "", ""), ("Disconnect", "", "")],
        AUDIO => &[
            ("SetSpeaker", "b", "b"),
            ("SetMute", "b", "b"),
            ("SetBluetooth", "b", "b"),
        ],
        USSD => &[
            ("Initiate", "s", "s"),
            ("Respond", "s", "s"),
            ("Cancel", "", ""),
        ],
        _ => mm_signatures::methods(interface),
    }
}
pub fn signals(interface: &str) -> &'static [Signal] {
    match interface {
        #[cfg(not(feature = "guest"))]
        CELL => &[("Added", "o"), ("Deleted", "o")],
        PROPS => &[("PropertiesChanged", "s a{sv} as")],
        OM => &[
            ("InterfacesAdded", "o a{sa{sv}}"),
            ("InterfacesRemoved", "o as"),
        ],
        EXT => &[("Changed", "")],
        _ => mm_signatures::signals(interface),
    }
}
