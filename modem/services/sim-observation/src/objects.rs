// SPDX-License-Identifier: MIT
//! Ordered, typed object model for the optional observation-only SIM2 surface.
//! No bus handles, primary properties or driver authority come from this model.
use crate::{slot2_objects, Display, Sample};

pub const MODEM2: &str = "/org/freedesktop/ModemManager1/Modem/1";
pub const SIM2: &str = "/org/freedesktop/ModemManager1/SIM/1";
pub const MM_MODEM: &str = "org.freedesktop.ModemManager1.Modem";
pub const MM_3GPP: &str = "org.freedesktop.ModemManager1.Modem.Modem3gpp";
pub const MM_SIM: &str = "org.freedesktop.ModemManager1.Sim";

/// The base observer has static text and no subscriber or operator identifiers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Value {
    UInt(u32),
    Int(i32),
    Flag(bool),
    Text(&'static str),
    Path(&'static str),
    Strings(&'static [&'static str]),
    Unsigned(&'static [u32]),
    Empty(&'static str),
    Modes(u32, u32),
    Quality(u32, bool),
}
impl Value {
    pub fn signature(self) -> &'static str {
        match self {
            Self::UInt(_) => "u",
            Self::Int(_) => "i",
            Self::Flag(_) => "b",
            Self::Text(_) => "s",
            Self::Path(_) => "o",
            Self::Strings(_) => "as",
            Self::Unsigned(_) => "au",
            Self::Empty(kind) => kind,
            Self::Modes(..) => "(uu)",
            Self::Quality(..) => "(ub)",
        }
    }
}
pub type Property = (&'static str, Value);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Interface {
    pub path: &'static str,
    pub name: &'static str,
    pub properties: Vec<Property>,
}
impl Interface {
    pub fn get(&self, key: &str) -> Option<Value> {
        self.properties.iter().find(|(k, _)| *k == key).map(|p| p.1)
    }
    pub fn xml(&self, local: bool) -> String {
        use std::fmt::Write;
        let mut xml = String::new();
        for (key, value) in &self.properties {
            write!(
                xml,
                r#"<property name="{key}" type="{}" access="read"/>"#,
                value.signature()
            )
            .unwrap();
        }
        if self.name == MM_MODEM {
            xml.push_str(r#"<signal name="StateChanged"><arg type="i"/><arg type="i"/><arg type="u"/></signal>"#);
        }
        if local {
            xml.push_str(xml_extension(self.name));
        }
        xml
    }
}
pub fn xml_extension(interface: &str) -> &'static str {
    if interface == MM_SIM {
        r#"<method name="SendPin"><arg name="pin" type="s" direction="in"/></method>"#
    } else {
        ""
    }
}

/// Relative order is part of the signal contract. Export uses SIM first,
/// while PropertiesChanged walks the modem interfaces before the SIM.
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct Objects(Vec<Interface>);
impl Objects {
    pub(crate) fn set_facility(&mut self, enabled: bool) {
        if let Some((_, value)) = self
            .0
            .iter_mut()
            .find(|i| i.path == MODEM2 && i.name == MM_3GPP)
            .and_then(|i| {
                i.properties
                    .iter_mut()
                    .find(|p| p.0 == "EnabledFacilityLocks")
            })
        {
            *value = Value::UInt(u32::from(enabled));
        }
    }

    pub(crate) fn set_quality(&mut self, next: crate::Quality) -> Option<Property> {
        let (_, value) = self
            .0
            .iter_mut()
            .find(|i| i.path == MODEM2 && i.name == MM_MODEM)?
            .properties
            .iter_mut()
            .find(|p| p.0 == "SignalQuality")?;
        let next = Value::Quality(next.percent, next.recent);
        if *value == next {
            return None;
        }
        *value = next;
        Some(("SignalQuality", next))
    }

    pub fn for_sample(sample: Sample) -> Self {
        slot2_objects(sample)
            .map(Self::from_display)
            .unwrap_or_default()
    }

    pub fn from_display(d: Display) -> Self {
        use Value::*;
        let blank = Text("");
        let zero = UInt(0);
        let mut result = Self(vec![
            Interface {
                path: MODEM2,
                name: MM_MODEM,
                properties: vec![
                    ("Sim", Path(SIM2)),
                    ("SimSlots", Empty("ao")),
                    ("PrimarySimSlot", zero),
                    ("Bearers", Empty("ao")),
                    ("SupportedCapabilities", Unsigned(&[])),
                    ("CurrentCapabilities", zero),
                    ("MaxBearers", zero),
                    ("MaxActiveBearers", zero),
                    ("MaxActiveMultiplexedBearers", zero),
                    ("Manufacturer", Text("MediaTek")),
                    ("Model", Text("MT6833")),
                    ("Revision", blank),
                    ("CarrierConfiguration", blank),
                    ("CarrierConfigurationRevision", blank),
                    ("HardwareRevision", blank),
                    ("DeviceIdentifier", Text("a22x-slot2")),
                    ("Device", blank),
                    ("Physdev", blank),
                    ("Drivers", Strings(&["a22x"])),
                    ("Plugin", Text("a22x-observer")),
                    ("PrimaryPort", blank),
                    ("Ports", Empty("a(su)")),
                    ("EquipmentIdentifier", blank),
                    ("UnlockRequired", UInt(d.unlock_required)),
                    ("UnlockRetries", Empty("a{uu}")),
                    ("State", Int(d.modem_state)),
                    ("StateFailedReason", zero),
                    ("AccessTechnologies", UInt(d.access_technologies)),
                    ("SignalQuality", Quality(0, false)),
                    ("OwnNumbers", Strings(&[])),
                    ("PowerState", zero),
                    ("SupportedModes", Empty("a(uu)")),
                    ("CurrentModes", Modes(0, 0)),
                    ("SupportedBands", Unsigned(&[])),
                    ("CurrentBands", Unsigned(&[])),
                    ("SupportedIpFamilies", zero),
                ],
            },
            Interface {
                path: MODEM2,
                name: MM_3GPP,
                properties: vec![
                    ("Imei", blank),
                    ("RegistrationState", UInt(d.registration)),
                    ("OperatorCode", blank),
                    ("OperatorName", blank),
                    ("EnabledFacilityLocks", zero),
                    ("SubscriptionState", zero),
                    ("EpsUeModeOperation", zero),
                    ("Pco", Empty("a(ubay)")),
                    ("InitialEpsBearer", Path("/")),
                    ("InitialEpsBearerSettings", Empty("a{sv}")),
                    ("PacketServiceState", zero),
                ],
            },
            Interface {
                path: SIM2,
                name: MM_SIM,
                properties: vec![
                    ("Active", Flag(d.active)),
                    ("SimIdentifier", blank),
                    ("Imsi", blank),
                    ("Eid", blank),
                    ("OperatorIdentifier", blank),
                    ("OperatorName", blank),
                    ("EmergencyNumbers", Strings(&[])),
                    ("PreferredNetworks", Empty("a(su)")),
                    ("Gid1", Empty("ay")),
                    ("Gid2", Empty("ay")),
                    ("SimType", UInt(1)),
                    ("EsimStatus", zero),
                    ("Removability", UInt(1)),
                ],
            },
        ]);
        if d.capabilities == 4 {
            result.decorate()
        }
        result
    }
    pub fn decorate(&mut self) {
        if let Some(modem) = self.0.iter_mut().find(|i| i.name == MM_MODEM) {
            for (key, value) in &mut modem.properties {
                *value = match *key {
                    "CurrentCapabilities" => Value::UInt(4),
                    "SupportedCapabilities" => Value::Unsigned(&[4]),
                    "Model" => Value::Text("MT6833 · SIM 2"),
                    "Plugin" => Value::Text("a22x-ipc1"),
                    _ => continue,
                };
            }
        }
    }
    pub fn interfaces(&self) -> &[Interface] {
        &self.0
    }
    /// Trusted adapter overlays may contribute secondary interfaces.
    pub fn overlay(&mut self, interface: Interface) -> Result<(), crate::Error> {
        if !matches!(interface.path, MODEM2 | SIM2)
            || self.find(interface.path, interface.name).is_some()
        {
            return Err(crate::Error::Protocol);
        }
        let index = if interface.path == MODEM2 {
            self.0.partition_point(|i| i.path == MODEM2)
        } else {
            self.0.len()
        };
        self.0.insert(index, interface);
        Ok(())
    }
    pub fn find(&self, path: &str, interface: &str) -> Option<&Interface> {
        self.0
            .iter()
            .find(|i| i.path == path && i.name == interface)
    }
    pub fn get(&self, path: &str, interface: &str, key: &str) -> Option<Value> {
        self.find(path, interface)?.get(key)
    }
    pub(crate) fn state(&self) -> Result<i32, crate::Error> {
        match self.get(MODEM2, MM_MODEM, "State") {
            Some(Value::Int(state)) => Ok(state),
            _ => Err(crate::Error::Protocol),
        }
    }
}
