//! A durable archive marker precedes any publication. Populate and sync
//! all destination links before removing a single inbox entry. No replace,
//! automatic rollback, repeated write or implicit marker removal on restart.
use super::{
    files::{same, valid_name, Version},
    Binding, Error, Folder, Record, Slot, Spool, ARCHIVE_MARKER,
};
use std::collections::HashSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::sync::Arc;

#[must_use]
pub enum Receipt {
    Archived {
        owner: Binding,
        serial: u64,
        ids: Vec<u64>,
        moved: u16,
        duplicates: u16,
    },
    /// A durable effect may already exist. Never resubmit the operation.
    Unknown { owner: Binding, serial: u64 },
}

struct Plan<'a> {
    record: &'a Record,
    original: Version,
    existing: Option<Version>,
}

// The producer omits only IPC bytes 2, 3 and 4 in its file identity.
// Compare all other bytes directly, independently of the filename hash.
fn equivalent(a: &[u8], b: &[u8]) -> bool {
    a.len() >= 8 && a.len() == b.len() && a[..2] == b[..2] && a[5..] == b[5..]
}

impl Spool {
    /// The caller validates the current MM generation and its own ID map
    /// before entering this method. A preflight error moves no messages.
    pub fn archive(
        &mut self,
        owner: Binding,
        serial: u64,
        records: &[&Record],
    ) -> Result<Receipt, Error> {
        self.archive_using(owner, serial, records, || Ok(()))
    }

    fn archive_using(
        &mut self,
        owner: Binding,
        serial: u64,
        records: &[&Record],
        before_unlink: impl FnOnce() -> Result<(), Error>,
    ) -> Result<Receipt, Error> {
        self.guard()?;
        if serial <= self.last_serial || owner.generation == 0 {
            return Err(Error::Stale);
        }
        self.last_serial = serial;
        if records.is_empty() || records.len() > 255 {
            return Err(Error::InvalidArgs);
        }
        let mut ids = HashSet::with_capacity(records.len());
        let mut plans = Vec::with_capacity(records.len());
        for &record in records {
            if !ids.insert(record.id) {
                return Err(Error::InvalidArgs);
            }
            plans.push(self.preflight(owner, record)?);
        }
        self.guard()?;
        let mut marker = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.root.anchor.join(ARCHIVE_MARKER))?;
        self.uncertain = Some((owner, serial));
        if self.commit(&mut marker, &plans, before_unlink).is_err() {
            return Ok(Receipt::Unknown { owner, serial });
        }
        self.uncertain = None;
        for record in records {
            self.cursor[Folder::Inbox as usize].remove(&record.name);
        }
        let duplicates = plans.iter().filter(|p| p.existing.is_some()).count() as u16;
        Ok(Receipt::Archived {
            owner,
            serial,
            ids: records.iter().map(|r| r.id).collect(),
            moved: plans.len() as u16 - duplicates,
            duplicates,
        })
    }

    fn preflight<'a>(&self, owner: Binding, record: &'a Record) -> Result<Plan<'a>, Error> {
        if record.folder != Folder::Inbox
            || !Arc::ptr_eq(&self.source, &record.source)
            || !valid_name(&record.name)
            || record.slot().unwrap_or(Slot::One) != owner.slot
        {
            return Err(Error::Stale);
        }
        let seen = self.cursor[Folder::Inbox as usize]
            .get(&record.name)
            .ok_or(Error::Stale)?;
        if seen.id != record.id
            || seen.version.stamp != record.stamp
            || record.mtime_ns != record.stamp.mtime_ns as u64
        {
            return Err(Error::Stale);
        }
        if self.inbox.read(&record.name, seen.version, 1)?.raw != record.raw {
            return Err(Error::Changed);
        }
        let mut existing = None;
        if let Some(read) = &self.read {
            if read.metadata(&record.name)?.is_some() {
                let v = read.version(&record.name, 1)?;
                let dest = read.read(&record.name, v, 1)?;
                if !equivalent(&dest.raw, &record.raw) {
                    return Err(Error::Conflict);
                }
                existing = Some(v);
            }
        }
        Ok(Plan {
            record,
            original: seen.version,
            existing,
        })
    }

    fn verify_marker(&self, marker: &File) -> Result<(), Error> {
        self.check_directories()?;
        let on_disk = self.root.metadata(ARCHIVE_MARKER)?.ok_or(Error::Changed)?;
        self.root.regular(&on_disk, 1)?;
        if !same(&on_disk, &marker.metadata()?) {
            return Err(Error::Changed);
        }
        Ok(())
    }

    fn commit(
        &mut self,
        marker: &mut File,
        plans: &[Plan<'_>],
        before_unlink: impl FnOnce() -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.verify_marker(marker)?;
        marker.write_all(b"pending-v1\n")?;
        marker.sync_all()?;
        self.root.file.sync_all()?;
        if self.read.is_none() {
            DirBuilder::new()
                .mode(0o700)
                .create(self.root.anchor.join(Folder::Read.name()))?;
            self.root.file.sync_all()?;
            self.read = self.root.child(Folder::Read)?;
        }
        let read = self.read.as_ref().ok_or(Error::Missing)?;
        let mut staged = Vec::with_capacity(plans.len());
        for plan in plans {
            self.verify_marker(marker)?;
            let r = plan.record;
            if self.inbox.version(&r.name, 1)? != plan.original {
                return Err(Error::Changed);
            }
            let (source, destination, links) = if let Some(existing) = plan.existing {
                (plan.original, existing, 1)
            } else {
                // Publication is atomic and refuses any existing destination.
                fs::hard_link(self.inbox.anchor.join(&r.name), read.anchor.join(&r.name))?;
                let linked = self.inbox.version(&r.name, 2)?;
                if linked.stamp != plan.original.stamp {
                    return Err(Error::Changed);
                }
                (linked, linked, 2)
            };
            let archived = read.read(&r.name, destination, links)?;
            if !equivalent(&archived.raw, &r.raw) {
                return Err(Error::Changed);
            }
            archived.file.sync_all()?;
            staged.push((source, destination, links));
        }
        read.file.sync_all()?;
        before_unlink()?;
        // Do not remove even the first original if another member of the
        // group changed while the complete archive was being staged.
        self.verify_marker(marker)?;
        for (plan, &(source, destination, links)) in plans.iter().zip(&staged) {
            let name = &plan.record.name;
            if self.inbox.version(name, links)? != source
                || read.version(name, links)? != destination
            {
                return Err(Error::Changed);
            }
        }
        let mut complete = Vec::with_capacity(plans.len());
        for (plan, (source, destination, links)) in plans.iter().zip(staged) {
            self.verify_marker(marker)?;
            let r = plan.record;
            let stored = read.read(&r.name, destination, links)?;
            let input = self.inbox.read(&r.name, source, links)?;
            if input.raw != r.raw || !equivalent(&stored.raw, &input.raw) {
                return Err(Error::Changed);
            }
            if read.version(&r.name, links)? != destination
                || self.inbox.version(&r.name, links)? != source
            {
                return Err(Error::Changed);
            }
            fs::remove_file(self.inbox.anchor.join(&r.name))?;
            let final_version = read.version(&r.name, 1)?;
            if self.inbox.metadata(&r.name)?.is_some() || final_version.stamp != destination.stamp {
                return Err(Error::Changed);
            }
            stored.file.sync_all()?;
            complete.push(final_version);
        }
        self.inbox.file.sync_all()?;
        read.file.sync_all()?;
        self.verify_marker(marker)?;
        for (plan, expected) in plans.iter().zip(complete) {
            let name = &plan.record.name;
            if self.inbox.metadata(name)?.is_some() || read.version(name, 1)? != expected {
                return Err(Error::Changed);
            }
        }
        fs::remove_file(self.root.anchor.join(ARCHIVE_MARKER))?;
        self.root.file.sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
