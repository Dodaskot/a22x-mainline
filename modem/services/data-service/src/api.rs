use super::*;

/// Stable public MM DeviceIdentifier values, independent of SimIdentifier.
pub const DEVICE_IDS: [&str; 2] = ["a22x-modem", "a22x-slot2"];

/// A coherent read from the owner's trusted file descriptors.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Files {
    pub lane: Option<net::Lane>,
    pub selected: Option<Slot>,
    pub explicit: Option<Slot>,
    pub owner: Option<Slot>,
    pub radio_on: bool,
    pub mobile_enabled: bool,
    pub session: Option<bearer::Session>,
    pub dns64: bearer::Dns64,
    pub status: net::Status,
    pub monotonic_ms: u64,
    pub now_ns: u64,
}

impl Files {
    /// Proof for consecutive cuts surrounding a link operation. SIM1
    /// registration counters carry no grant on the secondary lane.
    pub fn same_link(mut self, slot: Slot, after: Self) -> bool {
        if after.now_ns <= self.now_ns || after.monotonic_ms < self.monotonic_ms {
            return false;
        }
        self.now_ns = after.now_ns;
        self.monotonic_ms = after.monotonic_ms;
        if slot == Slot::Two {
            self.status.registered = after.status.registered;
            self.status.state = after.status.state;
        }
        self == after
            && after.selected == Some(slot)
            && after.selected == net::data_choice(after.setting())
            && after.owner == Some(slot)
            && after.owner == net::data_owner(after.lane, after.selected)
            && after.lane.is_some_and(|lane| lane.fail == 0)
            && after.status.pdn == Some(5)
            && after.status.faults == [Some(0); 4]
            && after.session.is_some()
            && after.mobile_enabled
            && after.radio_on
    }

    pub fn setting(self) -> net::Setting<'static> {
        match (self.explicit, self.selected) {
            (Some(Slot::One), _) => net::Setting::Text("1"),
            (Some(Slot::Two), _) => net::Setting::Text("2"),
            (None, Some(Slot::One)) => net::Setting::Missing,
            _ => net::Setting::Invalid,
        }
    }
}

/// Public, per-slot MM values only. sim_id must be empty in this profile.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Modem {
    pub device_id: Box<str>,
    pub sim_id: Box<str>,
    pub sim_operator: Box<str>,
    pub network: Box<str>,
}

impl Modem {
    pub(crate) fn view(&self) -> net::nm::Modem<'_> {
        net::nm::Modem {
            device_id: &self.device_id,
            sim_id: &self.sim_id,
            sim_operator: &self.sim_operator,
            network: &self.network,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Line {
    pub binding: Binding,
    pub visible: bool,
    pub present: bool,
    pub ready: bool,
    pub held: bool,
    pub managed: bool,
    pub registration: Option<bearer::Registration>,
    /// The packet registration is over LTE.
    pub lte: bool,
    pub mms_present: bool,
    pub profile: net::ProfileWork,
    pub state: i32,
    pub unlock_required: u32,
    pub modem: Modem,
}

impl Line {
    pub fn new(binding: Binding) -> Self {
        Self {
            binding,
            visible: false,
            present: false,
            ready: false,
            held: false,
            managed: false,
            registration: None,
            lte: false,
            mms_present: false,
            profile: net::ProfileWork::Pending,
            state: 0,
            unlock_required: 0,
            modem: Modem::default(),
        }
    }

    pub(crate) fn roaming(&self) -> bool {
        !matches!(self.registration, Some(r) if r.packet == 2 && matches!(r.advertised, 1 | 9))
    }
}

/// Each active binding supplies its own projection. No line inherits a peer's
/// registration, service state or profile after removal.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub files: Files,
    pub lines: [Option<Line>; 2],
}

impl Snapshot {
    pub(crate) fn validate(&self, bindings: [Option<Binding>; 2], now: u64) -> Result<(), Error> {
        let f = self.files;
        if f.now_ns != now
            || f.selected != net::data_choice(f.setting())
            || f.owner != net::data_owner(f.lane, f.selected)
        {
            return Err(Error::Stale);
        }
        for slot in Slot::ALL {
            let i = slot as usize;
            let line = self.lines[i].as_ref();
            if line.map(|l| l.binding) != bindings[i] {
                return Err(Error::Stale);
            }
            if let Some(line) = line {
                if line.registration.is_some_and(|r| r.binding != line.binding) {
                    return Err(Error::Stale);
                }
                let m = &line.modem;
                if !m.sim_id.is_empty()
                    || (line.visible || line.present || !m.device_id.is_empty())
                        && m.device_id.as_ref() != DEVICE_IDS[i]
                    || [&m.device_id, &m.sim_id, &m.network, &m.sim_operator]
                        .iter()
                        .any(|v| v.len() > 1024 || v.contains('\0'))
                {
                    return Err(Error::InvalidArgs);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn view(&self, slot: Slot, enabled: bool) -> net::View {
        let f = self.files;
        net::View {
            lane: f.lane,
            selected: f.selected,
            present: self.lines[slot as usize]
                .as_ref()
                .is_some_and(|l| l.visible && l.present),
            // A missing file may describe an already active primary lane.
            // Neither sample can authorize leaving a different lane by default.
            blocked: !enabled
                || !f.radio_on
                || !f.mobile_enabled
                || f.lane.is_some_and(|l| l.slot != slot) && f.explicit != Some(slot),
            secondary: self.lines[1].as_ref().map(|l| net::Secondary {
                card: l.binding,
                ready: l.ready,
                packet_state: l
                    .registration
                    .and_then(|r| r.packet.try_into().ok())
                    .unwrap_or_default(),
                lte: l.lte,
                profile: l.profile,
            }),
        }
    }
}

/// The link adapter receives only a validated physical session and family.
pub struct Setup {
    pub op: Operation,
    pub session: bearer::Session,
    pub family: bearer::Family,
}

/// The MM owner reserves capacity, verifies admission and carries out at
/// most one effect. Only Nm may be passed to Service::apply.
pub enum Effect {
    Setup(Setup),
    Switch { op: Operation, from: net::Lane },
    Store(net::Store),
    Nm(nm::Intent),
}

impl Effect {
    pub fn operation(&self) -> Operation {
        match self {
            Self::Setup(v) => v.op,
            Self::Switch { op, .. } => *op,
            Self::Store(v) => v.op,
            Self::Nm(v) => v.operation(),
        }
    }
}

#[derive(Default)]
#[must_use]
pub struct Update {
    pub replies: Vec<bearer::Reply>,
    pub effects: Vec<Effect>,
    pub changed: bool,
    pub resample: bool,
    pub reset_mms: bool,
    pub forget_primary: bool,
    pub primary_down: bool,
    pub wwan_enabled: Option<bool>,
    pub settings_changed: bool,
    pub owner_changed: Option<nm::Manager>,
}
