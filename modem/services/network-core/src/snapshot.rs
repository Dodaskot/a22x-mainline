use crate::{
    need,
    nm::{nm_caller, online, profile, Fields, Link, Modem, Properties, Read},
    Error, Mode, Slot, IFACE, MODEMS, PORTS,
};

pub(super) struct Policy<'a> {
    pub owner: &'a str,
    pub mode: Mode,
    pub slot: Slot,
    pub modem: Modem<'a>,
    pub roaming: bool,
    pub per_sim: bool,
    pub previous: Option<Link<'a>>,
    pub resumed: bool,
}

#[derive(PartialEq, Eq)]
pub(super) struct Snapshot<'a> {
    pub link: Link<'a>,
    pub(super) devices: Vec<&'a str>,
    pub(super) active: Vec<&'a str>,
    pub(super) available: Vec<&'a str>,
    pub(super) reason: u32,
}

fn port(slot: Slot, per_sim: bool) -> &'static str {
    if per_sim {
        PORTS[slot as usize]
    } else {
        IFACE
    }
}

pub(super) fn snapshot<'a>(read: Read<'a>, policy: &Policy<'_>) -> Result<Snapshot<'a>, Error> {
    let owner = read.owner;
    need(owner == policy.owner)?;
    if !online(read.root)? {
        return Err(Error::Rejected);
    }
    let devices = read.root.paths("Devices", "Devices")?;
    let active_paths = read.root.paths("ActiveConnections", "ActiveConnection")?;
    need(devices.len() == read.devices.len() && active_paths.len() == read.active.len())?;
    let mut matched = None;
    for &path in &devices {
        let device = read.device(path)?;
        let dev = device.props;
        let name = dev.text("Interface")?;
        let same_if = name == port(policy.slot, policy.per_sim);
        let same_udi = dev.text("Udi")? == MODEMS[policy.slot as usize];
        if dev.number("DeviceType")? != 8 {
            need(!same_if && !same_udi && name != IFACE)?;
            continue;
        }
        let same_id = device.modem.text("DeviceId")? == policy.modem.device_id;
        if same_if || same_udi || same_id {
            need(matched.is_none() && same_if && same_udi && same_id)?;
            matched = Some((path, dev));
        }
    }
    let (device, dev) = matched.ok_or(Error::Protocol)?;
    if !dev.flag("Managed")? || !dev.flag("Autoconnect")? {
        return Err(Error::Rejected);
    }
    let available = dev.paths("AvailableConnections", "Settings")?;
    need(!available.is_empty())?;
    let active = dev.object("ActiveConnection")?;
    let state = dev.number("State")?;
    let (phase, reason) = dev.pair("StateReason")?;
    need(phase == state && state == if active == "/" { 30 } else { 100 })?;
    let mut attached = None;
    for &path in &active_paths {
        let item = read.active(path)?;
        if item.text("Type")? != "gsm" {
            continue;
        }
        let bound = item.paths("Devices", "Devices")?;
        let profile = item.object("Connection")?;
        if bound.contains(&device) || path == active {
            need(
                bound == [device]
                    && path == active
                    && available.contains(&profile)
                    && item.number("State")? == 2
                    && dev.text("IpInterface")? == IFACE,
            )?;
            attached = Some((profile, item.text("Uuid")?));
        } else {
            // A different device must not be using a profile available to this one.
            need(!available.contains(&profile))?;
        }
    }

    let expected_id = if active != "/" {
        if reason != 0 {
            return Err(Error::Rejected);
        }
        let (path, id) = attached.ok_or(Error::Protocol)?;
        need(read.connection.path == path)?;
        Some(id)
    } else {
        need(
            policy.mode == Mode::Up
                && attached.is_none()
                && matches!(dev.optional_text("IpInterface")?, "" | IFACE),
        )?;
        if !matches!(reason, 0 | 25) && !(reason == 39 && policy.resumed) {
            return Err(Error::Rejected);
        }
        let saved = policy.previous.ok_or(Error::Protocol)?;
        need(
            available.contains(&saved.profile.path) && saved.profile.path == read.connection.path,
        )?;
        None
    };
    need(read.connection.rechecked == Some(read.connection.version))?;
    let profile = profile(
        read.connection,
        policy.modem,
        policy.slot,
        policy.per_sim,
        policy.roaming,
        false,
    )?
    .filter(|p| p.enabled)
    .ok_or(Error::Rejected)?;
    need(profile.pinned)?;
    let link = Link {
        owner,
        device,
        profile,
        active,
    };
    if let Some(id) = expected_id {
        need(profile.uuid == id && (policy.mode == Mode::Watch || policy.previous == Some(link)))?;
    } else {
        let mut saved = policy.previous.ok_or(Error::Protocol)?;
        saved.active = "/";
        need(saved == link)?;
    }
    Ok(Snapshot {
        link,
        devices,
        active: active_paths,
        available,
        reason,
    })
}

/// Final directed reads of the exact profile and device after both walks.
pub struct FinalRead<'a> {
    pub owner: &'a str,
    pub path: &'a str,
    pub version: u64,
    pub device: &'a str,
    pub props: Properties<'a>,
}

impl Snapshot<'_> {
    fn check(&self, end: FinalRead<'_>, slot: Slot, per_sim: bool) -> Result<(), Error> {
        let link = self.link;
        let dev = end.props;
        let expected = if link.active == "/" { 30 } else { 100 };
        need(
            end.path == link.profile.path
                && end.version == link.profile.version
                && end.device == link.device
                && dev.object("ActiveConnection")? == link.active
                && dev.text("Udi")? == MODEMS[slot as usize]
                && dev.text("Interface")? == port(slot, per_sim)
                && dev.number("DeviceType")? == 8
                && if link.active == "/" {
                    matches!(dev.optional_text("IpInterface")?, "" | IFACE)
                } else {
                    dev.text("IpInterface")? == IFACE
                }
                && dev.number("State")? == expected
                && dev.pair("StateReason")? == (expected, self.reason)
                && dev.paths("AvailableConnections", "Settings")? == self.available,
        )?;
        if !dev.flag("Autoconnect")? || !dev.flag("Managed")? {
            return Err(Error::Rejected);
        }
        need(end.owner == link.owner)
    }
}

/// Two full walks and final directed reads must describe one stable link.
pub(super) fn checked_pair<'a>(
    policy: Policy<'_>,
    first: Read<'a>,
    second: Read<'a>,
    end: FinalRead<'_>,
) -> Result<Link<'a>, Error> {
    need(nm_caller(policy.owner, end.owner))?;
    let a = snapshot(first, &policy)?;
    let b = snapshot(second, &policy)?;
    need(a == b)?;
    a.check(end, policy.slot, policy.per_sim)?;
    Ok(a.link)
}
