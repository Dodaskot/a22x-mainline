//! Descriptor-relative D18 marker storage. The MM owner supplies a private
//! staging directory, the generation, both clocks and an independent result.
//! No permission to operate a modem, bearer or network is represented here.
#![deny(unsafe_op_in_unsafe_fn)]
#![doc = include_str!("../README.uk.md")]

mod markers;

pub use a22x_radio_core::{Binding, DataChange, Outcome, Power, Slot, Snapshot};
use markers::{Access, Directory, Marker, Pair, Stamp};
use std::cell::Cell;
use std::fs::File;
use std::io;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Root,
    Marker,
    Io,
    Clock,
    Changed,
    Stale,
    NoChange,
    InvalidIntent,
    Uncertain,
    Conflict,
    OwnerLost,
}

/// Decisions with no identified SIM use the owner's explicit global scope.
/// A stale slot can never be silently promoted to Global.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    Global,
    Line(Binding),
}

impl From<Binding> for Scope {
    fn from(value: Binding) -> Self {
        Self::Line(value)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Intent {
    Data(DataChange),
    /// Record an independently confirmed primary flight transition.
    /// No secondary follow or temporary reselection may change this marker.
    Flight(Power),
}

impl Intent {
    fn target(self) -> Result<(Marker, bool), Error> {
        match self {
            Self::Data(DataChange::Disable) => Ok((Marker::Data, true)),
            Self::Data(DataChange::Enable) => Ok((Marker::Data, false)),
            Self::Data(DataChange::None) => Err(Error::InvalidIntent),
            Self::Flight(power) => Ok((Marker::Flight, power == Power::Off)),
        }
    }
}

#[derive(Clone, Copy)]
struct Attempt {
    scope: Scope,
    serial: u64,
    intent: Intent,
    before: Pair,
    created: Option<Stamp>,
}

#[derive(Clone, Copy)]
struct AppliedData {
    scope: Scope,
    change: DataChange,
    after: Pair,
}

#[derive(Default)]
struct Lease {
    generation: u64,
    active: bool,
}

pub struct Files {
    directory: Directory,
    leases: [Lease; 2],
    owner_lost: bool,
    serial: u64,
    clock: Cell<Option<(u64, u64)>>,
    sampled: Cell<Option<Pair>>,
    pending: Option<Attempt>,
    data: Cell<Option<AppliedData>>,
}

impl Files {
    /// The caller retains sole writer ownership. The root must be a live
    /// directory descriptor usable for fsync, owned by this effective UID.
    pub fn open(root: File) -> Result<Self, Error> {
        Self::from_directory(Directory::open(root, Access::Private)?)
    }

    /// Only MM admission may supply its pinned root-owned /run descriptor.
    /// Both markers are observed, only the primary data marker can change.
    pub fn admitted_run(root: File) -> Result<Self, Error> {
        Self::from_directory(Directory::open(root, Access::Runtime)?)
    }

    pub fn data_only(&self) -> bool {
        self.directory.data_only()
    }

    fn from_directory(directory: Directory) -> Result<Self, Error> {
        directory.read()?;
        Ok(Self {
            directory,
            leases: Default::default(),
            owner_lost: false,
            serial: 0,
            clock: Cell::new(None),
            sampled: Cell::new(None),
            pending: None,
            data: Cell::new(None),
        })
    }

    fn current(&self, scope: Scope) -> Result<(), Error> {
        if self.owner_lost {
            return Err(Error::OwnerLost);
        }
        if let Scope::Line(owner) = scope {
            let lease = &self.leases[owner.slot as usize];
            if !lease.active || lease.generation != owner.generation {
                return Err(Error::Stale);
            }
        }
        Ok(())
    }

    fn clear_slot(&mut self, slot: Slot) {
        self.sampled.set(None);
        if self.data.get().is_some_and(
            |receipt| matches!(receipt.scope, Scope::Line(owner) if owner.slot == slot),
        ) {
            self.data.set(None);
        }
    }

    pub fn bind(&mut self, binding: Binding) -> Result<(), Error> {
        self.current(Scope::Global)?;
        let lease = &mut self.leases[binding.slot as usize];
        if binding.generation <= lease.generation {
            return self.current(binding.into());
        }
        *lease = Lease {
            generation: binding.generation,
            active: true,
        };
        self.clear_slot(binding.slot);
        Ok(())
    }

    pub fn interrupt(&mut self, binding: Binding) -> Result<(), Error> {
        self.current(binding.into())?;
        self.leases[binding.slot as usize].active = false;
        self.clear_slot(binding.slot);
        Ok(())
    }

    /// Terminal for this owner. An unresolved IO token stays queryable.
    pub fn owner_lost(&mut self) {
        self.owner_lost = true;
        self.sampled.set(None);
        self.data.set(None);
    }

    /// Supply BOOTTIME and MONOTONIC from one observation in that order.
    /// Pass None for polling. Report a successful Data change on the next
    /// snapshot only. Later polls cannot invent a fresh data-off edge.
    /// RF blocking and idle policy come from the owner.
    pub fn snapshot(
        &self,
        boot_ns: u64,
        monotonic_ns: u64,
        blocked: bool,
        idle: bool,
        change: DataChange,
    ) -> Result<Snapshot, Error> {
        self.sampled.set(None);
        self.current(Scope::Global)?;
        if monotonic_ns > boot_ns
            || self
                .clock
                .get()
                .is_some_and(|(b, m)| boot_ns < b || monotonic_ns < m)
        {
            return Err(Error::Clock);
        }
        self.clock.set(Some((boot_ns, monotonic_ns)));
        let receipt = self.data.take();
        let pair = self.directory.read()?;
        if change != DataChange::None {
            let receipt = receipt.ok_or(Error::Stale)?;
            self.current(receipt.scope)?;
            if receipt.change != change || pair != receipt.after {
                return Err(Error::Changed);
            }
        }
        self.sampled.set(Some(pair));
        Ok(Snapshot {
            monotonic_ns,
            idle,
            blocked,
            change,
            data_off: pair.get(Marker::Data).is_some(),
            radio: if pair.get(Marker::Flight).is_some() {
                Power::Off
            } else {
                Power::On
            },
        })
    }

    pub fn uncertain(&self) -> Option<(Scope, u64)> {
        self.pending.map(|p| (p.scope, p.serial))
    }

    /// Use a fresh IO serial and the BOOTTIME from the preceding snapshot.
    /// Err is pre-mutation. Once create or unlink has started even an error
    /// from that first syscall returns Unknown and consumes the token.
    pub fn apply(
        &mut self,
        scope: impl Into<Scope>,
        serial: u64,
        now_ns: u64,
        intent: Intent,
    ) -> Result<Outcome, Error> {
        self.apply_with(scope.into(), serial, now_ns, intent, File::sync_all)
    }

    fn apply_with(
        &mut self,
        scope: Scope,
        serial: u64,
        now_ns: u64,
        intent: Intent,
        sync_parent: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<Outcome, Error> {
        self.current(scope)?;
        if self.pending.is_some() {
            return Err(Error::Uncertain);
        }
        if serial <= self.serial {
            return Err(Error::Stale);
        }
        self.serial = serial;
        let before = self.sampled.take().ok_or(Error::Stale)?;
        if self.clock.get().map(|(boot, _)| boot) != Some(now_ns) {
            return Err(Error::Clock);
        }
        let (marker, present) = intent.target()?;
        if self.data_only()
            && (marker != Marker::Data
                || !matches!(
                    scope,
                    Scope::Line(Binding {
                        slot: Slot::One,
                        ..
                    })
                ))
        {
            return Err(Error::InvalidIntent);
        }
        if marker == Marker::Flight
            && matches!(
                scope,
                Scope::Line(Binding {
                    slot: Slot::Two,
                    ..
                })
            )
        {
            return Err(Error::InvalidIntent);
        }
        if self.directory.read()? != before {
            return Err(Error::Changed);
        }
        if before.get(marker).is_some() == present {
            return Err(Error::NoChange);
        }
        let removal = if present {
            None
        } else {
            Some(self.directory.removal_target(marker, before)?)
        };
        let attempt = self.pending.insert(Attempt {
            scope,
            serial,
            intent,
            before,
            created: None,
        });
        if marker == Marker::Data {
            self.data.set(None);
        }
        match self
            .directory
            .commit(marker, before, removal, &mut attempt.created, sync_parent)
        {
            Ok(after) => {
                let committed = *attempt;
                self.confirm(committed, after);
                self.pending = None;
                Ok(Outcome::Confirmed)
            }
            Err(_) => Ok(Outcome::Unknown),
        }
    }

    fn confirm(&self, attempt: Attempt, after: Pair) {
        if let Intent::Data(change) = attempt.intent {
            if self.current(attempt.scope).is_ok() {
                self.data.set(Some(AppliedData {
                    scope: attempt.scope,
                    change,
                    after,
                }));
            }
        }
    }

    /// Only the original token plus an independent verdict and matching
    /// current marker state may clear an ambiguity. Never replays the IO.
    pub fn reconcile(
        &mut self,
        scope: impl Into<Scope>,
        serial: u64,
        outcome: Outcome,
    ) -> Result<(), Error> {
        let attempt = self.pending.ok_or(Error::Stale)?;
        if attempt.scope != scope.into() || attempt.serial != serial {
            return Err(Error::Stale);
        }
        let (marker, present) = attempt.intent.target()?;
        let current = self.directory.read()?;
        if current.get(marker.other()) != attempt.before.get(marker.other()) {
            return Err(Error::Conflict);
        }
        match outcome {
            Outcome::Confirmed
                if current.get(marker).is_some() == present
                    && current.get(marker) == attempt.created =>
            {
                self.confirm(attempt, current)
            }
            Outcome::Rejected if current.get(marker) == attempt.before.get(marker) => {}
            _ => return Err(Error::Conflict),
        }
        self.sampled.set(None);
        self.pending = None;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use support::Stage;

    const A: Binding = Binding {
        slot: Slot::One,
        generation: 1,
    };
    const NEW: Binding = Binding { generation: 2, ..A };
    const DISABLE: Intent = Intent::Data(DataChange::Disable);

    fn unsynced(_: &File) -> io::Result<()> {
        Err(io::Error::from_raw_os_error(libc::EIO))
    }

    fn unknown(stage: &Stage) -> Files {
        let mut files = Files::open(stage.directory()).unwrap();
        files.bind(A).unwrap();
        files
            .snapshot(12, 10, false, true, DataChange::None)
            .unwrap();
        assert_eq!(
            files.apply_with(A.into(), 1, 12, DISABLE, unsynced),
            Ok(Outcome::Unknown)
        );
        assert_eq!(files.uncertain(), Some((A.into(), 1)));
        assert!(stage.root.join("a22x-data-off").is_file());
        files
    }

    #[test]
    fn ambiguous_create_needs_original_scope_token_and_consistent_evidence() {
        let stage = Stage::new();
        let mut files = unknown(&stage);
        assert!(
            files
                .snapshot(13, 11, false, true, DataChange::None)
                .unwrap()
                .data_off
        );
        assert_eq!(
            files.apply(Scope::Global, 2, 13, Intent::Flight(Power::Off)),
            Err(Error::Uncertain)
        );
        assert_eq!(
            files.reconcile(Scope::Global, 1, Outcome::Confirmed),
            Err(Error::Stale)
        );
        assert_eq!(files.reconcile(A, 2, Outcome::Confirmed), Err(Error::Stale));
        assert_eq!(
            files.reconcile(A, 1, Outcome::Unknown),
            Err(Error::Conflict)
        );
        assert_eq!(
            files.reconcile(A, 1, Outcome::Rejected),
            Err(Error::Conflict)
        );
        assert_eq!(files.uncertain(), Some((A.into(), 1)));
        files.reconcile(A, 1, Outcome::Confirmed).unwrap();
        assert_eq!(files.uncertain(), None);
        assert!(
            files
                .snapshot(13, 11, false, true, DataChange::Disable)
                .unwrap()
                .data_off
        );
        assert_eq!(files.apply(A, 1, 13, DISABLE), Err(Error::Stale));
    }

    #[test]
    fn interrupt_cannot_assign_an_ambiguous_marker_to_a_replacement() {
        let stage = Stage::new();
        let mut files = unknown(&stage);
        files.interrupt(A).unwrap();
        files.bind(NEW).unwrap();
        assert_eq!(files.apply(NEW, 2, 13, DISABLE), Err(Error::Uncertain));
        assert_eq!(
            files.reconcile(NEW, 1, Outcome::Confirmed),
            Err(Error::Stale)
        );
        files.reconcile(A, 1, Outcome::Confirmed).unwrap();
        assert_eq!(
            files.snapshot(13, 11, false, true, DataChange::Disable),
            Err(Error::Stale)
        );
        assert!(
            files
                .snapshot(13, 11, false, true, DataChange::None)
                .unwrap()
                .data_off
        );
    }

    #[test]
    fn unrelated_replacement_cannot_confirm_a_lost_receipt() {
        use std::os::unix::fs::OpenOptionsExt;
        let stage = Stage::new();
        let mut files = unknown(&stage);
        let marker = stage.root.join("a22x-data-off");
        fs::rename(&marker, stage.root.join("original")).unwrap();
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&marker)
            .unwrap();
        assert_eq!(
            files.reconcile(A, 1, Outcome::Confirmed),
            Err(Error::Conflict)
        );
        assert_eq!(files.uncertain(), Some((A.into(), 1)));
    }

    #[test]
    fn ambiguous_remove_persists_across_owner_loss() {
        let stage = Stage::new();
        let mut files = unknown(&stage);
        files.reconcile(A, 1, Outcome::Confirmed).unwrap();
        files
            .snapshot(13, 11, false, true, DataChange::Disable)
            .unwrap();
        let enable = Intent::Data(DataChange::Enable);
        assert_eq!(
            files.apply_with(A.into(), 2, 13, enable, unsynced),
            Ok(Outcome::Unknown)
        );
        assert!(!stage.root.join("a22x-data-off").exists());
        files.owner_lost();
        assert_eq!(files.uncertain(), Some((A.into(), 2)));
        assert_eq!(
            files.apply(Scope::Global, 3, 14, DISABLE),
            Err(Error::OwnerLost)
        );
        files.reconcile(A, 2, Outcome::Confirmed).unwrap();
        assert_eq!(files.uncertain(), None);
        assert_eq!(files.bind(NEW), Err(Error::OwnerLost));
    }

    #[test]
    fn missing_after_create_leaves_a_fence_without_automatic_repair() {
        let stage = Stage::new();
        let mut files = Files::open(stage.directory()).unwrap();
        files
            .snapshot(12, 10, false, true, DataChange::None)
            .unwrap();
        let result = files.apply_with(Scope::Global, 1, 12, DISABLE, |parent| {
            fs::remove_file(stage.root.join("a22x-data-off"))?;
            parent.sync_all()
        });
        assert_eq!(result, Ok(Outcome::Unknown));
        assert_eq!(
            files.reconcile(Scope::Global, 1, Outcome::Confirmed),
            Err(Error::Conflict)
        );
        files
            .reconcile(Scope::Global, 1, Outcome::Rejected)
            .unwrap();
        assert_eq!(files.uncertain(), None);
        assert!(!stage.root.join("a22x-data-off").exists());
        assert_eq!(
            files.apply(Scope::Global, 1, 12, DISABLE),
            Err(Error::Stale)
        );
    }
}
