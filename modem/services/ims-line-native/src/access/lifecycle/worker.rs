// SPDX-License-Identifier: GPL-2.0-or-later
//! Documentation-level lifecycle states exposed by the existing MM owner.
//! Neither a process ID nor a transport event can establish registration.
use super::{Lease, Scope};
use crate::Binding;
use a22x_ims_registration::dispatch::client::Phase;

/// Projection of the existing private MM Process after dispatch has matched
/// it to its original IWLAN reservation. A cellular process is not a source.
#[derive(Clone, Copy)]
pub struct Process {
    pub owner: Binding,
    pub worker: u64,
    pub phase: Phase,
    pub ready: bool,
    pub registered: bool,
    pub registration: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Progress {
    Unknown,
    Starting,
    Ready,
    Registered,
}

impl Process {
    /// The caller can inspect a projection without constructing a Lease.
    /// This alone grants no access to the lifecycle or the SIP owner.
    pub fn progress(self, expected: Scope) -> Progress {
        if self.owner != expected.binding
            || self.owner.generation == 0
            || self.worker == 0
            || self.worker != expected.worker_epoch
            || expected.registration_epoch == 0
            || self
                .registration
                .is_some_and(|epoch| epoch != expected.registration_epoch)
        {
            return Progress::Unknown;
        }
        match (self.phase, self.ready, self.registered, self.registration) {
            (Phase::Starting | Phase::Running, false, false, None) => Progress::Starting,
            (Phase::Running, true, false, _) => Progress::Ready,
            (Phase::Running, true, true, Some(_)) => Progress::Registered,
            _ => Progress::Unknown,
        }
    }
}

/// No receiver can construct a positive process observation from a lease
/// alone. Vacant requires the scheduler's affirmative idle evidence, not
/// just a missing process.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Worker {
    owner: Option<Lease>,
    progress: Progress,
    vacant: bool,
}

impl Worker {
    pub const UNKNOWN: Self = Self {
        owner: None,
        progress: Progress::Unknown,
        vacant: false,
    };
    pub const VACANT: Self = Self {
        vacant: true,
        ..Self::UNKNOWN
    };

    pub fn observe(lease: Lease, process: Process) -> Self {
        let progress = process.progress(lease.scope());
        if progress == Progress::Unknown {
            return Self::UNKNOWN;
        }
        Self {
            owner: Some(lease),
            progress,
            vacant: false,
        }
    }

    pub(super) fn registered(self, k: Lease) -> bool {
        self.owner == Some(k) && self.progress == Progress::Registered
    }

    pub(super) fn follows(self, k: Lease, previous: Self) -> bool {
        self.owner == Some(k)
            && match self.progress {
                Progress::Unknown => false,
                Progress::Starting => previous.vacant || previous.progress == Progress::Starting,
                Progress::Ready => previous.progress != Progress::Registered,
                Progress::Registered => true,
            }
    }
}
