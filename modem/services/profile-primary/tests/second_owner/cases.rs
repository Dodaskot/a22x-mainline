//! Same clocks and event ids feed both the interpreter and the Rust owners.
pub const SECOND: u64 = 1_000_000_000;
pub const RUN: u64 = SECOND;
pub const START: u64 = 20 * SECOND;
pub const NOW: u64 = START + 3 * SECOND;
pub const QUIET: u64 = 2 * SECOND;
pub const DELAY: u64 = 24_000_000;
pub const FOLLOW: u64 = 300_000_000;
pub const AGE: u64 = 8 * SECOND;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Producer {
    Stable,
    Missing,
    Blocked,
    BlockedTwice,
    BlockedThenMissing,
    BlockedThenError,
    LoseDuringWait,
    OtherErrno,
    ReadFault(&'static str),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    None,
    CsOnly,
    StaleRun,
    OtherBus,
    LostName,
    MissingGeneration,
    Asleep,
    Flight,
    WrongLine,
    NoObjects,
    MissingLast,
    OldLast,
    ChangedBinding,
    CallbackLostName,
    CallbackFault(&'static str),
    WithdrawalFault,
    Wake(u64),
    Busy(u64),
    BusyPort(u64),
    NewCard,
    NoBus,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Gate {
    Ready,
    TooOld,
    AlmostOld,
    Future,
    Moved,
    Closed,
    Attempted,
    Interrupted,
    LocalUnlock,
    FlightRun,
    OtherOwner,
    ActiveQuery,
    WrongWitness,
    NoContact,
    CsArrived,
    OldGeneration,
    Registered,
    NoPort,
    Busy,
    Asleep,
    Drift(u64),
    ClaimFailed,
    EmitFailed,
    ChangedDuringEmit,
    LostDuringEmit,
    NoItem,
    StaleLast,
    MissingCrosscheck,
    MovedCrosscheck,
    MissingCount,
    MissingLineGeneration,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edge {
    Confirm,
    Reverse,
    NoLine,
    NoProfile,
    WithoutInbox,
    NoLast,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Follow {
    Confirm,
    Reverse,
    Replaced,
    NoOwner,
    NoPort,
    MarkerChanged,
    JustInTime,
    Expired,
    Late,
    SecondOwnerLost,
    SecondPortLost,
    SecondMarkerChanged,
    SinkFailed,
    ReadFailed,
    MissingGeneration,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Case {
    Poll(Producer, Change),
    Enable(Gate),
    Flight(Edge),
    Follow(Follow),
}

pub fn cases() -> Vec<Case> {
    use Change::*;
    use Producer::*;
    let mut out = vec![];
    for change in [None, CsOnly, NoObjects, MissingLast, CallbackLostName] {
        out.push(Case::Poll(Blocked, change));
    }
    for read in [
        Missing,
        BlockedTwice,
        BlockedThenMissing,
        BlockedThenError,
        OtherErrno,
        LoseDuringWait,
    ] {
        out.push(Case::Poll(read, None));
    }
    for err in [
        "OSError",
        "RuntimeError",
        "ValueError",
        "TypeError",
        "KeyError",
        "GLib",
    ] {
        out.push(Case::Poll(ReadFault(err), None));
        out.push(Case::Poll(Stable, CallbackFault(err)));
    }
    for change in [
        StaleRun,
        LostName,
        MissingGeneration,
        Asleep,
        Flight,
        WrongLine,
        NoBus,
        OtherBus,
        OldLast,
        ChangedBinding,
        WithdrawalFault,
        NewCard,
        Wake(99_999_999),
        Wake(100_000_000),
        Busy(AGE - 1),
        Busy(AGE),
        BusyPort(AGE - 1),
        BusyPort(AGE),
    ] {
        out.push(Case::Poll(Stable, change));
    }
    {
        use Gate::*;
        for gate in [
            Ready,
            TooOld,
            AlmostOld,
            Future,
            Moved,
            Closed,
            Attempted,
            Interrupted,
            LocalUnlock,
            FlightRun,
            OtherOwner,
            ActiveQuery,
            WrongWitness,
            NoContact,
            CsArrived,
            OldGeneration,
            Registered,
            NoPort,
            Gate::Busy,
            Gate::Asleep,
            Drift(99_999_999),
            Drift(100_000_000),
            ClaimFailed,
            EmitFailed,
            ChangedDuringEmit,
            LostDuringEmit,
            NoItem,
            StaleLast,
            MissingCrosscheck,
            MovedCrosscheck,
            MissingCount,
            MissingLineGeneration,
        ] {
            out.push(Case::Enable(gate));
        }
    }
    for edge in [
        Edge::Confirm,
        Edge::Reverse,
        Edge::NoLine,
        Edge::NoProfile,
        Edge::WithoutInbox,
        Edge::NoLast,
    ] {
        out.push(Case::Flight(edge));
    }
    for f in [
        Follow::Confirm,
        Follow::Reverse,
        Follow::Replaced,
        Follow::NoOwner,
        Follow::NoPort,
        Follow::MarkerChanged,
        Follow::JustInTime,
        Follow::Expired,
        Follow::Late,
        Follow::SecondOwnerLost,
        Follow::SecondPortLost,
        Follow::SecondMarkerChanged,
        Follow::SinkFailed,
        Follow::ReadFailed,
        Follow::MissingGeneration,
    ] {
        out.push(Case::Follow(f));
    }
    out
}

impl Case {
    pub fn name(self) -> String {
        format!("{self:?}")
            .replace(['"', ' ', ')'], "")
            .replace(['(', ','], ".")
    }
}

impl Producer {
    pub fn delayed(self) -> bool {
        matches!(
            self,
            Self::Blocked
                | Self::BlockedTwice
                | Self::BlockedThenMissing
                | Self::BlockedThenError
                | Self::LoseDuringWait
        )
    }
}

impl Gate {
    pub fn at(self) -> u64 {
        NOW - match self {
            Self::TooOld => AGE,
            Self::AlmostOld => AGE - 1,
            Self::Future => return NOW + 1,
            _ => SECOND,
        }
    }
}

impl Follow {
    pub fn age(self) -> u64 {
        match self {
            Self::JustInTime => AGE - 1,
            Self::Expired => AGE,
            Self::Late => AGE + SECOND,
            _ => FOLLOW,
        }
    }
}

pub struct Row {
    pub observable: String,
    pub detail: String,
}

impl Row {
    pub fn tsv(&self, case: Case) -> String {
        format!("{}\t{}\t{}\n", case.name(), self.observable, self.detail)
    }
}

pub fn line(actions: &[String], present: bool, closed: bool, dormant: bool) -> String {
    format!(
        "{};line={};closed={};dormant={}",
        actions.join("/"),
        u8::from(present),
        u8::from(closed),
        u8::from(dormant)
    )
}

pub fn flight(actions: &[String], serial: u64, pending: Option<u64>) -> String {
    format!(
        "{};serial={serial};pending={}",
        actions.join("/"),
        pending.unwrap_or_default()
    )
}

// Keep the full negative cases instead of filtering known differences.
// Each run checks its side independently against an immutable row.
pub fn compare(case: Case, row: &Row, entry: &str, oracle: bool) -> bool {
    let fields = entry.split('\t').collect::<Vec<_>>();
    assert_eq!(fields.len(), 3);
    assert_eq!(case.name(), fields[0]);
    assert_eq!(
        row.observable,
        fields[if oracle { 1 } else { 2 }],
        "{}",
        case.name()
    );
    fields[1] == fields[2]
}
