use crate::{
    need,
    nm::{nm_caller, online, profile, Bound, Fields, Link, Modem, Properties, Read},
    within, Binding, Error, Operation, Slot, CALL_BUDGET_NS, MODEMS, PORTS, READ_BUDGET_NS,
};

#[derive(Clone, Copy)]
pub struct PrepareRead<'a> {
    pub owner: &'a str,
    pub last_owner: &'a str,
    pub modem: Modem<'a>,
    pub read: Read<'a>,
}

pub(super) fn preparing<'a>(
    sender: &str,
    data: PrepareRead<'a>,
    home_only: bool,
) -> Result<Link<'a>, Error> {
    let PrepareRead {
        owner,
        last_owner,
        modem,
        read,
    } = data;
    need(
        modem.matches_slot(Slot::Two)
            && nm_caller(sender, owner)
            && owner == read.owner
            && owner == last_owner
            && online(read.root)?,
    )?;
    let devices = read.root.paths("Devices", "Devices")?;
    need(devices.len() == read.devices.len())?;
    let mut matched = None;
    for path in devices {
        let device = read.device(path)?;
        let dev = device.props;
        let name = dev.text("Interface")?;
        let udi = dev.text("Udi")?;
        if name != PORTS[1] && udi != MODEMS[1] {
            if dev.number("DeviceType")? == 8 {
                need(device.modem.text("DeviceId")? != modem.device_id)?;
            }
            continue;
        }
        need(
            matched.is_none()
                && name == PORTS[1]
                && udi == MODEMS[1]
                && dev.number("DeviceType")? == 8
                && dev.number("State")? == 40
                && dev.flag("Managed")?
                && dev.flag("Autoconnect")?
                && device.modem.text("DeviceId")? == modem.device_id,
        )?;
        matched = Some((path, dev));
    }
    let (device, dev) = matched.ok_or(Error::Protocol)?;
    let active = dev.object("ActiveConnection")?;
    need(
        read.root
            .paths("ActiveConnections", "ActiveConnection")?
            .contains(&active),
    )?;
    let item = read.active(active)?;
    need(
        item.paths("Devices", "Devices")? == [device]
            && item.number("State")? == 1
            && item.text("Type")? == "gsm",
    )?;
    let path = item.object("Connection")?;
    let connection = read.connection;
    need(
        connection.path == path
            && dev
                .paths("AvailableConnections", "Settings")?
                .contains(&path),
    )?;
    let profile =
        profile(connection, modem, Slot::Two, true, !home_only, true)?.ok_or(Error::Protocol)?;
    need(
        profile.pinned
            && profile.enabled
            && connection.rechecked == Some(profile.version)
            && profile.uuid == item.text("Uuid")?,
    )?;
    Ok(Link {
        owner,
        device,
        profile,
        active,
    })
}

/// Final, directed reads after link setup. No extra GetSettings call.
pub struct StillPreparing<'a> {
    pub owner: &'a str,
    pub root: Properties<'a>,
    pub path: &'a str,
    pub version: u64,
    pub active: &'a str,
    pub active_props: Properties<'a>,
    pub device: &'a str,
    pub device_props: Properties<'a>,
}

pub(super) fn recheck(link: Link<'_>, data: StillPreparing<'_>) -> Result<(), Error> {
    let active = data.active_props;
    let device = data.device_props;
    need(
        online(data.root)?
            && data
                .root
                .paths("Devices", "Devices")?
                .contains(&link.device)
            && data
                .root
                .paths("ActiveConnections", "ActiveConnection")?
                .contains(&link.active)
            && data.path == link.profile.path
            && data.version == link.profile.version
            && data.active == link.active
            && active.number("State")? == 1
            && active.text("Type")? == "gsm"
            && active.text("Uuid")? == link.profile.uuid
            && active.object("Connection")? == link.profile.path
            && active.paths("Devices", "Devices")? == [link.device]
            && data.device == link.device
            && device.object("ActiveConnection")? == link.active
            && device.number("State")? == 40
            && device.flag("Managed")?
            && device.flag("Autoconnect")?
            && device
                .paths("AvailableConnections", "Settings")?
                .contains(&link.profile.path)
            && device.text("Udi")? == MODEMS[1]
            && device.text("Interface")? == PORTS[1]
            && device.number("DeviceType")? == 8
            && data.owner == link.owner,
    )
}

/// One retained SIM2 Simple.Connect. bearer-core owns the overall 100 s
/// wait. This state verifies both complete reads and the final 700 ms
/// recheck. The original MM serial is the opaque activation identifier.
#[derive(Default)]
pub struct Preparation {
    pending: Option<Pending>,
    last_serial: u64,
    retired: u64,
}

struct Pending {
    op: Operation,
    sender: Box<str>,
    home_only: bool,
    link: Option<Bound>,
    phase: Phase,
    observed_ns: u64,
    expires_ns: u64,
}

/// A read-only view of the one invocation. No raw options, NM paths,
/// caller identity or subscriber values are returned to the adapter.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Retained {
    pub op: Operation,
    pub expires_ns: u64,
    pub stage: PreparationStage,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PreparationStage {
    Initial,
    Waiting,
    Confirming,
    Setup,
    Rechecking,
}

#[derive(Clone, Copy)]
enum Phase {
    Reading(u64),
    Waiting,
    Validated,
    Rechecking(u64),
}

impl Preparation {
    pub fn begin(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        sender: &str,
        owner: &str,
        home_only: bool,
    ) -> Result<Operation, Error> {
        self.begin_until(
            Operation { binding, serial },
            now_ns,
            now_ns.saturating_add(100 * crate::SEC),
            sender,
            owner,
            home_only,
        )
    }

    /// The original Simple.Connect deadline includes the first peer read.
    /// No later validation, lane switch or hand-off restarts the 100 s wait.
    pub fn begin_until(
        &mut self,
        op: Operation,
        now_ns: u64,
        expires_ns: u64,
        sender: &str,
        owner: &str,
        home_only: bool,
    ) -> Result<Operation, Error> {
        let Operation { binding, serial } = op;
        if self.pending.is_some() {
            return Err(Error::InProgress);
        }
        if now_ns >= expires_ns {
            return Err(Error::Timeout);
        }
        if binding.slot != Slot::Two
            || binding.generation <= self.retired
            || serial <= self.last_serial
        {
            return Err(Error::Stale);
        }
        if !nm_caller(sender, owner) {
            return Err(Error::Rejected);
        }
        self.last_serial = serial;
        self.retired = binding.generation - 1;
        self.pending = Some(Pending {
            op,
            sender: sender.into(),
            home_only,
            link: None,
            phase: Phase::Reading(now_ns),
            observed_ns: now_ns,
            expires_ns: expires_ns.min(now_ns.saturating_add(100 * crate::SEC)),
        });
        Ok(op)
    }

    pub fn retained(&self) -> Option<Retained> {
        let p = self.pending.as_ref()?;
        Some(Retained {
            op: p.op,
            expires_ns: p.expires_ns,
            stage: match p.phase {
                Phase::Reading(_) if p.link.is_none() => PreparationStage::Initial,
                Phase::Reading(_) => PreparationStage::Confirming,
                Phase::Waiting => PreparationStage::Waiting,
                Phase::Validated => PreparationStage::Setup,
                Phase::Rechecking(_) => PreparationStage::Rechecking,
            },
        })
    }

    fn current(&mut self, op: Operation, now_ns: u64) -> Result<&mut Pending, Error> {
        let p = self
            .pending
            .as_ref()
            .filter(|p| p.op == op)
            .ok_or(Error::Stale)?;
        if now_ns < p.observed_ns {
            // A foreign ticket must leave the true owner alone. A regression
            // on this exact ticket invalidates its evidence permanently.
            self.pending = None;
            return Err(Error::Stale);
        }
        if now_ns >= p.expires_ns {
            self.pending = None;
            return Err(Error::Timeout);
        }
        self.pending.as_mut().ok_or(Error::Stale)
    }

    pub fn checked(
        &mut self,
        op: Operation,
        now_ns: u64,
        data: PrepareRead<'_>,
    ) -> Result<u64, Error> {
        let p = self.current(op, now_ns)?;
        let Phase::Reading(started) = p.phase else {
            return Err(Error::Stale);
        };
        let checked = within(started, now_ns, READ_BUDGET_NS)
            .and_then(|_| preparing(&p.sender, data, p.home_only));
        match checked {
            Ok(link) if p.link.is_none() => {
                p.link = Some(Bound::store(link));
                p.phase = Phase::Waiting;
            }
            Ok(link) if p.link.as_ref().is_some_and(|b| b.link() == link) => {
                p.phase = Phase::Validated;
            }
            _ => {
                self.pending = None;
                return Err(checked.err().unwrap_or(Error::Stale));
            }
        }
        p.observed_ns = now_ns;
        Ok(op.serial)
    }

    pub fn repeat(&mut self, op: Operation, now_ns: u64) -> Result<(), Error> {
        let p = self.current(op, now_ns)?;
        if !matches!(p.phase, Phase::Waiting) {
            return Err(Error::WrongState);
        }
        p.observed_ns = now_ns;
        p.phase = Phase::Reading(now_ns);
        Ok(())
    }

    pub fn start_recheck(&mut self, op: Operation, now_ns: u64) -> Result<(), Error> {
        let p = self.current(op, now_ns)?;
        if !matches!(p.phase, Phase::Validated) {
            return Err(Error::WrongState);
        }
        p.observed_ns = now_ns;
        p.phase = Phase::Rechecking(now_ns);
        Ok(())
    }

    pub fn finish(
        &mut self,
        op: Operation,
        now_ns: u64,
        data: StillPreparing<'_>,
    ) -> Result<u64, Error> {
        let p = self.current(op, now_ns)?;
        let Phase::Rechecking(started) = p.phase else {
            return Err(Error::WrongState);
        };
        let result = within(started, now_ns, CALL_BUDGET_NS)
            .and_then(|_| recheck(p.link.as_ref().ok_or(Error::WrongState)?.link(), data));
        self.pending = None;
        result.map(|_| op.serial)
    }

    pub fn cancel(&mut self, op: Operation) {
        if self.pending.as_ref().is_some_and(|p| p.op == op) {
            self.pending = None;
        }
    }

    pub fn interrupt(&mut self, binding: Binding) {
        if binding.slot == Slot::Two {
            self.retired = self.retired.max(binding.generation);
            if self
                .pending
                .as_ref()
                .is_some_and(|p| p.op.binding.generation <= self.retired)
            {
                self.pending = None;
            }
        }
    }

    pub fn owner_changed(&mut self) -> Option<Operation> {
        self.pending.take().map(|p| p.op)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        let p = self.pending.as_ref()?;
        let next = match p.phase {
            Phase::Reading(started) => started.saturating_add(READ_BUDGET_NS),
            Phase::Rechecking(started) => started.saturating_add(CALL_BUDGET_NS),
            _ => p.expires_ns,
        };
        Some(next.min(p.expires_ns))
    }
}
