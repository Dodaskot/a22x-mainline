//! Projection of approved MM fields only. Subscriber and equipment
//! identifiers, telephone numbers, operator profile and secrets are never
//! retained, returned or logged by this read-only stage.
use super::{contract::*, ownership::Peer, Fail, Result};
use a22x_telephony::subscription::Slot;
use dbus::arg::{ArgType, RefArg};
use dbus::blocking::Connection;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, PartialEq, Eq)]
pub enum Field {
    Text(String),
    Flag(bool),
    Percent(u8),
    List(Vec<String>),
}
impl Field {
    pub fn variant(&self) -> Value {
        match self {
            Self::Text(v) => value(v.clone()),
            Self::Flag(v) => value(*v),
            Self::Percent(v) => value(*v),
            Self::List(v) => value(v.clone()),
        }
    }
}

pub type Fields = BTreeMap<&'static str, Field>;
pub type Lines = BTreeMap<Slot, Line>;

#[derive(PartialEq, Eq)]
pub struct Line {
    pub modem: ObjectPath,
    pub sim: ObjectPath,
    pub properties: BTreeMap<&'static str, Fields>,
    pub registered: bool,
    pub roaming: bool,
    pub lte: bool,
}

impl Line {
    pub fn map(&self, iface: &str) -> Option<Props> {
        Some(
            self.properties
                .get(iface)?
                .iter()
                .map(|(key, item)| ((*key).to_owned(), item.variant()))
                .collect(),
        )
    }
}

pub fn path(slot: Slot) -> ObjectPath {
    match slot {
        Slot::One => "/a22x_sim1",
        Slot::Two => "/a22x_sim2",
    }
    .into()
}

fn typed<'a>(props: &'a Props, key: &str, ty: ArgType) -> Result<&'a dyn RefArg> {
    let v = &props.get(key).ok_or(Fail::Shape)?.0;
    if v.arg_type() != ty {
        return Err(Fail::Shape);
    }
    Ok(&**v)
}

fn uint(props: &Props, key: &str) -> Result<u32> {
    typed(props, key, ArgType::UInt32)?
        .as_u64()
        .and_then(|n| n.try_into().ok())
        .ok_or(Fail::Shape)
}

fn text<'a>(props: &'a Props, key: &str) -> Result<&'a str> {
    typed(props, key, ArgType::String)?
        .as_str()
        .ok_or(Fail::Shape)
}

fn flag(v: &dyn RefArg) -> Result<bool> {
    match (v.arg_type(), v.as_i64()) {
        (ArgType::Boolean, Some(0)) => Ok(false),
        (ArgType::Boolean, Some(1)) => Ok(true),
        _ => Err(Fail::Shape),
    }
}

fn label(input: &str) -> Result<Field> {
    if input.len() > 256 || input.chars().any(|c| c.is_control()) {
        return Err(Fail::Shape);
    }
    Ok(Field::Text(input.to_owned()))
}

fn project_slot(modem: &Props) -> Result<Option<Slot>> {
    let identifier = text(modem, "DeviceIdentifier")?;
    let plugin = text(modem, "Plugin")?;
    Ok(match (identifier, plugin) {
        ("a22x-modem", "a22x") => Some(Slot::One),
        ("a22x-slot2", "a22x-observer" | "a22x-ipc1") => Some(Slot::Two),
        ("a22x-modem" | "a22x-slot2", _) => return Err(Fail::Shape),
        _ => None,
    })
}

fn registration(value: u32) -> &'static str {
    match value {
        0 | 8 | 11 => "unregistered",
        1 | 6 | 9 => "registered",
        2 => "searching",
        3 => "denied",
        5 | 7 | 10 => "roaming",
        _ => "unknown",
    }
}

fn technology(bits: u32) -> Option<&'static str> {
    if bits == u32::MAX {
        return None;
    }
    [
        ((1 << 14) | (3 << 16), "lte"),
        (0xf << 6, "hspa"),
        (1 << 5, "umts"),
        (1 << 4, "edge"),
        (7 << 1, "gsm"),
    ]
    .into_iter()
    .find(|(mask, _)| bits & mask != 0)
    .map(|p| p.1)
}

fn pin_required(lock: u32) -> Option<&'static str> {
    if lock == 0 {
        return None;
    }
    [
        "none",
        "pin",
        "pin2",
        "puk",
        "puk2",
        "service",
        "servicepuk",
        "network",
        "networkpuk",
        "phone",
        "corp",
        "corppuk",
        "firstphone",
        "firstphonepuk",
        "netsub",
        "netsubpuk",
    ]
    .get((lock - 1) as usize)
    .copied()
}

pub(crate) fn signal_percent(modem: &Props) -> Result<Option<u8>> {
    let Some(quality) = modem.get("SignalQuality") else {
        return Ok(None);
    };
    if &*quality.0.signature() != "(ub)" {
        return Err(Fail::Shape);
    }
    let mut iter = quality.0.as_iter().ok_or(Fail::Shape)?;
    let strength = iter.next().and_then(RefArg::as_u64).ok_or(Fail::Shape)?;
    let recent = flag(iter.next().ok_or(Fail::Shape)?)?;
    if strength > 100 {
        return Err(Fail::Shape);
    }
    Ok(recent.then_some(strength as u8))
}

fn network(modem: &Props, reg: &Props) -> Result<(Fields, bool, bool, bool)> {
    let status = registration(uint(reg, "RegistrationState")?);
    let registered = matches!(status, "registered" | "roaming");
    // The D18 profile performs automatic registration. This adapter does
    // not offer manual operator choice on either subscription.
    let mut out = Fields::from([
        ("Status", label(status)?),
        ("Name", label("")?),
        ("Mode", label("auto-only")?),
    ]);
    let mut lte = false;
    if registered {
        if reg.contains_key("OperatorName") {
            out.insert("Name", label(text(reg, "OperatorName")?)?);
        }
        // The currently serving network is not the home SIM profile.
        // Preserve a leading zero and never infer codes from the IMSI.
        if let Some(code) = reg
            .get("OperatorCode")
            .filter(|field| field.0.arg_type() == ArgType::String)
            .and_then(|field| field.0.as_str())
            .filter(|s| matches!(s.len(), 5 | 6) && s.bytes().all(|n| n.is_ascii_digit()))
        {
            out.insert("MobileCountryCode", label(&code[..3])?);
            out.insert("MobileNetworkCode", label(&code[3..])?);
        }
        if let Some(name) = technology(uint(modem, "AccessTechnologies")?) {
            lte = name == "lte";
            out.insert("Technology", label(name)?);
        }
        if let Some(strength) = signal_percent(modem)? {
            out.insert("Strength", Field::Percent(strength));
        }
    }
    Ok((out, registered, status == "roaming", lte))
}

struct Read<'a> {
    connection: &'a Connection,
    peer: &'a Peer<'a>,
    test: bool,
}

impl Read<'_> {
    fn line(
        &self,
        slot: Slot,
        source: ObjectPath,
        modem: &Props,
        raw: &Interfaces,
    ) -> Result<Line> {
        let sim = typed(modem, "Sim", ArgType::ObjectPath)?
            .as_str()
            .ok_or(Fail::Shape)?;
        let present = sim != "/";
        if present && !sim.starts_with("/org/freedesktop/ModemManager1/SIM/") {
            return Err(Fail::Shape);
        }
        let state = typed(modem, "State", ArgType::Int32)?
            .as_i64()
            .ok_or(Fail::Shape)?;
        if !(-1..=11).contains(&state) {
            return Err(Fail::Shape);
        }
        let power = uint(modem, "PowerState")?;
        let powered = match power {
            0 => state >= 2,
            1 => false,
            2 | 3 => true,
            _ => return Err(Fail::Shape),
        };
        let mut sim_fields = Fields::from([("Present", Field::Flag(present))]);
        let mut selected = false;
        if present {
            let proxy = crate::pinned::proxy(self.connection, self.peer.owner, sim);
            // Reading only Active avoids importing IMSI and card identifiers.
            // Active represents selection. A deactivated or PIN-locked SIM
            // object is still a detected card. A missing object is an error.
            let (active,): (Value,) = proxy
                .method_call(PROPS, "Get", (SIM, "Active"))
                .map_err(|_| Fail::Read)?;
            selected = flag(&*active.0)?;
            if let Some(pin) = pin_required(uint(modem, "UnlockRequired")?) {
                sim_fields.insert("PinRequired", label(pin)?);
            }
            if let Some(reg) = raw.get(REG) {
                if reg.contains_key("EnabledFacilityLocks") {
                    let locks = uint(reg, "EnabledFacilityLocks")?;
                    // Bit 1 is fixed dialling, not PIN2. The remaining
                    // facilities are PIN locks from MMModem3gppFacility.
                    let names = [
                        (0, "pin"),
                        (2, "phone"),
                        (3, "firstphone"),
                        (4, "network"),
                        (5, "netsub"),
                        (6, "service"),
                        (7, "corp"),
                    ]
                    .into_iter()
                    .filter(|(index, _)| locks & (1 << index) != 0)
                    .map(|(_, name)| name.to_owned())
                    .collect();
                    sim_fields.insert("LockedPins", Field::List(names));
                }
            }
        }
        let mut interfaces = vec![OF_SIM.to_owned()];
        let mut features = vec!["sim".to_owned()];
        let mut properties = BTreeMap::from([(OF_SIM, sim_fields)]);
        let mut registered = false;
        let mut roaming = false;
        let mut lte = false;
        let online = powered && state >= 6;
        if let Some(reg) = raw.get(REG).filter(|_| online && selected) {
            let (net, r, ro, lt) = network(modem, reg)?;
            registered = r;
            roaming = ro;
            lte = lt;
            interfaces.push(OF_NETWORK.to_owned());
            features.push("net".to_owned());
            properties.insert(OF_NETWORK, net);
        }
        let mut fields = Fields::from([
            ("Powered", Field::Flag(powered)),
            ("Online", Field::Flag(online)),
            ("Lockdown", Field::Flag(false)),
            ("Name", Field::Text(format!("A22x SIM {}", slot.number()))),
            ("Interfaces", Field::List(interfaces)),
            ("Features", Field::List(features)),
            ("Type", label(if self.test { "test" } else { "hardware" })?),
        ]);
        for key in ["Manufacturer", "Model", "Revision"] {
            if modem.contains_key(key) {
                let v = text(modem, key)?;
                if !v.is_empty() {
                    fields.insert(key, label(v)?);
                }
            }
        }
        if lte || uint(modem, "CurrentCapabilities")? & 8 != 0 {
            fields.insert("Capabilities", Field::List(vec!["lte".to_owned()]));
        }
        properties.insert(OF_MODEM, fields);
        Ok(Line {
            modem: source,
            sim: sim.to_owned().into(),
            properties,
            registered,
            roaming,
            lte,
        })
    }
}

pub fn read(connection: &Connection, peer: &Peer<'_>, test: bool) -> Result<Lines> {
    let proxy = crate::pinned::proxy(connection, peer.owner, ROOT);
    let (objects,): (Managed,) = proxy
        .method_call(OM, "GetManagedObjects", ())
        .map_err(|_| Fail::Read)?;
    let reader = Read {
        connection,
        peer,
        test,
    };
    let mut lines = Lines::new();
    let mut cards = BTreeSet::new();
    for (source, interfaces) in objects {
        let Some(modem) = interfaces.get(MODEM) else {
            continue;
        };
        let Some(slot) = project_slot(modem)? else {
            continue;
        };
        if !source.starts_with("/org/freedesktop/ModemManager1/Modem/") || lines.contains_key(&slot)
        {
            return Err(Fail::Shape);
        }
        let line = reader.line(slot, source, modem, &interfaces)?;
        if &*line.sim != "/" && !cards.insert(line.sim.clone()) {
            return Err(Fail::Shape);
        }
        lines.insert(slot, line);
    }
    peer.verify(connection).map_err(|_| Fail::Owner)?;
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registration_states_and_unrepresentable_technology() {
        for code in [1, 6, 9] {
            assert_eq!(registration(code), "registered");
        }
        for code in [5, 7, 10] {
            assert_eq!(registration(code), "roaming");
        }
        for code in [4, 12, u32::MAX] {
            assert_eq!(registration(code), "unknown");
        }
        assert_eq!(technology(1 << 15), None);
        assert_eq!(technology(1 << 16), Some("lte"));
        assert_eq!(technology(1 << 17), Some("lte"));
        assert_eq!(technology((1 << 14) | (1 << 15)), Some("lte"));
        assert_eq!(technology(u32::MAX), None);
    }
}
