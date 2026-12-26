//! MM service projection. Only the modem objects are managed by the root.
//! SIMs and children are reached through the paths of their owning modem.
use super::source::Radio;
use std::collections::HashMap;

include!("bus_schema.rs");

#[cfg(test)]
#[path = "bus_sim2_58.rs"]
mod bus_sim2_58;

pub fn audio_fields(p: a22x_audio_core::Properties) -> Props {
    properties! {"Speaker"=>p.speaker,"Mute"=>p.mute,"BluetoothRequested"=>p.bluetooth_requested,
    "BluetoothActive"=>p.bluetooth_active,"BluetoothBlocked"=>p.bluetooth_blocked}
}
/// Address, name, and whether the voice goes there.
pub type HeadsetRow = (String, String, bool);
pub fn headset_rows(c: &crate::audio::Controller) -> Vec<HeadsetRow> {
    c.headsets()
        .map(|(h, target)| (h.address.to_string(), h.name.clone(), target))
        .collect()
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
            "Active"=>true,"SimIdentifier"=>String::from(a22x_network_core::SIM_IDS[slot as usize]),"Imsi"=>empty(),"Eid"=>empty(),
            "OperatorIdentifier"=>empty(),"OperatorName"=>empty(),"EmergencyNumbers"=>emergency,
            "PreferredNetworks"=>Vec::<(String,u32)>::new(),"Gid1"=>Vec::<u8>::new(),
            "Gid2"=>Vec::<u8>::new(),"SimType"=>1u32,"EsimStatus"=>0u32,"Removability"=>1u32
        },
    )])
}
/// One modem per physical SIM holder. Each modem lists both holders and
/// marks its own as primary, so a client can name SIM1 and SIM2 from
/// PrimarySimSlot alone. The other holder belongs to the other modem.
pub fn sim_slots(slot: Slot, linked: bool) -> Vec<ObjectPath> {
    Slot::ALL
        .map(|s| {
            if s == slot && linked {
                sim(s)
            } else {
                ObjectPath::from("/")
            }
        })
        .to_vec()
}
pub fn device(slot: Slot, info: Radio) -> Interfaces {
    let primary = slot == Slot::One;
    let (identifier, plugin, model, system_path, capability) = if primary {
        (
            "a22x-modem",
            "a22x",
            "MT6833",
            if cfg!(feature = "guest") {
                ""
            } else {
                "/sys/devices/platform/10209000.modem"
            },
            8u32,
        )
    } else if cfg!(all(feature = "service", not(feature = "guest"))) {
        // D18 AutomaticCard uses LocalSlot2::decorate before the service
        // overlays, even while locked or searching. The RAT is independent.
        // Both modems name the same chip: the SIM is told by SimSlots and
        // PrimarySimSlot, never by the model.
        ("a22x-slot2", "a22x-ipc1", "MT6833", "", 4)
    } else {
        ("a22x-slot2", "a22x-observer", "MT6833", "", 0)
    };
    let empty = String::new;
    // Do not announce data ports or bearer capability before the data plane
    // has been selected and attached by the owner.
    let fields = properties! {
        "Sim"=>sim(slot),"SimSlots"=>sim_slots(slot, true),
        "PrimarySimSlot"=>u32::from(slot.number()),"Bearers"=>Vec::<ObjectPath>::new(),
        "SupportedCapabilities"=>if capability == 0 {vec![]}else{vec![capability]},
        "CurrentCapabilities"=>capability,
        "MaxBearers"=>0u32,"MaxActiveBearers"=>0u32,"MaxActiveMultiplexedBearers"=>0u32,
        "Manufacturer"=>"MediaTek".to_owned(),"Model"=>model.to_owned(),"Revision"=>empty(),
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
