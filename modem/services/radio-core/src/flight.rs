//! Translate already sampled switches to power policy. No paths or rfkill I/O.

pub const PAIR_NS: u64 = 6_000_000_000;
pub const IMS_GRACE_NS: u64 = 3_000_000_000;
pub const FOLLOW_NS: u64 = 300_000_000;
pub const FOLLOW_MAX_AGE_NS: u64 = 8_000_000_000;
pub const RESELECT_NS: u64 = 3_000_000_000;
pub const SLEEP_NS: u64 = 100_000_000;

/// Include only successfully read Wi-Fi and Bluetooth soft-block values.
/// A missing reading contributes no evidence of airplane mode.
pub fn airplane(radios: impl IntoIterator<Item = Option<bool>>) -> bool {
    let mut present = false;
    for blocked in radios.into_iter().flatten() {
        if !blocked {
            return false;
        }
        present = true;
    }
    present
}

/// All fields are required from a single validated snapshot. Do not
/// synthesize zeroes for absent counters.
///
/// "dpm_lost" is no part of it. It says how often the data block had lost its
/// power in the deep sleep of the phone and was set up again, which is what
/// every phone does at night. With it, nothing could be asked of SIM2 any
/// more after the first such sleep: on 24.12. its IMS session was closed at
/// 04:40, "Define waits (Stale)", and SIM2 had no VoLTE until a reboot.
pub fn port_ready(mut get: impl FnMut(&str) -> Option<i64>) -> bool {
    get("d17c_ready") == Some(1)
        && [
            "d17c_uncertain",
            "blocked",
            "stop",
            "finished",
            "error",
            "d17q_seq1",
            "d17q_bad1",
            "d17q_seq0",
            "d17q_bad0",
            "irq_rc",
            "sms_bad",
        ]
        .into_iter()
        .all(|name| get(name) == Some(0))
        && get("sms_seen").is_some_and(|seen| get("sms_acked") == Some(seen))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DataChange {
    #[default]
    None,
    /// Forget the prior recovery, remove the data-off marker and poll.
    Enable,
    /// Forget recovery, set the marker, cancel any preparation, disconnect and poll.
    Disable,
}

impl DataChange {
    pub fn requested(data_off: bool, wwan_enabled: bool) -> Self {
        match (data_off, wwan_enabled) {
            (true, true) => Self::Enable,
            (false, false) => Self::Disable,
            _ => Self::None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Power {
    On,
    Off,
}

/// The three switch readings are distinct. A data-only disconnect must
/// leave voice and messaging available. Only report an applied data change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// Supplied by the owner after checking voice, IMS, USSD, message,
    /// data and CB activity. Flight transitions do not require idleness.
    pub idle: bool,
    pub monotonic_ns: u64,
    pub data_off: bool,
    pub change: DataChange,
    pub blocked: bool,
    pub radio: Power,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ims {
    Down,
    Running,
    Stopping { since_monotonic_ns: u64 },
}

#[derive(Default)]
pub(crate) struct Switches {
    pub blocked: Option<bool>,
    blocked_at: Option<u64>,
    off_at: u64,
}

impl Switches {
    pub fn observe(&mut self, sample: Snapshot) {
        // At start modemd has already read rfkill and then WwanEnabled.
        if self
            .blocked
            .map_or(sample.data_off && sample.blocked, |previous| {
                previous != sample.blocked
            })
        {
            self.blocked_at = Some(sample.monotonic_ns);
        }
        self.blocked = Some(sample.blocked);
        if sample.change == DataChange::Disable {
            self.off_at = sample.monotonic_ns;
        }
    }

    fn paired(&self) -> bool {
        self.blocked_at
            .is_some_and(|when| self.off_at.abs_diff(when) < PAIR_NS)
    }

    pub fn desired(&self, sample: Snapshot) -> Power {
        if sample.data_off && sample.blocked && (sample.radio == Power::Off || self.paired()) {
            Power::Off
        } else {
            Power::On
        }
    }

    pub fn awake(&self, sample: Snapshot) -> bool {
        sample.radio == Power::On && self.desired(sample) == Power::On
    }
}

/// Passive D18 secondary admission. The owner supplies each verified switch
/// observation once, including applied data edges, in monotonic order.
/// This view cannot prepare or dispatch a power transition.
#[derive(Default)]
pub struct WakeSwitches(Switches);

impl WakeSwitches {
    pub fn observe(&mut self, sample: Snapshot) -> bool {
        self.0.observe(sample);
        self.0.awake(sample)
    }
}
