//! MM service projection. Only the modem objects are managed by the root.
//! SIMs and children are reached through the paths of their owning modem.
pub use super::contract::*;
use super::{mm_signatures, source::Radio};
use a22x_telephony::subscription::Slot;
use dbus::MethodErr;
use std::collections::HashMap;

pub const EXT: &str = "org.a22x.ModemAuthority1";
pub const SIMPLE: &str = "org.freedesktop.ModemManager1.Modem.Simple";
pub const VOICE: &str = "org.freedesktop.ModemManager1.Modem.Voice";
pub const MESSAGING: &str = "org.freedesktop.ModemManager1.Modem.Messaging";
pub const CALL: &str = "org.freedesktop.ModemManager1.Call";
pub const SMS: &str = "org.freedesktop.ModemManager1.Sms";
pub const USSD: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp.Ussd";
pub const DBUS: &str = "org.freedesktop.DBus";
pub const DBUS_PATH: &str = "/org/freedesktop/DBus";

macro_rules! properties {
    ($($key:expr => $data:expr),* $(,)?)=>{
        Props::from([$(($key.to_owned(),value($data))),*])
    }
}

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
pub fn failure(code: &str) -> MethodErr {
    (format!("{MM}.Error.Core.{code}"), "operation refused").into()
}
pub fn methods(interface: &str) -> &'static [Method] {
    match interface {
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
        PROPS => &[("PropertiesChanged", "s a{sv} as")],
        OM => &[
            ("InterfacesAdded", "o a{sa{sv}}"),
            ("InterfacesRemoved", "o as"),
        ],
        EXT => &[("Changed", "")],
        _ => mm_signatures::signals(interface),
    }
}
pub fn root() -> Interfaces {
    Interfaces::from([
        (
            MM.into(),
            properties! {"Version"=>env!("CARGO_PKG_VERSION").to_owned()},
        ),
        (OM.into(), Props::new()),
        (EXT.into(), Props::new()),
    ])
}
pub fn card(slot: Slot) -> Interfaces {
    let empty = String::new;
    let emergency = if slot == Slot::One {
        vec![String::from("112")]
    } else {
        vec![]
    };
    Interfaces::from([(
        SIM.into(),
        properties! {
            "Active"=>true,"SimIdentifier"=>empty(),"Imsi"=>empty(),"Eid"=>empty(),
            "OperatorIdentifier"=>empty(),"OperatorName"=>empty(),"EmergencyNumbers"=>emergency,
            "PreferredNetworks"=>Vec::<(String,u32)>::new(),"Gid1"=>Vec::<u8>::new(),
            "Gid2"=>Vec::<u8>::new(),"SimType"=>1u32,"EsimStatus"=>0u32,"Removability"=>1u32
        },
    )])
}
pub fn device(slot: Slot, info: Radio) -> Interfaces {
    let primary = slot == Slot::One;
    let (identifier, plugin, system_path) = if primary {
        ("a22x-modem", "a22x", "/sys/devices/platform/10209000.modem")
    } else {
        ("a22x-slot2", "a22x-observer", "")
    };
    let empty = String::new;
    // Do not announce data ports or bearer capability before the data plane
    // has been selected and attached by the owner.
    let fields = properties! {
        "Sim"=>sim(slot),"SimSlots"=>if primary {vec![sim(slot)]}else{vec![]},
        "PrimarySimSlot"=>u32::from(primary),"Bearers"=>Vec::<ObjectPath>::new(),
        "SupportedCapabilities"=>if primary {vec![8u32]}else{vec![]},
        "CurrentCapabilities"=>if primary {8u32}else{0u32},
        "MaxBearers"=>0u32,"MaxActiveBearers"=>0u32,"MaxActiveMultiplexedBearers"=>0u32,
        "Manufacturer"=>"MediaTek".to_owned(),"Model"=>"MT6833".to_owned(),"Revision"=>empty(),
        "CarrierConfiguration"=>empty(),"CarrierConfigurationRevision"=>empty(),"HardwareRevision"=>empty(),
        "DeviceIdentifier"=>identifier.to_owned(),"Device"=>system_path.to_owned(),"Physdev"=>system_path.to_owned(),
        "Drivers"=>vec![String::from("a22x")],"Plugin"=>plugin.to_owned(),"PrimaryPort"=>empty(),
        "Ports"=>Vec::<(String,u32)>::new(),"EquipmentIdentifier"=>empty(),
        "UnlockRequired"=>info.unlock,"UnlockRetries"=>HashMap::<u32,u32>::new(),
        "State"=>info.state(),"StateFailedReason"=>0u32,"AccessTechnologies"=>info.access,
        "SignalQuality"=>info.quality,"OwnNumbers"=>Vec::<String>::new(),"PowerState"=>if primary {3u32}else{0u32},
        "SupportedModes"=>Vec::<(u32,u32)>::new(),"CurrentModes"=>(0u32,0u32),
        "SupportedBands"=>Vec::<u32>::new(),"CurrentBands"=>Vec::<u32>::new(),
        "SupportedIpFamilies"=>0u32
    };
    let registration = properties! {
        "Imei"=>empty(),"RegistrationState"=>info.registration,"OperatorCode"=>empty(),"OperatorName"=>empty(),
        "EnabledFacilityLocks"=>0u32,"SubscriptionState"=>0u32,"EpsUeModeOperation"=>0u32,
        "Pco"=>Vec::<(u32,bool,Vec<u8>)>::new(),"InitialEpsBearer"=>ObjectPath::from("/"),
        "InitialEpsBearerSettings"=>Props::new(),"PacketServiceState"=>info.packet,
        "NetworkRejection"=>Props::new(),"Nr5gRegistrationSettings"=>Props::new()
    };
    Interfaces::from([
        (MODEM.into(), fields),
        (REG.into(), registration),
        (SIMPLE.into(), Props::new()),
    ])
}
