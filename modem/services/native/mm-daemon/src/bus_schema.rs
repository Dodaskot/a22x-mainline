// Shared by MM and standalone in-memory D-Bus clients.
pub use super::contract::*;
use super::mm_signatures;
use a22x_telephony::subscription::Slot;
use dbus::MethodErr;

pub const AUDIO: &str = "org.a22x.CallAudio";
pub const EXT: &str = "org.a22x.ModemAuthority1";
/// The contacts kept on a SIM, read only, on its own object outside the
/// ModemManager tree: `List() -> a(ss)`, `Slot u`, `Modem o`, `Revision u`.
/// A ModemManager object never carries it: libmm-glib clients (GNOME Calls)
/// crash on an interface they have no introspection data for.
pub const PHONEBOOK: &str = "org.a22x.SimPhonebook1";
#[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
pub fn phonebook(slot: Slot) -> ObjectPath {
    match slot {
        Slot::One => "/org/a22x/SimPhonebook/1",
        Slot::Two => "/org/a22x/SimPhonebook/2",
    }
    .into()
}
#[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
pub fn phonebook_slot(path: &str) -> Option<Slot> {
    Slot::ALL.into_iter().find(|&s| *phonebook(s) == *path)
}
/// Supplementary services and the VoLTE choice of one line, outside the
/// ModemManager tree for the same reason: `Slot u`, `Modem o`, `Revision u`,
/// `ForwardAlways s` with the confirmed state of the rule for all calls.
/// The first argument of every method is the line epoch of GetMobileLines.
///
/// `GetServices(t) -> (revision, may read, may change, a(name, state,
/// seconds, number, trouble, age, revision))` answers from memory. A state is
/// "unknown", "absent", "off" or "on"; the age of an unknown one is 2^32-1.
/// `Read(t, name)` and `Change(t, name, on, number, seconds, seen revision,
/// charge accepted)` return when the network has answered.
/// `GetCalling(t) -> (VoLTE allowed, what limits it now, IMS registration as
/// in GetImsRegistration, voice, messages, video)`.
pub const LINE_SERVICES: &str = "org.a22x.LineServices1";
/// On a call: another line forwarded it to this one.
#[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
pub(crate) const FORWARDED: &str = "A22xForwarded";
#[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
pub fn line_services(slot: Slot) -> ObjectPath {
    match slot {
        Slot::One => "/org/a22x/LineServices/1",
        Slot::Two => "/org/a22x/LineServices/2",
    }
    .into()
}
#[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
pub fn line_services_slot(path: &str) -> Option<Slot> {
    Slot::ALL.into_iter().find(|&s| *line_services(s) == *path)
}
/// Mobile data beyond the choice of its SIM. `SetSharing(a{sv})` takes the
/// boolean properties DuringCall, Automatic, Offer and Roaming.
/// `UseForCall(SIM, yes)` answers an offer.
#[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
pub const MOBILE_DATA: &str = "org.a22x.MobileData1";
#[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
pub const MOBILE_DATA_PATH: &str = "/org/a22x/MobileData";
/// Only ModemManager's own interfaces and the standard D-Bus ones may be
/// reported for an object of the ModemManager tree.
pub fn mm_interface(name: &str) -> bool {
    name.starts_with("org.freedesktop.ModemManager1.") || name.starts_with("org.freedesktop.DBus.")
}
pub const BEARER: &str = "org.freedesktop.ModemManager1.Bearer";
pub const SIMPLE: &str = "org.freedesktop.ModemManager1.Modem.Simple";
pub const VOICE: &str = "org.freedesktop.ModemManager1.Modem.Voice";
pub const MESSAGING: &str = "org.freedesktop.ModemManager1.Modem.Messaging";
pub const CALL: &str = "org.freedesktop.ModemManager1.Call";
pub(crate) const CAN_HOLD: &str = "A22xCanHold";
pub(crate) const CAN_ACCEPT_WAITING: &str = "A22xCanAcceptWaiting";
/// The other side holds this active call and does not hear the user.
pub(crate) const HELD_BY_PEER: &str = "A22xHeldByPeer";
/// The sound of this call goes over Wi-Fi now. It can change during a call.
pub(crate) const OVER_WIFI: &str = "A22xOverWifi";
/// How good that way is, see wifi_quality.rs. Empty for any other call.
pub(crate) const WIFI_QUALITY: &str = "A22xWifiQuality";
/// On an incoming call, for its whole life: the caller is the server of a
/// conference. Its members are not known.
pub(crate) const CONFERENCE: &str = "A22xConference";
/// On a held call: JoinMultiparty would make it and the current call one.
pub(crate) const CAN_JOIN: &str = "A22xCanJoin";
/// The network is joining this call with the other one. `Multiparty` tells
/// afterwards whether it did.
pub(crate) const JOINING: &str = "A22xJoining";
/// On an outgoing call that ended unanswered because somebody called the
/// other SIM. Neither the user nor the called side has ended it.
pub(crate) const YIELDED: &str = "A22xYielded";
/// Sampling rate in Hz of the codec the modem uses for this call now. Zero
/// while there is no sound or the rate is unknown, as for a circuit call.
pub(crate) const AUDIO_RATE: &str = "A22xAudioRate";
/// Wideband sound really goes both ways at this moment.
pub(crate) const HD_VOICE: &str = "A22xHdVoice";
/// On Modem.Voice: CreateCall and Start work next to the current call now.
pub(crate) const CAN_ADD: &str = "A22xCanAddCall";
pub const SMS: &str = "org.freedesktop.ModemManager1.Sms";
pub const USSD: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp.Ussd";
#[cfg(not(feature = "guest"))]
pub(crate) const CELL: &str = "org.freedesktop.ModemManager1.Modem.CellBroadcast";
/// On CallAudio, a(ssb): the headsets of a running call.
pub const HEADSETS: &str = "Headsets";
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
/// A refusal with its reason, for a client which shows it to the user.
/// The reason never carries a number, name or other subscriber data.
#[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
pub fn refused(code: &str, reason: &str) -> MethodErr {
    (format!("{MM}.Error.Core.{code}"), reason).into()
}
/// A data request for the SIM which does not carry mobile data. In
/// NetworkManager (1.46 to 1.58 at least) this error, unlike a Core one,
/// blocks the automatic connection of that modem until the device is
/// activated on purpose: by the user, or by this service after it moved
/// the data there. A Core error made it try again every few seconds.
#[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
pub fn not_for_data(reason: &str) -> MethodErr {
    (format!("{MM}.Error.MobileEquipment.SimWrong"), reason).into()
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
            #[cfg(not(feature = "guest"))]
            ("GetIncomingRules", "o t", "t a(ssss)"),
            #[cfg(not(feature = "guest"))]
            ("SetIncomingRule", "o t t (ssss)", "t"),
            #[cfg(not(feature = "guest"))]
            ("SetIncomingRuleFromItem", "o t t (osss)", "t"),
            #[cfg(not(feature = "guest"))]
            ("GetIncomingDecision", "o t o", "s"),
            ("GetMobileLines", "", "u a{o(outu)}"),
            ("GetDataPreferencePolicy", "", "u"),
            ("GetVoicemail", "", "u a{o(outbbi)}"),
            #[cfg(not(feature = "guest"))]
            ("GetMailboxes", "", "u t a{o(outssb)}"),
            #[cfg(not(feature = "guest"))]
            ("SetMailbox", "o t t s", "t"),
            ("GetImsRegistration", "", "u a{o(outu)}"),
            // See line_status.rs for the keys.
            #[cfg(all(feature = "service", not(feature = "guest")))]
            ("GetLineStatus", "", "u a{o(outa{sv})}"),
            // The mobile radio is off by flight mode, also with Wi-Fi on. Its
            // changes come with LineStatusChanged.
            #[cfg(all(feature = "service", not(feature = "guest")))]
            ("GetFlightMode", "", "b"),
            #[cfg(all(feature = "swu", not(feature = "guest")))]
            ("GetWifiCalling", "", "u a{oa{sv}}"),
            #[cfg(all(feature = "swu", not(feature = "guest")))]
            ("SetWifiCalling", "o t a{sv}", ""),
            ("Invoke", "o t o s av", "av"),
        ],
        BEARER => &[("Connect", "", ""), ("Disconnect", "", "")],
        PHONEBOOK => &[("List", "", "a(ss)")],
        LINE_SERVICES => &[
            ("GetServices", "t", "u b b a(ssussuu)"),
            ("Read", "t s", ""),
            ("Change", "t s b s u u b", ""),
            ("GetCalling", "t", "b s u s s s"),
            ("SetVolte", "t b", ""),
        ],
        MOBILE_DATA => &[("SetSharing", "a{sv}", ""), ("UseForCall", "u b", "")],
        AUDIO => &[
            ("SetSpeaker", "b", "b"),
            ("SetMute", "b", "b"),
            ("SetBluetooth", "b", "b"),
            ("SelectHeadset", "s", "b"),
            ("Redial", "", "o"),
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
        EXT => &[
            ("Changed", ""),
            ("VoicemailChanged", ""),
            #[cfg(not(feature = "guest"))]
            ("MailboxesChanged", ""),
            ("ImsRegistrationChanged", ""),
            #[cfg(all(feature = "service", not(feature = "guest")))]
            ("LineStatusChanged", ""),
            #[cfg(all(feature = "swu", not(feature = "guest")))]
            ("WifiCallingChanged", ""),
        ],
        MOBILE_DATA => &[("Changed", "")],
        LINE_SERVICES => &[("Changed", ""), ("CallNotice", "o s")],
        _ => mm_signatures::signals(interface),
    }
}
