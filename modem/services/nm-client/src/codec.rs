//! Parse only the fields needed for policy. In particular we never retain
//! whole GetSettings replies, convert unknown variants, or fetch secrets.
use crate::{
    need,
    policy::{
        nm::{self, Value},
        profile_slot, DEVICE_IDS, SIM_IDS,
    },
    Error,
};
use dbus::{
    arg::{ArgType, Iter},
    Message, Path,
};

pub type Text = Box<str>;
type Fields<'a> = Vec<(&'static str, Value<'a>)>;
type Schema = &'static [(&'static str, &'static str)];

pub const ROOT: Schema = &[
    ("NetworkingEnabled", "b"),
    ("WwanEnabled", "b"),
    ("WwanHardwareEnabled", "b"),
    ("Devices", "ao"),
    ("ActiveConnections", "ao"),
];
pub const DEVICE: Schema = &[
    ("Udi", "s"),
    ("Interface", "s"),
    ("DeviceType", "u"),
    ("Managed", "b"),
    ("Autoconnect", "b"),
    ("AvailableConnections", "ao"),
    ("ActiveConnection", "o"),
    ("State", "u"),
    ("StateReason", "(uu)"),
    ("IpInterface", "s"),
];
pub const RADIO: Schema = &[("DeviceId", "s")];
pub const ACTIVE: Schema = &[
    ("Type", "s"),
    ("State", "u"),
    ("Connection", "o"),
    ("Devices", "ao"),
    ("Uuid", "s"),
];
const VERSION: Schema = &[("VersionId", "t")];
const CON: Schema = &[
    ("type", "s"),
    ("uuid", "s"),
    ("autoconnect", "b"),
    ("interface-name", "s"),
];
const GSM: Schema = &[
    ("sim-id", "s"),
    ("device-id", "s"),
    ("home-only", "b"),
    ("network-id", "s"),
    ("sim-operator-id", "s"),
];
// Keep only the keys used to validate an Internet route preference.
// In particular, do not materialize addresses or DNS server lists.
const IP: Schema = &[
    ("method", "s"),
    ("route-metric", "x"),
    ("never-default", "b"),
];

fn bounded(s: &str) -> Result<Text, Error> {
    if s.len() > 1024 {
        return Err(Error::TooMany);
    }
    Ok(s.into())
}

pub fn exact(m: &Message, signature: &str) -> Result<(), Error> {
    let mut it = m.iter_init();
    if signature.is_empty() {
        return need(it.arg_type() == ArgType::Invalid);
    }
    need(it.arg_type() != ArgType::Invalid && &*it.signature() == signature && !it.next())
}

fn contents<'a>(it: &mut Iter<'a>, kind: ArgType) -> Result<Iter<'a>, Error> {
    it.recurse(kind).ok_or(Error::Protocol)
}

pub fn valid_path(path: &str, kind: &str) -> bool {
    path.strip_prefix(nm::ROOT)
        .and_then(|s| s.strip_prefix('/'))
        .and_then(|s| s.strip_prefix(kind))
        .and_then(|s| s.strip_prefix('/'))
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

fn paths(it: &mut Iter<'_>, kind: &str, limit: usize) -> Result<Vec<Text>, Error> {
    let mut array = contents(it, ArgType::Array)?;
    let mut out = Vec::new();
    while array.arg_type() != ArgType::Invalid {
        if out.len() >= limit {
            return Err(Error::TooMany);
        }
        let path: Path<'_> = array.read().map_err(|_| Error::Protocol)?;
        need(valid_path(&path, kind))?;
        out.push(bounded(&path)?);
    }
    out.sort_unstable();
    need(!out.windows(2).any(|p| p[0] == p[1]))?;
    Ok(out)
}

pub fn list(m: &Message) -> Result<Vec<Text>, Error> {
    exact(m, "ao")?;
    paths(&mut m.iter_init(), "Settings", 256)
}

enum Item {
    Plain(Value<'static>),
    Text(Text),
    Object(Text),
    Paths(Vec<Text>),
}

fn parse(name: &str, sig: &str, it: &mut Iter<'_>) -> Result<Item, Error> {
    need(&*it.signature() == sig)?;
    let bad = Error::Protocol;
    Ok(match sig {
        "s" => {
            let text: &str = it.get().ok_or(bad)?;
            // Never copy subscriber identifiers or unknown hardware names.
            // Only the two slot names are known. A card number is not.
            if !text.is_empty()
                && (name == "sim-id" && !SIM_IDS.contains(&text)
                    || matches!(name, "device-id" | "DeviceId") && !DEVICE_IDS.contains(&text))
            {
                Item::Plain(Value::Text("foreign"))
            } else {
                Item::Text(bounded(text)?)
            }
        }
        "o" => Item::Object(bounded(&it.get::<Path<'_>>().ok_or(bad)?)?),
        "b" => Item::Plain(Value::Bool(it.get().ok_or(bad)?)),
        "u" => Item::Plain(Value::U32(it.get().ok_or(bad)?)),
        "t" => Item::Plain(Value::U64(it.get().ok_or(bad)?)),
        "x" => Item::Plain(Value::I64(it.get().ok_or(bad)?)),
        "(uu)" => {
            let (a, b) = it.get().ok_or(bad)?;
            Item::Plain(Value::Pair(a, b))
        }
        "ao" => Item::Paths(paths(
            it,
            match name {
                "Devices" => "Devices",
                "ActiveConnections" => "ActiveConnection",
                "AvailableConnections" => "Settings",
                _ => return Err(bad),
            },
            64,
        )?),
        _ => return Err(bad),
    })
}

#[derive(Default)]
pub struct Props(Vec<(&'static str, Item)>);

impl Props {
    fn decode(it: &mut Iter<'_>, schema: Schema) -> Result<Self, Error> {
        let mut array = contents(it, ArgType::Array)?;
        let mut values = Vec::new();
        let mut count = 0;
        while array.arg_type() != ArgType::Invalid {
            count += 1;
            if count > 512 {
                return Err(Error::TooMany);
            }
            let mut field = contents(&mut array, ArgType::DictEntry)?;
            let name: &str = field.read().map_err(|_| Error::Protocol)?;
            if let Some(&(key, sig)) = schema.iter().find(|(k, _)| *k == name) {
                need(!values.iter().any(|(k, _)| *k == key))?;
                let mut value = contents(&mut field, ArgType::Variant)?;
                values.push((key, parse(key, sig, &mut value)?));
            }
            array.next();
        }
        Ok(Self(values))
    }

    pub fn from(m: &Message, schema: Schema) -> Result<Self, Error> {
        exact(m, "a{sv}")?;
        Self::decode(&mut m.iter_init(), schema)
    }

    fn item(&self, key: &str) -> Option<&Item> {
        self.0.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }

    pub fn text(&self, key: &str) -> Result<&str, Error> {
        match self.item(key) {
            Some(Item::Text(v) | Item::Object(v)) => Ok(v),
            Some(Item::Plain(Value::Text(v))) => Ok(v),
            _ => Err(Error::Protocol),
        }
    }

    pub fn number(&self, key: &str) -> Result<u32, Error> {
        match self.item(key) {
            Some(Item::Plain(Value::U32(v))) => Ok(*v),
            _ => Err(Error::Protocol),
        }
    }

    pub fn state_reason(&self) -> Result<(u32, u32), Error> {
        match self.item("StateReason") {
            Some(Item::Plain(Value::Pair(state, reason))) => Ok((*state, *reason)),
            _ => Err(Error::Protocol),
        }
    }

    pub fn inactive_interface(&self) -> bool {
        self.item("IpInterface").is_none()
            || matches!(self.text("IpInterface"), Ok("" | crate::policy::IFACE))
    }

    pub fn flag(&self, key: &str) -> Result<bool, Error> {
        match self.item(key) {
            Some(Item::Plain(Value::Bool(v))) => Ok(*v),
            _ => Err(Error::Protocol),
        }
    }

    pub fn paths(&self, key: &str) -> Result<&[Text], Error> {
        match self.item(key) {
            Some(Item::Paths(v)) => Ok(v),
            _ => Err(Error::Protocol),
        }
    }

    pub fn path_refs(&self) -> Vec<Vec<&str>> {
        self.0
            .iter()
            .filter_map(|(_, item)| match item {
                Item::Paths(paths) => Some(paths.iter().map(AsRef::as_ref).collect()),
                _ => None,
            })
            .collect()
    }

    /// The separate path lists back the nested borrowed arrays until
    /// network-core returns. Text and path contents remain single-copy.
    pub fn fields<'a>(&'a self, refs: &'a [Vec<&'a str>]) -> Fields<'a> {
        let mut lists = refs.iter();
        self.0
            .iter()
            .map(|(key, item)| {
                let value = match item {
                    Item::Plain(v) => *v,
                    Item::Object(v) => Value::Object(v),
                    Item::Text(v) => Value::Text(v),
                    Item::Paths(_) => lists.next().map_or(Value::Other, |v| Value::Paths(v)),
                };
                (*key, value)
            })
            .collect()
    }
}

pub fn version(m: &Message) -> Result<u64, Error> {
    match Props::from(m, VERSION)?.item("VersionId") {
        Some(Item::Plain(Value::U64(v))) => Ok(*v),
        _ => Err(Error::Protocol),
    }
}

/// Parse sections without a HashMap so duplicate keys cannot be lost.
pub struct Profile {
    pub path: Text,
    pub version: u64,
    pub rechecked: Option<u64>,
    sections: Vec<(&'static str, Props)>,
}

impl Profile {
    pub fn uuid(&self) -> Result<&str, Error> {
        self.sections
            .iter()
            .find(|(name, _)| *name == "connection")
            .ok_or(Error::Protocol)?
            .1
            .text("uuid")
    }

    pub fn decode(m: &Message, path: Text, version: u64, choice: bool) -> Result<Self, Error> {
        exact(m, "a{sa{sv}}")?;
        let mut sections = Vec::new();
        let mut array = contents(&mut m.iter_init(), ArgType::Array)?;
        let mut count = 0;
        while array.arg_type() != ArgType::Invalid {
            count += 1;
            if count > 128 {
                return Err(Error::TooMany);
            }
            let mut entry = contents(&mut array, ArgType::DictEntry)?;
            let s: &str = entry.read().map_err(|_| Error::Protocol)?;
            let schema: Option<(&'static str, Schema)> = match (s, choice) {
                ("connection", true) => Some((
                    "connection",
                    &[("type", "s"), ("autoconnect", "b"), ("interface-name", "s")],
                )),
                ("gsm", true) => Some(("gsm", &[("sim-id", "s"), ("device-id", "s")])),
                ("ipv4", true) => Some(("ipv4", IP)),
                ("ipv6", true) => Some(("ipv6", IP)),
                ("connection", false) => Some(("connection", CON)),
                ("gsm", false) => Some(("gsm", GSM)),
                _ => None,
            };
            if let Some((name, keys)) = schema {
                need(!sections.iter().any(|(k, _)| *k == name))?;
                sections.push((name, Props::decode(&mut entry, keys)?));
            }
            array.next();
        }
        Ok(Self {
            path,
            version,
            rechecked: None,
            sections,
        })
    }

    pub fn used(&self) -> Result<bool, Error> {
        let section = |name| {
            self.sections
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, props)| props)
        };
        let con = section("connection").ok_or(Error::Protocol)?;
        if con.text("type")? != "gsm" {
            return Ok(false);
        }
        let Some(gsm) = section("gsm") else {
            return Ok(false);
        };
        // The decoder has already rejected wrong types and duplicate keys.
        Ok(profile_slot(
            gsm.text("device-id").unwrap_or(""),
            con.text("interface-name").unwrap_or(""),
            gsm.text("sim-id").unwrap_or(""),
        )
        .is_some())
    }

    pub fn fields(&self) -> Vec<(&'static str, Fields<'_>)> {
        self.sections
            .iter()
            .map(|(key, props)| (*key, props.fields(&[])))
            .collect()
    }

    pub fn view<'a>(&'a self, sections: nm::Sections<'a>) -> nm::Connection<'a> {
        nm::Connection {
            path: &self.path,
            version: self.version,
            rechecked: self.rechecked,
            sections,
        }
    }
}

pub fn changed(m: &Message) -> Result<Option<bool>, Error> {
    let mut it = m.iter_init();
    let iface: &str = it.read().map_err(|_| Error::Protocol)?;
    need(iface == crate::NM && it.arg_type() == ArgType::Array && &*it.signature() == "a{sv}")?;
    let fields = Props::decode(&mut it, &[("WwanEnabled", "b")]);
    need(it.next() && &*it.signature() == "as")?;
    let mut invalidated = contents(&mut it, ArgType::Array)?;
    let mut stale = false;
    while invalidated.arg_type() != ArgType::Invalid {
        let name: &str = invalidated.read().map_err(|_| Error::Protocol)?;
        stale |= name == "WwanEnabled";
    }
    need(!it.next())?;
    // An invalidation supplies no replacement value. In particular a
    // contradictory signal cannot preserve or mint a deferred permission.
    if stale {
        return Err(Error::Stale);
    }
    Ok(fields?.flag("WwanEnabled").ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::arg::{IterAppend, Variant};

    fn base() -> Message {
        Message::new_signal("/test", "org.example.Test", "Sample").unwrap()
    }

    #[test]
    fn duplicate_variant_keys_and_wrong_signatures_are_rejected() {
        let mut m = base();
        IterAppend::new(&mut m).append_dict(&"s".into(), &"v".into(), |dict| {
            for _ in 0..2 {
                dict.append_dict_entry(|e| {
                    e.append("VersionId");
                    e.append(Variant(9u64));
                });
            }
        });
        assert_eq!(version(&m), Err(Error::Protocol));
        let m = base().append1(std::collections::HashMap::from([(
            "VersionId",
            Variant(1u32),
        )]));
        assert_eq!(version(&m), Err(Error::Protocol));
        let extra = base().append2(
            std::collections::HashMap::from([("VersionId", Variant(1u64))]),
            true,
        );
        assert_eq!(version(&extra), Err(Error::Protocol));
        assert_eq!(version(&base()), Err(Error::Protocol));
    }

    #[test]
    fn oversized_or_foreign_paths_are_not_used_as_call_destinations() {
        let paths: Vec<_> = (0..257)
            .map(|i| Path::new(format!("{}/Settings/{i}", nm::ROOT)).unwrap())
            .collect();
        assert_eq!(list(&base().append1(paths)), Err(Error::TooMany));
        let other = Path::new(format!("{}/Devices/1", nm::ROOT)).unwrap();
        assert_eq!(list(&base().append1(vec![other])), Err(Error::Protocol));
        assert_eq!(
            list(&base().append1(Vec::<String>::new())),
            Err(Error::Protocol)
        );
    }

    #[test]
    fn foreign_sim_value_and_unrelated_variant_are_discarded() {
        let mut m = base();
        IterAppend::new(&mut m).append_dict(&"s".into(), &"v".into(), |dict| {
            dict.append_dict_entry(|e| {
                e.append("sim-id");
                e.append(Variant("unrelated-test-card"));
            });
            dict.append_dict_entry(|e| {
                e.append("unrelated");
                e.append(Variant(vec![8u8; 5000]));
            });
        });
        let p = Props::from(&m, GSM).unwrap();
        assert_eq!(p.text("sim-id"), Ok("foreign"));
        assert_eq!(p.0.len(), 1);
    }
}
