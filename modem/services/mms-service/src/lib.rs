//! Single-owner adapter for the MMS-only branch of an inbox scan.
//!
//! The inbox retains the records. The adapter borrows them for reassembly
//! and returns owned messages once, without direct transport or storage I/O.
//!
//! ```
//! use a22x_mms_service::{Service, Method, MMS_APN_TYPE};
//! let service = Service::default();
//! assert!(service.reserved(Method::Connect { apn_type: MMS_APN_TYPE, apn: None }));
//! assert!(service.state().published().is_none());
//! assert!(service.deadline_ns().is_none());
//! ```
#![forbid(unsafe_code)]

use a22x_inbox_core::MAX_FILES;
use a22x_inbox_io::Folder;
pub use a22x_inbox_io::Record;
pub use a22x_mms_core::{
    Bearer, Binding, Context, Database, Error, Event, ExportToken, Family, FileId, Intent, Method,
    Profile, Protocol, Registration, Request, Slot, State, Unavailable, MAX_DATABASE_SIZE,
    MAX_LIFETIME_NS, MMS_APN_TYPE, MMS_BEARER_INDEX,
};
use a22x_mms_core::{Change, Collection, Stamp, Update};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{BuildHasher, RandomState};

#[cfg(test)]
mod driver_tests;

// The spool's durable archive receipt covers at most 255 distinct sources,
// including any duplicate fragments retained by the reassembler.
const MAX_ARCHIVE_FILES: usize = u8::MAX as usize;

/// Apply in order on the MM owner thread. A Publish goes to Inbox::publish_mms
/// once. The inbox obtains timestamp and sender from files[0].
#[must_use]
pub enum Action {
    Export {
        owner: Binding,
        token: ExportToken,
    },
    Advertise {
        owner: Binding,
    },
    Refresh {
        owner: Binding,
    },
    Withdraw {
        owner: Binding,
    },
    Publish {
        owner: Binding,
        files: Vec<FileId>,
        data: Vec<u8>,
    },
}

/// A rejected confirmation can still require a withdrawal. The owner must
/// process these actions before returning an error to its caller.
#[must_use]
pub struct Rejection {
    pub reason: Unavailable,
    pub actions: Vec<Action>,
}

impl std::fmt::Debug for Rejection {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("Rejection")
            .field("reason", &self.reason)
            .field("actions", &self.actions.len())
            .finish()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Held,
    Offered { first: FileId, index: u8, count: u8 },
    Published,
    Uncertain,
}

// Identity witnesses only. No raw frame, text, subscriber ID or path retained.
struct File {
    stamp: Stamp,
    tag: u64,
    phase: Phase,
}

#[derive(Default)]
pub struct Service {
    state: State,
    files: BTreeMap<FileId, File>,
    // Per-instance ephemeral tag catches changed public Record fields between
    // callbacks. It is not a substitute for the spool's durable file checks.
    tags: RandomState,
    failed: bool,
}

/// One observation from the dedicated driver. The caller supplies the two
/// local profile sources separately, in D18's provider/Android priority.
/// The modem owner's current binding is checked independently at admission.
#[derive(Clone, Copy)]
pub struct DriverRequest<'a> {
    pub owner: Binding,
    pub registration: Registration<'a>,
    pub providers: Database<'a>,
    pub apns: Database<'a>,
}

fn stamp(record: &Record) -> Stamp {
    let source = record.stamp;
    Stamp {
        dev: source.dev,
        ino: source.ino,
        mtime_ns: source.mtime_ns,
        size: source.size,
    }
}

fn verify(record: &Record) -> Result<(), Error> {
    if record.id == 0
        || record.folder != Folder::Inbox
        || record.slot() != Some(Slot::One)
        || record.stamp.mtime_ns < 0
        || record.stamp.mtime_ns as u64 != record.mtime_ns
        || !(8..=261).contains(&record.raw.len())
        || record.stamp.size != record.raw.len() as u64 * 2 + 1
        || record.raw[0] != 2
        || usize::from(record.raw[5]) + 6 != record.raw.len()
    {
        return Err(Error::Protocol);
    }
    Ok(())
}

impl Service {
    /// Read-only access to the bearer, staged token, settings and paths.
    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.state.deadline_ns()
    }

    pub fn reserved(&self, method: Method<'_>) -> bool {
        self.state.reserved(method)
    }

    /// Begin once against a complete, stable snapshot of the shared Inbox.
    /// None denotes an uncommitted inventory, never an empty inbox. Keep
    /// opaque IDs only. Neither this turn nor a failed selection starts IO.
    pub fn begin(
        &mut self,
        current: Binding,
        serial: u64,
        now_ns: u64,
        driver: DriverRequest<'_>,
        inventory: impl FnOnce() -> Option<Vec<FileId>>,
    ) -> Result<Intent, Unavailable> {
        if self.state.intent().is_some() {
            return Err(Unavailable::InProgress);
        }
        if current.slot != Slot::One || current.generation == 0 {
            return Err(Unavailable::SimUnavailable);
        }
        if driver.owner != current {
            return Err(Unavailable::StaleRequest);
        }
        let mut existing = inventory().ok_or(Unavailable::NotReady)?;
        // Inbox::index admits up to MAX_FILES per lane. Reject an incomplete
        // or inconsistent view before changing any generation or held file.
        if existing.len() > 2 * MAX_FILES {
            return Err(Unavailable::NotReady);
        }
        existing.sort_unstable();
        if existing.first() == Some(&0) || existing.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(Unavailable::NotReady);
        }
        self.prepare(
            current,
            serial,
            now_ns,
            Request {
                registration: driver.registration,
                providers: driver.providers,
                apns: driver.apns,
                existing: &existing,
            },
        )
    }

    /// The owner provides the complete Inbox::existing() snapshot. Only the
    /// driver may initiate this operation, never a public Connect request.
    pub fn prepare(
        &mut self,
        owner: Binding,
        serial: u64,
        now_ns: u64,
        request: Request<'_>,
    ) -> Result<Intent, Unavailable> {
        let intent = self.state.prepare(owner, serial, now_ns, request)?;
        self.files.clear();
        self.failed = false;
        Ok(intent)
    }

    fn transition(&mut self, previous: Option<Intent>, update: Update) -> Vec<Action> {
        let mut actions = Vec::new();
        if update.withdraw {
            if let Some(intent) = previous {
                // A replacement check carries the *new* Binding. Withdrawal
                // is always scoped to the owner of the previous context.
                actions.push(Action::Withdraw {
                    owner: intent.binding(),
                });
            }
            for file in self.files.values_mut() {
                file.phase = match file.phase {
                    Phase::Published => Phase::Held,
                    Phase::Offered { .. } => Phase::Uncertain,
                    other => other,
                };
            }
        }
        let Some(intent) = self.state.intent() else {
            self.files.clear();
            self.failed = false;
            return actions;
        };
        let owner = intent.binding();
        match update.change {
            Change::None => {}
            Change::Export(token) => actions.push(Action::Export { owner, token }),
            Change::Advertise => actions.push(Action::Advertise { owner }),
            Change::Refresh => actions.push(Action::Refresh { owner }),
        }
        actions
    }

    /// Use BOOTTIME nanoseconds. A failed scan must be interrupted before
    /// another confirmation or scan can proceed.
    pub fn observe(
        &mut self,
        owner: Binding,
        now_ns: u64,
        event: Event<'_>,
    ) -> Result<Vec<Action>, Rejection> {
        let previous = self.state.intent();
        if self.failed && previous.is_some_and(|intent| intent.binding() == owner) {
            return Err(Rejection {
                reason: Unavailable::NotReady,
                actions: self.interrupt(owner),
            });
        }
        match self.state.observe(owner, now_ns, event) {
            Ok(update) => Ok(self.transition(previous, update)),
            Err(error) => {
                let update = Update {
                    withdraw: error.withdraw,
                    change: Change::None,
                };
                Err(Rejection {
                    reason: error.reason,
                    actions: self.transition(previous, update),
                })
            }
        }
    }

    pub fn check(
        &mut self,
        owner: Binding,
        now_ns: u64,
        registration: Registration<'_>,
    ) -> Vec<Action> {
        let previous = self.state.intent();
        if self.failed && previous.is_some_and(|intent| intent.binding() == owner) {
            return self.interrupt(owner);
        }
        let update = self.state.check(owner, now_ns, registration);
        self.transition(previous, update)
    }

    /// Call on loss of this generation or any incomplete poll_with scan.
    pub fn interrupt(&mut self, owner: Binding) -> Vec<Action> {
        let previous = self.state.intent();
        let update = self.state.interrupt(owner);
        self.transition(previous, update)
    }

    fn tag(&self, record: &Record) -> u64 {
        self.tags.hash_one((&record.name, &record.raw))
    }

    /// Callback for Inbox::poll_with, after successful SMS decoding and
    /// before SMS dedup. A true return asks the inbox to retain the original.
    pub fn accept(&mut self, owner: Binding, record: &Record) -> Result<bool, Error> {
        // Only a positively attributed, live SIM1 arrival can be claimed.
        if owner.slot != Slot::One
            || record.slot() != Some(Slot::One)
            || record.folder != Folder::Inbox
        {
            return Ok(false);
        }
        if owner.generation == 0
            || self
                .state
                .intent()
                .is_some_and(|intent| intent.binding() != owner)
        {
            return Err(Error::Stale);
        }
        if self.failed {
            return Err(Error::Aborted);
        }
        let result = self.accept_current(owner, record);
        if result.is_err() && self.state.intent().is_some() {
            self.failed = true;
        }
        result
    }

    fn accept_current(&mut self, owner: Binding, record: &Record) -> Result<bool, Error> {
        if self.state.intent().is_none() {
            // Outside a driver session the ordinary SMS decoder stays in
            // charge. Only the exact stamp retained across reset is held.
            return Ok(matches!(
                self.state
                    .collect(owner, record.id, stamp(record), &record.raw),
                Collection::Held
            ));
        }
        verify(record)?;
        let id = record.id;
        let stamp = stamp(record);
        if let Some(old) = self.files.get(&id) {
            if old.stamp != stamp || old.tag != self.tag(record) {
                return Err(Error::Stale);
            }
            return Ok(true);
        }
        if matches!(
            self.state.collect(owner, id, stamp, &record.raw),
            Collection::Sms
        ) {
            return Ok(false);
        }
        if self.files.len() >= MAX_FILES {
            return Err(Error::TooMany);
        }
        self.files.insert(
            id,
            File {
                stamp,
                tag: self.tag(record),
                phase: Phase::Held,
            },
        );
        Ok(true)
    }

    /// After a complete poll_with, supply the whole Inbox::held(owner)
    /// view. Do not retain a borrow while applying actions. An error aborts
    /// the batch; immediately process interrupt(owner) and keep the sources.
    pub fn finish(
        &mut self,
        owner: Binding,
        now_ns: u64,
        registration: Registration<'_>,
        records: &[&Record],
    ) -> Result<Vec<Action>, Error> {
        if owner.slot != Slot::One {
            return Ok(Vec::new());
        }
        if let Some(intent) = self.state.intent() {
            if owner.generation < intent.binding().generation {
                return Err(Error::Stale);
            }
            if self.failed && owner == intent.binding() {
                return Err(Error::Aborted);
            }
        }
        let actions = self.check(owner, now_ns, registration);
        if !actions.is_empty() || self.state.context().is_none() {
            return Ok(actions);
        }
        let result = self.batch(owner, now_ns, registration, records);
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    fn batch(
        &mut self,
        owner: Binding,
        now_ns: u64,
        registration: Registration<'_>,
        records: &[&Record],
    ) -> Result<Vec<Action>, Error> {
        if records.len() > MAX_FILES {
            return Err(Error::TooMany);
        }
        let mut seen = BTreeSet::new();
        let mut incoming = Vec::new();
        for &record in records {
            verify(record)?;
            if !seen.insert(record.id) {
                return Err(Error::Stale);
            }
            let Some(file) = self.files.get(&record.id) else {
                // The inbox may still hold records from before prepare.
                // A borrowed view alone never constitutes fresh admission.
                continue;
            };
            if file.stamp != stamp(record) || file.tag != self.tag(record) {
                return Err(Error::Stale);
            }
            if file.phase != Phase::Held {
                continue;
            }
            match self
                .state
                .collect(owner, record.id, file.stamp, &record.raw)
            {
                Collection::Part(part) => incoming.push(part),
                Collection::Held => {} // pre-existing file at prepare
                Collection::Sms => return Err(Error::Protocol),
            }
        }
        if self
            .files
            .iter()
            .any(|(id, f)| f.phase == Phase::Held && !seen.contains(id))
        {
            return Err(Error::Aborted);
        }
        // All eligible records have been validated. Reassemble without
        // sorting or cloning the originals and keep the first part's ID.
        let previous = self.state.intent();
        let (update, messages) = self.state.deliver(owner, now_ns, registration, incoming);
        let mut actions = self.transition(previous, update);
        if messages
            .iter()
            .any(|message| message.files.len() > MAX_ARCHIVE_FILES)
        {
            return Err(Error::TooMany);
        }
        for message in messages {
            let first = *message.files.first().ok_or(Error::Protocol)?;
            let count = message.files.len() as u8;
            for (index, id) in message.files.iter().enumerate() {
                let file = self.files.get_mut(id).ok_or(Error::Stale)?;
                file.phase = Phase::Offered {
                    first,
                    index: index as u8,
                    count,
                };
            }
            actions.push(Action::Publish {
                owner,
                files: message.files,
                data: message.payload.into_owned(),
            });
        }
        Ok(actions)
    }

    /// Only call after a successful Inbox::publish_mms for exactly this
    /// ordered set. Unknown results must stay unacknowledged and never retry.
    pub fn published(&mut self, owner: Binding, files: &[FileId]) -> Result<(), Error> {
        if self.failed {
            return Err(Error::Aborted);
        }
        if self
            .state
            .context()
            .is_none_or(|context| context.request.binding() != owner)
        {
            return Err(Error::Stale);
        }
        let first = *files.first().ok_or(Error::InvalidArgs)?;
        let count = u8::try_from(files.len()).map_err(|_| Error::TooMany)?;
        for (index, id) in files.iter().enumerate() {
            let expected = Phase::Offered {
                first,
                index: index as u8,
                count,
            };
            match self.files.get(id).map(|file| file.phase) {
                Some(Phase::Uncertain) => return Err(Error::Aborted),
                Some(phase) if phase == expected => {}
                _ => return Err(Error::Stale),
            }
        }
        for id in files {
            self.files.get_mut(id).ok_or(Error::Stale)?.phase = Phase::Published;
        }
        Ok(())
    }

    /// Only completed, durable inbox archive receipts release these IDs.
    pub fn forget(&mut self, files: &[FileId]) {
        self.state.forget(files);
        for id in files {
            self.files.remove(id);
        }
    }
}
