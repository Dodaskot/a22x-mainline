use crate::{Binding, DataChange, FileError, Outcome, PolicyError, Power, Reason, Scope, Snapshot};

/// Trusted MM evidence for this invocation. These flags are never supplied
/// by an external caller. Journal clearance is required for new actions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Authority {
    pub epoch: u32,
    pub owns_name: bool,
    pub authorized: bool,
    pub journal_clear: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Observation {
    pub boot_ns: u64,
    pub monotonic_ns: u64,
    pub blocked: bool,
    pub idle: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unauthorized,
    OwnerLost,
    Stale,
    Suspended,
    InProgress,
    Uncertain,
    Conflict,
    Clock,
    Policy(PolicyError),
    File(FileError),
}

impl From<PolicyError> for Error {
    fn from(value: PolicyError) -> Self {
        Self::Policy(value)
    }
}
impl From<FileError> for Error {
    fn from(value: FileError) -> Self {
        Self::File(value)
    }
}

/// The owner retains this exact value until the independently observed
/// result. It carries no transport credentials or executable payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub epoch: u32,
    pub owner: Binding,
    pub serial: u64,
    pub power: Power,
    pub reason: Reason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Power(Attempt),
    Data {
        scope: Scope,
        serial: u64,
        change: DataChange,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    Unknown,
    Interrupted,
    Observation(Error),
    Marker(FileError),
    MarkerUnknown,
    MarkerChanged,
    OwnerLost,
}

/// The operation number belongs to MM. Any marker IO token is a distinct
/// serial allocated for file IO and must not be sent to a transport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fence {
    pub epoch: u32,
    pub operation: Operation,
    pub marker: Option<(Scope, u64)>,
    pub cause: Cause,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Evidence {
    /// Fresh independent power evidence. Provide a marker verdict only
    /// for a pending file token. An explicit fresh marker serial permits
    /// repairing the local record after a proven mismatch, never a dispatch.
    Power {
        actual: Power,
        marker: Option<Outcome>,
        repair_serial: Option<u64>,
    },
    Data(Outcome),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Due {
    pub edge: u64,
    pub at_ns: u64,
}

/// Only Switch represents a power request. Wait and StopIms preserve the
/// original MM operation number and never imply a transport submission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Action {
    #[default]
    None,
    Wait {
        owner: Binding,
        serial: u64,
        until_ns: u64,
    },
    StopIms {
        owner: Binding,
        serial: u64,
        until_ns: u64,
    },
    Switch(Attempt),
    DataChanged {
        scope: Scope,
        serial: u64,
        change: DataChange,
    },
    Settled {
        attempt: Attempt,
        outcome: Outcome,
    },
    Reconciled {
        operation: Operation,
        matched: bool,
    },
}

/// The MM loop must process invalidations before publishing the next sample.
/// A nonempty fence suppresses new work even after a binding is replaced.
#[must_use]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Effects {
    pub action: Action,
    pub snapshot: Option<Snapshot>,
    pub retire: [Option<Binding>; 2],
    pub clear_registration: bool,
    pub stop_receivers: bool,
    pub forget_data_recovery: bool,
    pub cancel_data_prepare: bool,
    pub disconnect_data: bool,
    pub rescan: bool,
    pub suspended: bool,
    pub resumed: bool,
    pub follow: Option<Due>,
    pub restore: Option<Due>,
    pub deadline_ns: Option<u64>,
    pub uncertain: Option<Fence>,
}

impl Effects {
    pub(crate) fn boundary(&mut self) {
        self.clear_registration = true;
        self.stop_receivers = true;
        self.cancel_data_prepare = true;
        self.forget_data_recovery = true;
        self.rescan = true;
    }

    pub(crate) fn data_changed(&mut self, change: DataChange) {
        self.forget_data_recovery = true;
        self.rescan = true;
        if change == DataChange::Disable {
            self.cancel_data_prepare = true;
            self.disconnect_data = true;
        }
    }
}
