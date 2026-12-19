//! Borrowed, typed views of NetworkManager replies. Preserve repeated keys,
//! absent fields and bad types at the adapter. Never fetch secrets.
use crate::{need, profile_slot, Error, Slot, DEVICE_IDS, IFACE, MODEMS, SIM_IDS};

pub const ROOT: &str = "/org/freedesktop/NetworkManager";

#[derive(Clone, Copy)]
pub enum Value<'a> {
    Bool(bool),
    U32(u32),
    U64(u64),
    I64(i64),
    Text(&'a str),
    Object(&'a str),
    Paths(&'a [&'a str]),
    Pair(u32, u32),
    Other,
}

pub type Properties<'a> = &'a [(&'a str, Value<'a>)];
pub type Sections<'a> = &'a [(&'a str, Properties<'a>)];

fn lookup<'a, T: Copy>(items: &'a [(&'a str, T)], name: &str) -> Result<Option<T>, Error> {
    let mut matched = items.iter().filter(|(k, _)| *k == name);
    let item = matched.next().map(|(_, v)| *v);
    need(matched.next().is_none())?;
    Ok(item)
}

pub(crate) trait Fields<'a> {
    fn text(self, key: &str) -> Result<&'a str, Error>;
    fn optional_text(self, key: &str) -> Result<&'a str, Error>;
    fn object(self, key: &str) -> Result<&'a str, Error>;
    fn flag(self, key: &str) -> Result<bool, Error>;
    fn default_flag(self, key: &str, default: bool) -> Result<bool, Error>;
    fn number(self, key: &str) -> Result<u32, Error>;
    fn pair(self, key: &str) -> Result<(u32, u32), Error>;
    fn paths(self, key: &str, kind: &str) -> Result<Vec<&'a str>, Error>;
}

impl<'a> Fields<'a> for Properties<'a> {
    fn text(self, key: &str) -> Result<&'a str, Error> {
        match lookup(self, key)? {
            Some(Value::Text(s)) => Ok(s),
            _ => Err(Error::Protocol),
        }
    }
    fn optional_text(self, key: &str) -> Result<&'a str, Error> {
        match lookup(self, key)? {
            Some(Value::Text(s)) => Ok(s),
            None => Ok(""),
            _ => Err(Error::Protocol),
        }
    }
    fn object(self, key: &str) -> Result<&'a str, Error> {
        match lookup(self, key)? {
            Some(Value::Object(s)) => Ok(s),
            _ => Err(Error::Protocol),
        }
    }
    fn flag(self, key: &str) -> Result<bool, Error> {
        match lookup(self, key)? {
            Some(Value::Bool(b)) => Ok(b),
            _ => Err(Error::Protocol),
        }
    }
    fn default_flag(self, key: &str, default: bool) -> Result<bool, Error> {
        match lookup(self, key)? {
            Some(Value::Bool(b)) => Ok(b),
            None => Ok(default),
            _ => Err(Error::Protocol),
        }
    }
    fn number(self, key: &str) -> Result<u32, Error> {
        match lookup(self, key)? {
            Some(Value::U32(v)) => Ok(v),
            _ => Err(Error::Protocol),
        }
    }
    fn pair(self, key: &str) -> Result<(u32, u32), Error> {
        match lookup(self, key)? {
            Some(Value::Pair(a, b)) => Ok((a, b)),
            _ => Err(Error::Protocol),
        }
    }
    fn paths(self, key: &str, kind: &str) -> Result<Vec<&'a str>, Error> {
        let Some(Value::Paths(paths)) = lookup(self, key)? else {
            return Err(Error::Protocol);
        };
        need(paths.len() <= 64 && paths.iter().all(|p| valid_path(p, kind)))?;
        let mut paths = paths.to_vec();
        paths.sort_unstable();
        need(!paths.windows(2).any(|p| p[0] == p[1]))?;
        Ok(paths)
    }
}

/// A missing or wrongly typed VersionId is never substituted with zero.
pub fn version_id(meta: Properties<'_>) -> Result<u64, Error> {
    match lookup(meta, "VersionId")? {
        Some(Value::U64(v)) => Ok(v),
        _ => Err(Error::Protocol),
    }
}

pub(crate) fn valid_path(path: &str, kind: &str) -> bool {
    path.strip_prefix(ROOT)
        .and_then(|v| v.strip_prefix('/'))
        .and_then(|v| v.strip_prefix(kind))
        .and_then(|v| v.strip_prefix('/'))
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

pub fn nm_caller(sender: &str, owner: &str) -> bool {
    sender.starts_with(':') && sender == owner
}

pub(crate) fn online(root: Properties<'_>) -> Result<bool, Error> {
    Ok(root.flag("NetworkingEnabled")?
        && root.flag("WwanEnabled")?
        && root.flag("WwanHardwareEnabled")?)
}

#[derive(Clone, Copy)]
pub struct Connection<'a> {
    pub path: &'a str,
    /// VersionId sampled before GetSettings. A directed transport verifies
    /// the same value again after reading the profile.
    pub version: u64,
    pub sections: Sections<'a>,
    /// Required for every profile used by choice, PREPARE or recovery.
    pub rechecked: Option<u64>,
}

impl<'a> Connection<'a> {
    pub(crate) fn choice(&self) -> Result<Option<(Slot, bool, bool)>, Error> {
        let con = lookup(self.sections, "connection")?.ok_or(Error::Protocol)?;
        let gsm = lookup(self.sections, "gsm")?;
        let ip = lookup(self.sections, "ipv4")?;
        if con.text("type")? != "gsm" {
            return Ok(None);
        }
        let Some(gsm) = gsm else { return Ok(None) };
        let Some(slot) = profile_slot(
            gsm.optional_text("device-id")?,
            con.optional_text("interface-name")?,
            gsm.optional_text("sim-id")?,
        ) else {
            return Ok(None);
        };
        let auto = con.default_flag("autoconnect", true)?;
        let high = match lookup(ip.unwrap_or_default(), "route-metric")? {
            Some(Value::I64(metric)) => metric == 1040,
            None => false,
            _ => return Err(Error::Protocol),
        };
        need(self.version != 0 && self.rechecked == Some(self.version))?;
        Ok(Some((slot, auto, high)))
    }
}

#[derive(Clone, Copy)]
pub struct Device<'a> {
    pub path: &'a str,
    pub props: Properties<'a>,
    pub modem: Properties<'a>,
}

#[derive(Clone, Copy)]
pub struct Active<'a> {
    pub path: &'a str,
    pub props: Properties<'a>,
}

/// Evaluate a complete Devices list. Any missing read, malformed state or
/// ambiguous path blocks the peer until a new full observation.
pub fn peer_idle(slot: Slot, root: Properties<'_>, devices: &[Device<'_>]) -> bool {
    fn check(slot: Slot, root: Properties<'_>, devices: &[Device<'_>]) -> Result<bool, Error> {
        let paths = root.paths("Devices", "Devices")?;
        need(paths.len() == devices.len())?;
        for path in paths {
            let device = devices
                .iter()
                .find(|d| d.path == path)
                .ok_or(Error::Protocol)?;
            if device.props.text("Udi")? == MODEMS[slot as usize]
                && (40..=120).contains(&device.props.number("State")?)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
    check(slot, root, devices).unwrap_or(false)
}

#[derive(Clone, Copy)]
pub struct Read<'a> {
    /// Unique sender of all replies in this walk.
    pub owner: &'a str,
    pub root: Properties<'a>,
    /// Every device listed by root. Device.Modem is needed only for radio candidates.
    pub devices: &'a [Device<'a>],
    /// In recovery supply every listed active connection. During PREPARE
    /// only the exact active path of the matching device is required.
    pub active: &'a [Active<'a>],
    pub connection: Connection<'a>,
}

impl<'a> Read<'a> {
    pub(crate) fn device(self, path: &str) -> Result<Device<'a>, Error> {
        self.devices
            .iter()
            .copied()
            .find(|d| d.path == path)
            .ok_or(Error::Protocol)
    }

    pub(crate) fn active(self, path: &str) -> Result<Properties<'a>, Error> {
        let mut items = self.active.iter().filter(|d| d.path == path);
        let props = items.next().ok_or(Error::Protocol)?.props;
        need(items.next().is_none())?;
        Ok(props)
    }
}

/// Public MM view for this read. The BOOT contract requires empty sim_id.
/// These fields are never printed and operator codes are never retained.
#[derive(Clone, Copy)]
pub struct Modem<'a> {
    pub device_id: &'a str,
    pub sim_id: &'a str,
    pub sim_operator: &'a str,
    pub network: &'a str,
}

impl Modem<'_> {
    /// Each published device has a distinct software name. An older MM
    /// published no SIM name. A different one is never this slot.
    pub fn matches_slot(self, slot: Slot) -> bool {
        let i = slot as usize;
        (self.sim_id.is_empty() || self.sim_id == SIM_IDS[i]) && self.device_id == DEVICE_IDS[i]
    }
}

fn uuid_valid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_digit() || (b'a'..=b'f').contains(&c)
            }
        })
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Profile<'a> {
    pub path: &'a str,
    pub uuid: &'a str,
    pub version: u64,
    pub pinned: bool,
    pub enabled: bool,
}

/// Validates only policy and binding keys. The adapter supplies the selected
/// settings projection without credentials or APN contents.
pub fn profile<'a>(
    connection: Connection<'a>,
    modem: Modem<'_>,
    slot: Slot,
    per_sim: bool,
    roaming: bool,
    require_slot_port: bool,
) -> Result<Option<Profile<'a>>, Error> {
    need(valid_path(connection.path, "Settings"))?;
    let con = lookup(connection.sections, "connection")?.ok_or(Error::Protocol)?;
    let gsm = lookup(connection.sections, "gsm")?;
    if con.text("type")? != "gsm" {
        return Ok(None);
    }
    let gsm = gsm.ok_or(Error::Protocol)?;
    let uuid = con.text("uuid")?;
    need(uuid_valid(uuid))?;
    let iface = con.optional_text("interface-name")?;
    let dev = gsm.optional_text("device-id")?;
    let id = gsm.optional_text("sim-id")?;
    let pinned = if per_sim {
        profile_slot(dev, iface, id) == Some(slot)
    } else {
        // The single-device adapter retains its explicit physical binding.
        // Never infer a slot from the shared data port.
        !require_slot_port && iface == IFACE && dev == modem.device_id && id.is_empty()
    };
    if !modem.matches_slot(slot) || !pinned || roaming && gsm.default_flag("home-only", false)? {
        return Ok(None);
    }
    for (field, expected) in [
        ("sim-operator-id", modem.sim_operator),
        ("network-id", modem.network),
    ] {
        let restriction = gsm.optional_text(field)?;
        if !restriction.is_empty() && restriction != expected {
            return Ok(None);
        }
    }
    need(connection.version != 0)?;
    Ok(Some(Profile {
        path: connection.path,
        uuid,
        version: connection.version,
        pinned,
        enabled: con.default_flag("autoconnect", true)?,
    }))
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct Link<'a> {
    pub owner: &'a str,
    pub device: &'a str,
    pub profile: Profile<'a>,
    pub active: &'a str,
}

pub(crate) struct Bound {
    owner: Box<str>,
    device: Box<str>,
    path: Box<str>,
    uuid: Box<str>,
    version: u64,
    pinned: bool,
    active: Box<str>,
}

impl Bound {
    pub fn store(link: Link<'_>) -> Self {
        Self {
            owner: link.owner.into(),
            device: link.device.into(),
            path: link.profile.path.into(),
            uuid: link.profile.uuid.into(),
            version: link.profile.version,
            pinned: link.profile.pinned,
            active: link.active.into(),
        }
    }

    pub fn link(&self) -> Link<'_> {
        Link {
            owner: &self.owner,
            device: &self.device,
            active: &self.active,
            profile: Profile {
                path: &self.path,
                uuid: &self.uuid,
                version: self.version,
                pinned: self.pinned,
                enabled: true,
            },
        }
    }
}
