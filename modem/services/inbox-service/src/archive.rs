//! The backend object and the original records remain visible until a
//! matching durable receipt. An unknown outcome never dispatches again.
use crate::journal::Operation;
use crate::{
    Backend, Binding, Completion, Error, Id, Inbox, Job, Kind, Payload, Reply, Result, Update,
};

pub(crate) struct Pending {
    op: Operation,
    target: Option<Id>,
    /// A replacement by PID: the object goes, but no client asked, so no
    /// Completion is produced.
    replace: bool,
    files: Vec<u64>,
    names: Vec<String>,
    // A verified receipt is consumed exactly once, even if MM's local
    // change queue needs to drain before removing the backend object.
    committed: bool,
    pub(crate) withdrawn: bool,
}

impl Inbox {
    pub fn pending(&self, id: Id) -> bool {
        self.pending.as_ref().is_some_and(|p| p.target == Some(id))
    }

    pub(crate) fn archiving(&self, file: u64) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| p.files.contains(&file))
    }

    /// Ok admits an asynchronous deletion. Await the exact Completion on
    /// poll. A synchronous error did not initiate an archive.
    pub fn delete(&mut self, backend: &mut Backend, id: Id, serial: u64) -> Result<Update> {
        self.refresh(backend, None)?;
        if self.busy() {
            return Err(Error::InProgress);
        }
        let message = self.messages.get(&id).ok_or(Error::NotFound)?;
        let owner = message.owner;
        if !self.current(owner) {
            return Err(Error::Stale);
        }
        if backend
            .unresolved()
            .is_some_and(|ticket| ticket.object() == id)
        {
            return Err(Error::InProgress);
        }
        let row = self.publication(backend, owner, id, message)?;
        self.archive(owner, serial, Some(id), row.files.to_vec())?;
        Ok(Update::default())
    }

    pub(crate) fn archive(
        &mut self,
        owner: Binding,
        serial: u64,
        target: Option<Id>,
        files: Vec<u64>,
    ) -> Result<()> {
        self.archive_with(owner, serial, target, files, false)
    }

    pub(crate) fn archive_with(
        &mut self,
        owner: Binding,
        serial: u64,
        target: Option<Id>,
        files: Vec<u64>,
        replace: bool,
    ) -> Result<()> {
        if serial <= self.last_serial || !self.current(owner) {
            return Err(Error::Stale);
        }
        if files.is_empty() || files.len() > usize::from(u8::MAX) {
            return Err(Error::InvalidArgs);
        }
        let op = Operation {
            owner,
            serial,
            count: files.len() as u8,
            automatic: target.is_none() || replace,
        };
        let mut names = Vec::with_capacity(files.len());
        let mut records = Vec::with_capacity(files.len());
        for file in &files {
            let active = self.active.get(file).ok_or(Error::Stale)?;
            let valid = match active.kind {
                Kind::Published(id) => target == Some(id),
                Kind::Sms => target.is_some(),
                Kind::Duplicate | Kind::Indicator => target.is_none(),
                Kind::Held => false,
            };
            if !valid
                || active.owner != owner
                || self.inventory.get(&active.record.name) != Some(file)
            {
                return Err(Error::Stale);
            }
            records.push(active.record.clone());
            names.push(active.record.name.clone());
        }
        self.disk.send(Job::Archive(op, records))?;
        self.last_serial = serial;
        self.pending = Some(Pending {
            op,
            target,
            replace,
            files,
            names,
            committed: false,
            withdrawn: false,
        });
        Ok(())
    }

    pub(crate) fn poll_archive(
        &mut self,
        backend: &mut Backend,
        update: &mut Update,
    ) -> Result<()> {
        let mut pending = self.pending.take().ok_or(Error::Protocol)?;
        let owner = pending.op.owner;
        let result = if pending.committed {
            self.finish_archive(backend, &pending, update)
        } else {
            match self.disk.poll() {
                Ok(None) => {
                    self.pending = Some(pending);
                    return Ok(());
                }
                Ok(Some(Reply::Archived(op))) if op == pending.op => {
                    pending.committed = true;
                    self.finish_archive(backend, &pending, update)
                }
                Ok(Some(Reply::Refused(op, error))) if op == pending.op => Err(error),
                _ => {
                    self.fault = true;
                    Err(Error::Aborted)
                }
            }
        };
        if pending.committed {
            match result {
                Err(Error::TooMany) => {
                    // Backend::delete failed its queue reservation before
                    // mutation. Keep the receipt and finish locally later.
                    self.pending = Some(pending);
                    return Ok(());
                }
                Err(e) if e != Error::Stale => self.fault = true,
                _ => (),
            }
        }
        if let Some(id) = pending.target.filter(|_| !pending.replace) {
            update.completion = Some(Completion {
                owner,
                serial: pending.op.serial,
                id,
                files: pending.files,
                result,
            });
            Ok(())
        } else {
            // Duplicates have no MM object or caller. There is deliberately
            // no automatic requeue after a storage rejection.
            result
        }
    }

    fn finish_archive(
        &mut self,
        backend: &mut Backend,
        pending: &Pending,
        update: &mut Update,
    ) -> Result<()> {
        let owner = pending.op.owner;
        let current = self.current(owner);
        if pending
            .files
            .iter()
            .zip(&pending.names)
            .any(|(file, name)| self.inventory.get(name) != Some(file))
        {
            return Err(Error::Protocol);
        }
        if let Some(id) = pending.target.filter(|_| current && !pending.withdrawn) {
            let message = self.messages.get(&id).ok_or(Error::Protocol)?;
            if message.owner != owner
                || message.files != pending.files
                || backend.object(id)?.owner != owner
            {
                return Err(Error::Protocol);
            }
            backend.delete(owner, id)?;
            if let Payload::Text(key) = message.payload {
                self.core.dismiss(owner, key)?
            }
            self.messages.remove(&id);
            self.replacements.forget(id.raw());
            update.removed.push(id);
        }
        for (file, name) in pending.files.iter().zip(&pending.names) {
            self.inventory.remove(name);
            self.active.remove(file);
            if !current {
                self.core.archived(owner, name);
            }
        }
        // An automatic archive has no client or object to notify. Losing
        // its owner must not discard the withdrawal or stop the other SIM.
        // Client deletions still require the original binding, including
        // an MMS withdrawn while its archive was in progress.
        if current || pending.target.is_none() || pending.replace {
            Ok(())
        } else {
            Err(Error::Stale)
        }
    }
}
