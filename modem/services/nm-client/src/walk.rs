//! A single ordered walk. Requests contain only a path and an interface.
//! At most one read is outstanding, even for the 256-profile choice case.
use crate::{
    call,
    codec::{self, Profile, Props, Text},
    need,
    policy::{self, nm, IFACE, MODEMS, PORTS},
    Error, Goal, Grant, Slot, ACTIVE, CONNECTION, DEVICE, MODEM, NM, PROPS, SETTINGS,
    SETTINGS_PATH,
};
use dbus::Message;

pub(crate) enum Step {
    List,
    ChoiceVersion(usize),
    ChoiceSettings(usize, u64),
    ChoiceAgain(usize),
    Root,
    Device(usize),
    Radio(usize),
    Active(Text),
    Version(Text),
    Settings(Text, u64),
    RecheckVersion,
    FinalVersion,
    FinalActive,
    FinalDevice,
    FinalRadio,
}

#[derive(Default)]
struct Radio {
    path: Text,
    fields: Props,
    modem: Props,
}

#[derive(Default)]
pub(crate) struct Walk {
    pub root: Props,
    devices: Vec<Radio>,
    active: Vec<(Text, Props)>,
    pub profile: Option<Profile>,
    matched: Option<usize>,
}

// Legacy mode exposes one MM data object for the currently selected lane.
// This changes only the expected Udi. The physical Binding never changes.
fn device_slot(slot: Slot, port: &str) -> Slot {
    if port == IFACE {
        Slot::One
    } else {
        slot
    }
}

impl Walk {
    fn device(&self) -> Result<&Radio, Error> {
        self.matched
            .and_then(|i| self.devices.get(i))
            .ok_or(Error::WrongState)
    }

    pub fn path(&self) -> Result<&str, Error> {
        Ok(&self.device()?.path)
    }
    pub fn active(&self) -> Result<&str, Error> {
        self.device()?.fields.text("ActiveConnection")
    }

    // The usual peer_idle() is deliberately conservative on a missing
    // observation. Its negation is not evidence that a device may be closed.
    pub(super) fn busy_peer(&self, slot: Slot) -> Result<(&str, &str, u32), Error> {
        let paths = self.root.paths("Devices")?;
        need(paths.len() == self.devices.len())?;
        let mut found = None;
        for (path, device) in paths.iter().zip(&self.devices) {
            need(path == &device.path)?;
            let f = &device.fields;
            let udi = f.text("Udi")? == MODEMS[slot as usize];
            let port = f.text("Interface")? == PORTS[slot as usize];
            let state = f.number("State")?;
            if udi || port {
                need(
                    found.is_none()
                        && udi
                        && port
                        && f.number("DeviceType")? == 8
                        && f.flag("Managed")?
                        && (40..=120).contains(&state),
                )?;
                found = Some((path.as_ref(), f.text("ActiveConnection")?, state));
            }
        }
        let (device, active, state) = found.ok_or(Error::NotFound)?;
        need(
            codec::valid_path(active, "ActiveConnection")
                && self
                    .root
                    .paths("ActiveConnections")?
                    .iter()
                    .any(|a| a.as_ref() == active),
        )?;
        for other in &self.devices {
            if other.path.as_ref() != device {
                need(other.fields.text("ActiveConnection")? != active)?;
            }
        }
        Ok((device, active, state))
    }

    pub fn profile(&self) -> Result<&Profile, Error> {
        self.profile.as_ref().ok_or(Error::WrongState)
    }

    /// Keep all backing storage live for the duration of a policy call.
    pub fn with_devices<T>(&self, f: impl FnOnce(nm::Properties<'_>, &[nm::Device<'_>]) -> T) -> T {
        let root_lists = self.root.path_refs();
        let root = self.root.fields(&root_lists);
        let lists: Vec<_> = self.devices.iter().map(|d| d.fields.path_refs()).collect();
        let fields: Vec<_> = self
            .devices
            .iter()
            .zip(&lists)
            .map(|(d, l)| (d.fields.fields(l), d.modem.fields(&[])))
            .collect();
        let devices: Vec<_> = self
            .devices
            .iter()
            .zip(&fields)
            .map(|(d, (props, modem))| nm::Device {
                path: &d.path,
                props,
                modem,
            })
            .collect();
        f(&root, &devices)
    }

    pub fn with_read<T>(
        &self,
        owner: &str,
        f: impl FnOnce(nm::Read<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let profile = self.profile()?;
        self.with_devices(|root, devices| {
            let lists: Vec<_> = self
                .active
                .iter()
                .map(|(_, props)| props.path_refs())
                .collect();
            let fields: Vec<_> = self
                .active
                .iter()
                .zip(&lists)
                .map(|((_, props), l)| props.fields(l))
                .collect();
            let active: Vec<_> = self
                .active
                .iter()
                .zip(&fields)
                .map(|((path, _), props)| nm::Active { path, props })
                .collect();
            let fields = profile.fields();
            let sections: Vec<_> = fields.iter().map(|(k, v)| (*k, v.as_slice())).collect();
            f(nm::Read {
                owner,
                root,
                devices,
                active: &active,
                connection: profile.view(&sections),
            })
        })
    }

    fn select(&mut self, slot: Slot, port: &str) -> Result<(), Error> {
        // Check the whole radio identity before asking NM for the profile.
        // Another radio claiming just one of these names is ambiguous.
        let mut matched = None;
        let udi = MODEMS[device_slot(slot, port) as usize];
        let id = policy::DEVICE_IDS[slot as usize];
        for (index, d) in self.devices.iter().enumerate() {
            let same_port = d.fields.text("Interface")? == port;
            let same_udi = d.fields.text("Udi")? == udi;
            let same_id = d.fields.number("DeviceType")? == 8 && d.modem.text("DeviceId")? == id;
            if same_port || same_udi || same_id {
                need(matched.is_none() && same_port && same_udi && same_id)?;
                matched = Some(index);
            }
        }
        self.matched = Some(matched.ok_or(Error::NotFound)?);
        Ok(())
    }

    pub(super) fn single_available(&self, path: &str) -> bool {
        matches!(
            self.device().and_then(|d| d.fields.paths("AvailableConnections")),
            Ok([only]) if only.as_ref() == path
        )
    }

    fn available(&self, path: &str) -> Result<(), Error> {
        need(
            codec::valid_path(path, "Settings")
                && self
                    .device()?
                    .fields
                    .paths("AvailableConnections")?
                    .iter()
                    .any(|p| p.as_ref() == path),
        )
    }

    fn active_profile(&self) -> Result<Text, Error> {
        let active = self.active()?;
        let (_, props) = self
            .active
            .iter()
            .find(|(path, _)| path.as_ref() == active)
            .ok_or(Error::WrongState)?;
        let profile = props.text("Connection")?;
        self.available(profile)?;
        Ok(profile.into())
    }
}

#[derive(Default)]
pub(crate) struct End {
    pub version: u64,
    pub device: Props,
    pub active: Props,
    pub radio: Props,
}

/// A release is scoped to the current active object and its exact
/// membership. A device path or settings path alone is never sufficient.
pub(crate) struct Release {
    pub path: Text,
    device: Text,
    profile: Text,
    uuid: Text,
}

impl Release {
    pub fn check(&self, active: &Props) -> Result<(), Error> {
        need(
            active.text("Type")? == "gsm"
                && active.number("State")? == 2
                && active.text("Connection")? == self.profile.as_ref()
                && active.text("Uuid")? == self.uuid.as_ref()
                && active.paths("Devices")? == std::slice::from_ref(&self.device),
        )
    }
}

pub(crate) struct Work {
    pub goal: Goal,
    pub first: Walk,
    pub second: Option<Box<Walk>>,
    pub end: End,
    paths: Vec<Text>,
    profiles: Vec<Profile>,
}

impl Work {
    pub fn new(goal: Goal) -> Self {
        Self {
            goal,
            first: Walk::default(),
            second: None,
            end: End::default(),
            paths: Vec::new(),
            profiles: Vec::new(),
        }
    }

    pub fn start(&self) -> Option<Step> {
        match self.goal {
            Goal::Owner => None,
            Goal::Choice => Some(Step::List),
            _ => Some(Step::Root),
        }
    }

    fn current(&self) -> &Walk {
        self.second.as_deref().unwrap_or(&self.first)
    }

    fn last_device(&self) -> Result<&str, Error> {
        match &self.goal {
            Goal::Recheck(p) => Ok(&p.device),
            _ => self.current().path(),
        }
    }

    fn last_profile(&self) -> Result<&str, Error> {
        match &self.goal {
            Goal::Recheck(p) => Ok(&p.profile),
            _ => Ok(&self.current().profile()?.path),
        }
    }

    pub fn message(&self, owner: &str, step: &Step) -> Result<Message, Error> {
        let values =
            |path: &str, iface: &str| Ok(call(owner, path, PROPS, "GetAll")?.append1(iface));
        match step {
            Step::List => call(owner, SETTINGS_PATH, SETTINGS, "ListConnections"),
            Step::ChoiceVersion(i) => values(&self.paths[*i], CONNECTION),
            Step::ChoiceSettings(i, _) => call(owner, &self.paths[*i], CONNECTION, "GetSettings"),
            Step::ChoiceAgain(i) => values(&self.profiles[*i].path, CONNECTION),
            Step::Root => values(nm::ROOT, NM),
            Step::Device(i) => values(&self.current().root.paths("Devices")?[*i], DEVICE),
            Step::Radio(i) => values(&self.current().devices[*i].path, MODEM),
            Step::Active(path) => values(path, ACTIVE),
            Step::Version(path) => values(path, CONNECTION),
            Step::Settings(path, _) => call(owner, path, CONNECTION, "GetSettings"),
            Step::RecheckVersion | Step::FinalVersion => values(self.last_profile()?, CONNECTION),
            Step::FinalActive => match &self.goal {
                Goal::Recheck(p) => values(&p.active, ACTIVE),
                Goal::Recovery { .. } => values(self.current().active()?, ACTIVE),
                _ => Err(Error::WrongState),
            },
            Step::FinalDevice => values(self.last_device()?, DEVICE),
            Step::FinalRadio => values(self.last_device()?, MODEM),
        }
    }

    fn after_devices(goal: &Goal, walk: &mut Walk) -> Result<Option<Step>, Error> {
        if walk.devices.len() < walk.root.paths("Devices")?.len() {
            return Ok(Some(Step::Device(walk.devices.len())));
        }
        let next = match goal {
            Goal::Peer(_) => return Ok(None),
            Goal::Preparing => {
                walk.select(Slot::Two, PORTS[1])?;
                let active = walk.active()?;
                need(
                    walk.root
                        .paths("ActiveConnections")?
                        .iter()
                        .any(|p| p.as_ref() == active),
                )?;
                Step::Active(active.into())
            }
            Goal::Recovery { per_sim, .. } => {
                walk.select(Slot::One, if *per_sim { PORTS[0] } else { IFACE })?;
                Self::recovery_next(goal, walk)?
            }
            Goal::Target {
                slot,
                port,
                path,
                disconnect,
            } => {
                walk.select(*slot, port)?;
                if *disconnect {
                    Step::FinalDevice
                } else {
                    let profile = match path {
                        Some(path) => path.clone(),
                        None => {
                            // Avoid implicit selection by profile order.
                            let [single] = walk.device()?.fields.paths("AvailableConnections")?
                            else {
                                return Err(Error::WrongState);
                            };
                            single.clone()
                        }
                    };
                    walk.available(&profile)?;
                    Step::Version(profile)
                }
            }
            _ => return Err(Error::WrongState),
        };
        Ok(Some(next))
    }

    fn recovery_next(goal: &Goal, walk: &Walk) -> Result<Step, Error> {
        if let Some(path) = walk.root.paths("ActiveConnections")?.get(walk.active.len()) {
            return Ok(Step::Active(path.clone()));
        }
        let path = if walk.active()? == "/" {
            let Goal::Recovery {
                previous: Some(path),
                ..
            } = goal
            else {
                return Err(Error::WrongState);
            };
            walk.available(path)?;
            path.clone()
        } else {
            walk.active_profile()?
        };
        // A recovery walk is only for the witnessed profile. Do not fetch
        // settings of a replacement activation even if the device is stable.
        if let Goal::Recovery {
            previous: Some(previous),
            ..
        } = goal
        {
            need(previous == &path)?;
        }
        Ok(Step::Version(path))
    }

    pub fn accept(&mut self, step: Step, m: &Message) -> Result<Option<Step>, Error> {
        let walk = self.second.as_deref_mut().unwrap_or(&mut self.first);
        let step = match step {
            Step::List => {
                self.paths = codec::list(m)?;
                if self.paths.is_empty() {
                    return Ok(None);
                }
                Step::ChoiceVersion(0)
            }
            Step::ChoiceVersion(i) => Step::ChoiceSettings(i, codec::version(m)?),
            Step::ChoiceSettings(i, version) => {
                let profile =
                    Profile::decode(m, std::mem::take(&mut self.paths[i]), version, true)?;
                if profile.used()? {
                    self.profiles.push(profile);
                }
                if i + 1 < self.paths.len() {
                    Step::ChoiceVersion(i + 1)
                } else if self.profiles.is_empty() {
                    return Ok(None);
                } else {
                    Step::ChoiceAgain(0)
                }
            }
            Step::ChoiceAgain(i) => {
                let version = codec::version(m)?;
                need(self.profiles[i].version == version)?;
                self.profiles[i].rechecked = Some(version);
                if i + 1 == self.profiles.len() {
                    return Ok(None);
                }
                Step::ChoiceAgain(i + 1)
            }
            Step::Root => {
                let schema = match self.goal {
                    Goal::Wwan => &[("WwanEnabled", "b")][..],
                    Goal::Peer(_) => &[("Devices", "ao"), ("ActiveConnections", "ao")][..],
                    _ => codec::ROOT,
                };
                walk.root = Props::from(m, schema)?;
                if matches!(
                    self.goal,
                    Goal::Preparing
                        | Goal::Recovery { .. }
                        | Goal::Recheck(_)
                        | Goal::Target {
                            disconnect: false,
                            ..
                        }
                ) && !(walk.root.flag("NetworkingEnabled")?
                    && walk.root.flag("WwanEnabled")?
                    && walk.root.flag("WwanHardwareEnabled")?)
                {
                    return Err(Error::Rejected);
                }
                match self.goal {
                    Goal::Wwan => {
                        walk.root.flag("WwanEnabled")?;
                        return Ok(None);
                    }
                    Goal::Recheck(_) => Step::FinalVersion,
                    _ => return Self::after_devices(&self.goal, walk),
                }
            }
            Step::Device(i) => {
                let peer = matches!(self.goal, Goal::Peer(_));
                let fields = Props::from(
                    m,
                    if peer {
                        &[
                            ("Udi", "s"),
                            ("State", "u"),
                            ("Interface", "s"),
                            ("DeviceType", "u"),
                            ("Managed", "b"),
                            ("ActiveConnection", "o"),
                        ]
                    } else {
                        codec::DEVICE
                    },
                )?;
                let radio = !peer && fields.number("DeviceType")? == 8;
                let path = walk.root.paths("Devices")?[i].clone();
                walk.devices.push(Radio {
                    path,
                    fields,
                    modem: Props::default(),
                });
                if !radio {
                    return Self::after_devices(&self.goal, walk);
                }
                Step::Radio(i)
            }
            Step::Radio(i) => {
                walk.devices[i].modem = Props::from(m, codec::RADIO)?;
                return Self::after_devices(&self.goal, walk);
            }
            Step::Active(path) => {
                walk.active.push((path, Props::from(m, codec::ACTIVE)?));
                if matches!(self.goal, Goal::Preparing) {
                    Step::Version(walk.active_profile()?)
                } else {
                    Self::recovery_next(&self.goal, walk)?
                }
            }
            Step::Version(path) => {
                let version = codec::version(m)?;
                if self.second.is_some() {
                    let first = self.first.profile()?;
                    need(first.path == path && first.version == version)?;
                }
                Step::Settings(path, version)
            }
            Step::Settings(path, version) => {
                walk.profile = Some(Profile::decode(m, path, version, false)?);
                Step::RecheckVersion
            }
            Step::RecheckVersion => {
                let version = codec::version(m)?;
                let profile = walk.profile.as_mut().ok_or(Error::WrongState)?;
                need(version > 0 && profile.version == version)?;
                profile.rechecked = Some(version);
                if matches!(self.goal, Goal::Recovery { .. }) {
                    if self.second.is_none() {
                        self.second = Some(Box::default());
                        Step::Root
                    } else {
                        Step::FinalVersion
                    }
                } else {
                    if matches!(self.goal, Goal::Preparing) {
                        return Ok(None);
                    }
                    Step::FinalDevice
                }
            }
            Step::FinalVersion => {
                self.end.version = codec::version(m)?;
                if matches!(self.goal, Goal::Recheck(_))
                    || matches!(self.goal, Goal::Recovery { .. }) && self.current().active()? != "/"
                {
                    Step::FinalActive
                } else {
                    Step::FinalDevice
                }
            }
            Step::FinalActive => {
                self.end.active = Props::from(m, codec::ACTIVE)?;
                Step::FinalDevice
            }
            Step::FinalDevice => {
                self.end.device = Props::from(m, codec::DEVICE)?;
                Step::FinalRadio
            }
            Step::FinalRadio => {
                self.end.radio = Props::from(m, codec::RADIO)?;
                let slot = match self.goal {
                    Goal::Recheck(_) => Slot::Two,
                    Goal::Recovery { .. } => Slot::One,
                    Goal::Target { slot, .. } => slot,
                    _ => return Err(Error::WrongState),
                };
                need(self.end.radio.text("DeviceId")? == policy::DEVICE_IDS[slot as usize])?;
                if matches!(self.goal, Goal::Recovery { .. }) {
                    let active = self.first.active()?;
                    need(
                        self.first.path()? == self.current().path()?
                            && self.current().active()? == active
                            && self.end.device.text("ActiveConnection")? == active,
                    )?;
                    if active != "/" {
                        self.release()?;
                    }
                }
                return Ok(None);
            }
        };
        Ok(Some(step))
    }

    pub fn release(&self) -> Result<Release, Error> {
        let profile = self.first.profile()?;
        let link = Release {
            path: self.first.active()?.into(),
            device: self.first.path()?.into(),
            profile: profile.path.clone(),
            uuid: profile.uuid()?.into(),
        };
        need(codec::valid_path(&link.path, "ActiveConnection"))?;
        for walk in [
            &self.first,
            self.second.as_deref().ok_or(Error::WrongState)?,
        ] {
            let (_, active) = walk
                .active
                .iter()
                .find(|(path, _)| *path == link.path)
                .ok_or(Error::Protocol)?;
            link.check(active)?;
        }
        link.check(&self.end.active)?;
        Ok(link)
    }

    // R1 may schedule another observation of this exact profile when
    // WATCH precedes ACTIVATED. This path does not call Recovery::checked,
    // so prove a neutral inactive device independently. Never infer a
    // reason-39 release, operator restriction or an implicit profile here.
    pub fn inactive(&self, per_sim: bool) -> Result<(), Error> {
        let first = &self.first;
        let second = self.second.as_deref().ok_or(Error::WrongState)?;
        let port = if per_sim { PORTS[0] } else { IFACE };
        let modem = nm::Modem {
            device_id: self.end.radio.text("DeviceId")?,
            sim_id: "",
            sim_operator: "",
            network: "",
        };
        let reason = first.device()?.fields.state_reason()?;
        need(
            matches!(reason, (30, 0 | 25))
                && first.root.paths("Devices")? == second.root.paths("Devices")?
                && first.root.paths("ActiveConnections")?
                    == second.root.paths("ActiveConnections")?,
        )?;
        for props in [
            &first.device()?.fields,
            &second.device()?.fields,
            &self.end.device,
        ] {
            need(
                props.text("Udi")? == MODEMS[0]
                    && props.text("Interface")? == port
                    && props.number("DeviceType")? == 8
                    && props.flag("Managed")?
                    && props.flag("Autoconnect")?
                    && props.number("State")? == 30
                    && props.state_reason()? == reason
                    && props.text("ActiveConnection")? == "/"
                    && props.inactive_interface(),
            )?;
        }
        for walk in [first, second] {
            let profile = walk.profile()?;
            let fields = profile.fields();
            let sections: Vec<_> = fields.iter().map(|(k, v)| (*k, v.as_slice())).collect();
            let checked = nm::profile(
                profile.view(&sections),
                modem,
                Slot::One,
                per_sim,
                false,
                per_sim,
            )?
            .filter(|p| p.enabled && p.pinned)
            .ok_or(Error::Rejected)?;
            need(checked.uuid == first.profile()?.uuid()?)?;
            let device = walk.path()?;
            for (_, active) in &walk.active {
                need(
                    active.text("Connection")? != checked.path
                        && !active
                            .paths("Devices")?
                            .iter()
                            .any(|d| d.as_ref() == device),
                )?;
            }
        }
        Ok(())
    }

    pub fn with_choice<T>(
        &self,
        owner: &str,
        f: impl FnOnce(policy::Choice<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.with_profiles(|rows| f(policy::nm_choice(owner, rows, owner)?))
    }

    pub(super) fn with_profiles<T>(
        &self,
        f: impl FnOnce(&[nm::Connection<'_>]) -> Result<T, Error>,
    ) -> Result<T, Error> {
        need(matches!(self.goal, Goal::Choice))?;
        let fields: Vec<_> = self.profiles.iter().map(Profile::fields).collect();
        let sections: Vec<Vec<_>> = fields
            .iter()
            .map(|s| s.iter().map(|(k, v)| (*k, v.as_slice())).collect())
            .collect();
        let rows: Vec<_> = self
            .profiles
            .iter()
            .zip(&sections)
            .map(|(p, s)| p.view(s))
            .collect();
        f(&rows)
    }

    pub fn latched_idle(&self) -> bool {
        matches!(
            self.goal,
            Goal::Target {
                disconnect: false,
                path: Some(_),
                ..
            }
        ) && self.first.device().is_ok_and(|d| {
            [&d.fields, &self.end.device].into_iter().all(|p| {
                p.flag("Autoconnect") == Ok(false)
                    && p.number("State") == Ok(30)
                    && p.state_reason() == Ok((30, 0))
                    && p.inactive_interface()
                    && p.text("ActiveConnection") == Ok("/")
            })
        })
    }

    pub fn target(
        &self,
        modem: nm::Modem<'_>,
        roaming: bool,
        prior: Option<(&str, &str, u32)>,
        grant: Grant,
    ) -> Result<crate::Action, Error> {
        let Goal::Target {
            slot,
            port,
            disconnect,
            ..
        } = &self.goal
        else {
            return Err(Error::WrongState);
        };
        let d = self.first.device()?;
        let id = modem.device_id;
        need(
            modem.matches_slot(*slot)
                && d.modem.text("DeviceId")? == id
                && self.end.radio.text("DeviceId")? == id,
        )?;
        for props in [&d.fields, &self.end.device] {
            need(
                props.text("Udi")? == MODEMS[device_slot(*slot, port) as usize]
                    && props.text("Interface")? == *port
                    && props.number("DeviceType")? == 8
                    && props.flag("Managed")?,
            )?;
        }
        let state = d.fields.number("State")?;
        need(
            self.end.device.number("State")? == state
                && self.end.device.text("ActiveConnection")?
                    == d.fields.text("ActiveConnection")?,
        )?;
        if *disconnect {
            let busy = self.first.busy_peer(*slot)?;
            if prior.is_some_and(|p| p != busy) {
                return Err(Error::Stale);
            }
            return Ok(crate::Action::Disconnect {
                device: d.path.clone(),
            });
        }
        let root = &self.first.root;
        // Device.Disconnect on the previous SIM latches device auto off.
        // A newly selected profile may finish that move, once, only on
        // a neutral idle device. Never write Autoconnect or override the
        // profile's own policy, a manual release or a changing device.
        let auto = d.fields.flag("Autoconnect")?;
        need(self.end.device.flag("Autoconnect")? == auto)?;
        if !auto {
            let reason = d.fields.state_reason()?;
            // NetworkManager also latches a device whose Connect was refused
            // with SimWrong, and no edit, no flight mode and no time lifts
            // that. It is ours to lift. A manual release (39) needs an
            // activation in between, which has ended our latch.
            need(match grant {
                Grant::None => false,
                Grant::Selected => reason == (30, 0),
                Grant::Refused => reason.0 == 30 && reason.1 != 39,
            })?;
            for props in [&d.fields, &self.end.device] {
                need(props.state_reason()? == reason && props.inactive_interface())?;
            }
        }
        need(
            root.flag("NetworkingEnabled")?
                && root.flag("WwanEnabled")?
                && root.flag("WwanHardwareEnabled")?
                && d.fields.paths("AvailableConnections")?
                    == self.end.device.paths("AvailableConnections")?
                && state == 30
                && self.first.active()? == "/",
        )?;
        let profile = self.first.profile()?;
        let fields = profile.fields();
        let sections: Vec<_> = fields.iter().map(|(k, v)| (*k, v.as_slice())).collect();
        let per_sim = *port != IFACE;
        let found = nm::profile(
            profile.view(&sections),
            modem,
            *slot,
            per_sim,
            roaming,
            per_sim,
        )?
        .filter(|p| p.enabled)
        .ok_or(Error::Rejected)?;
        need(found.pinned)?;
        Ok(crate::Action::Activate {
            path: profile.path.clone(),
            device: d.path.clone(),
        })
    }
}
