use crate::{CardKey, Error, Registration, Sample, Status};

/// D18 waited 2 s. The records come from the kernel complete and in order.
pub const QUIET_NS: u64 = 500_000_000;
pub const MAX_CLOCK_DRIFT_NS: u64 = 100_000_000;

/// The quiet and CS intervals use CLOCK_MONOTONIC. Delayed callbacks,
/// settings and HomeRead timeouts use CLOCK_BOOTTIME.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub struct Clocks {
    pub boottime_ns: u64,
    pub monotonic_ns: u64,
}

impl Clocks {
    pub(crate) fn consistent(self, wake_ns: Option<i64>) -> bool {
        wake_ns.is_some_and(|offset| {
            (i128::from(self.boottime_ns) - i128::from(self.monotonic_ns) - i128::from(offset))
                .abs()
                < i128::from(MAX_CLOCK_DRIFT_NS)
        })
    }
}

/// Keep the boundary of the exact validated v2 record. Sample's native
/// accessor exposes its key and domains but not this extra comparison field.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Observation {
    sample: Sample,
    boundary: u64,
}

impl Observation {
    pub fn parse(line: &[u8]) -> Result<Self, Error> {
        let sample = Sample::parse(line).map_err(|_| Error::Protocol)?;
        let boundary = std::str::from_utf8(line)
            .ok()
            .and_then(|row| {
                row.split_ascii_whitespace()
                    .find_map(|s| s.strip_prefix("boundary="))
            })
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or(Error::Protocol)?;
        Ok(Self { sample, boundary })
    }

    pub fn sample(self) -> Sample {
        self.sample
    }
    pub fn boundary(self) -> u64 {
        self.boundary
    }
    pub fn key(self) -> CardKey {
        self.sample.key()
    }

    pub fn roaming(self) -> bool {
        self.sample
            .ps()
            .filter(|d| d.registered())
            .or_else(|| self.sample.cs())
            .is_some_and(|d| d.code == 6)
    }

    // Both the admission diagnostic and a previously selected HOME profile
    // need the same verdict when one domain changes before the other.
    fn registration_gate(self, via: Registration) -> Gate {
        match via {
            Registration::Wait => Gate::Registration,
            Registration::Packet
                if matches!((self.sample.cs(), self.sample.ps()), (Some(cs), Some(ps))
                    if cs.registered() && cs.code != ps.code) =>
            {
                Gate::Conflict
            }
            _ => Gate::Open,
        }
    }
}

/// All affirmative flags must be independently attested by the owner.
/// An unknown marker must never be treated as an absent marker.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub struct Legacy {
    pub flags: Option<u32>,
    pub d_run: Option<u64>,
    pub e_run: Option<u64>,
    pub no_apn_override: bool,
    pub data_enabled: bool,
    pub ims_unregistered: bool,
    pub no_initial_pending: bool,
    pub allowed_modes: u32,
    pub attach_exists: Option<bool>,
    pub device_present: bool,
}

impl Legacy {
    fn valid(self, sample: Sample, via: Registration) -> bool {
        let key = sample.key();
        let same = sample.cs().is_some_and(|cs| {
            cs.event > key.card_event
                && matches!(cs.act, 1..=3)
                && match via {
                    Registration::Packet => sample
                        .ps()
                        .is_some_and(|ps| ps.code == cs.code && ps.act == cs.act),
                    Registration::Circuit => true,
                    Registration::Wait => false,
                }
        });
        same && self.flags.is_some_and(|flags| flags & 30 == 0)
            && self.d_run == Some(key.run_ns)
            && self.e_run == Some(key.run_ns)
            && self.no_apn_override
            && self.data_enabled
            && self.ims_unregistered
            && self.no_initial_pending
            && self.allowed_modes & 8 != 0
    }
}

/// Non-authorizing diagnostics. Keep only allowlisted classes and reasons,
/// never a raw state word, a sample, a setting, a run or a card identifier.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LegacyBlock {
    CircuitMissing,
    CircuitBeforeCard,
    Not2g,
    DomainMismatch,
    FlagsMissing,
    Flag1,
    Flag2,
    Flag3,
    Flag4,
    DRun,
    ERun,
    Override,
    DataOff,
    ImsNotClear,
    InitialPending,
    LteNotAllowed,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct LegacyWait {
    pub circuit: &'static str,
    pub packet: &'static str,
    blocked: u16,
}

impl LegacyWait {
    pub fn reasons(self) -> impl Iterator<Item = LegacyBlock> {
        use LegacyBlock::*;
        [
            CircuitMissing,
            CircuitBeforeCard,
            Not2g,
            DomainMismatch,
            FlagsMissing,
            Flag1,
            Flag2,
            Flag3,
            Flag4,
            DRun,
            ERun,
            Override,
            DataOff,
            ImsNotClear,
            InitialPending,
            LteNotAllowed,
        ]
        .into_iter()
        .filter(move |reason| self.blocked & (1 << *reason as u8) != 0)
    }
}

impl core::fmt::Debug for LegacyWait {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "cs={} ps={} blocked=", self.circuit, self.packet)?;
        f.debug_list().entries(self.reasons()).finish()
    }
}

impl Legacy {
    /// Called only after the existing guard has denied the selection.
    /// Bit numbers are zero-based. Do not assign them to a SIM here.
    pub(crate) fn detail(self, sample: Sample, via: Registration) -> LegacyWait {
        use LegacyBlock::*;
        let key = sample.key();
        let cs = sample.cs();
        let ps = sample.ps();
        let class = |act| match act {
            Some(1) => "gsm",
            Some(2) => "gprs",
            Some(3) => "edge",
            Some(33) => "lte",
            Some(_) => "other",
            None => "none",
        };
        let mut blocked = 0u16;
        let mut mark = |reason: LegacyBlock, denied: bool| {
            if denied {
                blocked |= 1 << reason as u8;
            }
        };
        mark(CircuitMissing, cs.is_none());
        if let Some(cs) = cs {
            mark(CircuitBeforeCard, cs.event <= key.card_event);
            mark(Not2g, !matches!(cs.act, 1..=3));
            mark(
                DomainMismatch,
                match via {
                    Registration::Packet => {
                        ps.is_none_or(|ps| ps.code != cs.code || ps.act != cs.act)
                    }
                    Registration::Circuit => false,
                    Registration::Wait => true,
                },
            );
        }
        mark(FlagsMissing, self.flags.is_none());
        if let Some(flags) = self.flags {
            for (bit, reason) in [(1, Flag1), (2, Flag2), (3, Flag3), (4, Flag4)] {
                mark(reason, flags & (1 << bit) != 0);
            }
        }
        mark(DRun, self.d_run != Some(key.run_ns));
        mark(ERun, self.e_run != Some(key.run_ns));
        mark(Override, !self.no_apn_override);
        mark(DataOff, !self.data_enabled);
        mark(ImsNotClear, !self.ims_unregistered);
        mark(InitialPending, !self.no_initial_pending);
        mark(LteNotAllowed, self.allowed_modes & 8 == 0);
        LegacyWait {
            circuit: class(cs.map(|d| d.act)),
            packet: class(ps.map(|d| d.act)),
            blocked,
        }
    }
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub struct Evidence {
    pub current_line: bool,
    pub no_flight: bool,
    pub same_bus_owned: bool,
    pub awake: bool,
    pub query_idle: bool,
    pub objects: bool,
    pub idle: bool,
    pub primary_query_done: bool,
    pub wake_offset_ns: Option<i64>,
    pub quiet_since_monotonic_ns: Option<u64>,
    pub port_ready: bool,
    pub observed_generation: Option<u32>,
    pub line_generation: Option<u32>,
    pub registration_count: Option<u32>,
    pub lost: Option<u32>,
    /// Independent, fresh crosscheck. Only set if equal to the published line's last record.
    pub crosscheck: Option<Observation>,
    pub mms_idle: bool,
    pub legacy: Legacy,
}

impl Evidence {
    pub(crate) fn generation(&self) -> Option<u32> {
        self.observed_generation
            .filter(|&value| value != 0 && Some(value) == self.line_generation)
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Snapshot {
    pub current: Observation,
    pub evidence: Evidence,
}

/// Coarse diagnostics only. No raw fields or subscriber identifiers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gate {
    Open,
    Pending,
    Waiting,
    Held,
    Submitted,
    Uncertain,
    Status,
    Registration,
    Quiet,
    Next,
    Card,
    Line,
    Flight,
    Bus,
    Awake,
    Query,
    Objects,
    Idle,
    PrimaryQuery,
    Clock,
    Port,
    Generation,
    Reg1,
    Lost,
    Witness,
    Conflict,
    Mms,
    Legacy,
    Disabled,
    PacketOnly,
    Device,
}

/// The non-authorizing AutomaticProfile diagnostic. The detail is limited to
/// public registration codes and card status. Missing domains stay absent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Diagnosis {
    Reason(Gate),
    Status(Status),
    Registration {
        packet: Option<u8>,
        circuit: Option<u8>,
    },
}

impl Snapshot {
    // Called only for a continuous, independently confirmed witness.
    // The full initial-profile and routing guards are intentionally separate.
    pub(crate) fn confirms_apn(self, now: Clocks, via: Registration) -> bool {
        let e = self.evidence;
        e.same_bus_owned
            && e.objects
            && e.legacy.no_apn_override
            && e.legacy.data_enabled
            && now.consistent(e.wake_offset_ns)
            && self.current.registration_gate(via) == Gate::Open
    }

    // Data-only reuse of a retained Internet selection. The packet check
    // also rejects a conflicting circuit registration. The observer's
    // registration verdict for initial profile work remains unchanged.
    pub(crate) fn confirms_nr_data(self, now: Clocks) -> bool {
        self.current.sample().standalone_nr() && self.confirms_apn(now, Registration::Packet)
    }

    pub fn quiet(self, now: Clocks) -> bool {
        self.evidence.quiet_since_monotonic_ns.is_some_and(|since| {
            now.monotonic_ns
                .checked_sub(since)
                .is_some_and(|age| age >= QUIET_NS)
        })
    }

    /// Explain a previously observed sample without advancing registration.
    /// Pass the registration verdict for this exact observation. The Python
    /// diagnostic omits bus ownership and labels every legacy check "legacy".
    /// Admission always uses guard(), including both the bus and legacy policy.
    pub fn why(self, key: CardKey, now: Clocks, via: Registration, legacy: bool) -> Diagnosis {
        let sample = self.current.sample;
        match self.first_gate(key, now, via, false) {
            Gate::Status => Diagnosis::Status(sample.status()),
            Gate::Registration => Diagnosis::Registration {
                packet: sample.ps().map(|d| d.code),
                circuit: sample.cs().map(|d| d.code),
            },
            Gate::Open if legacy => Diagnosis::Reason(Gate::Legacy),
            gate => Diagnosis::Reason(gate),
        }
    }

    /// Side-effect-free guard using the actual registration verdict.
    pub fn guard(self, key: CardKey, now: Clocks, via: Registration, legacy: bool) -> Gate {
        match self.first_gate(key, now, via, true) {
            Gate::Open if legacy && !self.evidence.legacy.valid(self.current.sample, via) => {
                Gate::Legacy
            }
            gate => gate,
        }
    }

    /// Also used while another gate prevents admission. A missing witness
    /// must still break the observed registration interval in that case.
    pub(crate) fn witness_gate(self) -> Gate {
        let e = self.evidence;
        match () {
            _ if !e.port_ready => Gate::Port,
            _ if e.generation().is_none() => Gate::Generation,
            _ if e.registration_count.unwrap_or_default() == 0 => Gate::Reg1,
            _ if e.lost != Some(0) => Gate::Lost,
            _ if e.crosscheck != Some(self.current) => Gate::Witness,
            _ if self.current.sample.status() != Status::Ready => Gate::Status,
            _ => Gate::Open,
        }
    }

    fn first_gate(self, key: CardKey, now: Clocks, via: Registration, check_bus: bool) -> Gate {
        let e = self.evidence;
        let gate = match () {
            _ if key != self.current.key() => Gate::Card,
            _ if !e.current_line => Gate::Line,
            _ if !e.no_flight => Gate::Flight,
            _ if check_bus && !e.same_bus_owned => Gate::Bus,
            _ if !e.awake => Gate::Awake,
            _ if !e.query_idle => Gate::Query,
            _ if !e.objects => Gate::Objects,
            _ if !e.idle => Gate::Idle,
            _ if !e.primary_query_done => Gate::PrimaryQuery,
            _ if !now.consistent(e.wake_offset_ns) => Gate::Clock,
            _ => self.witness_gate(),
        };
        if gate != Gate::Open {
            return gate;
        }
        match self.current.registration_gate(via) {
            Gate::Open if !e.mms_idle => Gate::Mms,
            gate => gate,
        }
    }
}
