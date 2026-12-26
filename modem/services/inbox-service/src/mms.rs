//! Optional SIM1 filter. The MM owner invokes a separately authorised MMS
//! collector. A withheld record is never an implicit SMS fallback.
use crate::{
    Backend, Binding, Error, Id, Inbox, Kind, Message, Payload, Record, Result, Slot, Update,
};
use std::collections::BTreeSet;

impl Inbox {
    /// Borrow original records in stable order. No copies of raw PDUs pass
    /// back from the collector. Withdrawn publications become eligible again.
    pub fn held(&self, owner: Binding) -> Vec<&Record> {
        if self.fault || owner.slot != Slot::One || !self.current(owner) {
            return Vec::new();
        }
        self.active
            .values()
            .filter(|f| f.owner == owner && f.kind == Kind::Held && !self.archiving(f.record.id))
            .map(|f| f.record.as_ref())
            .collect()
    }

    pub fn data(&self, id: Id) -> Option<&[u8]> {
        match &self.messages.get(&id)?.payload {
            Payload::Mms(body) => Some(body),
            Payload::Text(_) => None,
        }
    }

    /// Called only on the collector's explicit Publish action. Empty text
    /// establishes a received SMS object. MM exposes the bytes via Data.
    pub fn publish_mms(
        &mut self,
        backend: &mut Backend,
        owner: Binding,
        files: &[u64],
        data: Vec<u8>,
    ) -> Result<Id> {
        self.refresh(backend, None)?;
        if owner.slot != Slot::One || !self.current(owner) {
            return Err(Error::Stale);
        }
        if files.is_empty()
            || files.len() > usize::from(u8::MAX)
            || data.is_empty()
            || data.len() > 140 * files.len()
        {
            return Err(Error::InvalidArgs);
        }
        let mut unique = BTreeSet::new();
        for file in files {
            let f = self.active.get(file).ok_or(Error::NotFound)?;
            if f.owner != owner || f.kind != Kind::Held || self.archiving(*file) {
                return Err(Error::Stale);
            }
            if !unique.insert(*file) {
                return Err(Error::InvalidArgs);
            }
        }
        let message = self.active[&files[0]]
            .record
            .entry()
            .map_err(crate::io_error)?
            .ok_or(Error::Protocol)?
            .message;
        let id = self.incoming(backend, owner, message.sender, String::new())?;
        for file in files {
            self.active.get_mut(file).ok_or(Error::Stale)?.kind = Kind::Published(id)
        }
        self.messages.insert(
            id,
            Message {
                owner,
                files: files.to_vec(),
                timestamp: message.timestamp,
                payload: Payload::Mms(data),
                binary: None,
            },
        );
        Ok(id)
    }

    /// Withdraw only binary MM objects. Files stay untouched. An in-flight
    /// client archive retains exclusive use of its parts until its reply.
    pub fn withdraw_mms(&mut self, backend: &mut Backend, owner: Binding) -> Result<Update> {
        // The MM owner can still revoke previously exposed binary data
        // while it shuts down a failed collector. This never starts IO.
        if !self.fault {
            self.refresh(backend, None)?;
        }
        if owner.slot != Slot::One
            || !self.current(owner)
            || backend.line(owner.slot).owner != owner
        {
            return Err(Error::Stale);
        }
        let removed: Vec<_> = self
            .messages
            .iter()
            .filter_map(|(id, m)| {
                (m.owner == owner && matches!(m.payload, Payload::Mms(_))).then_some(*id)
            })
            .collect();
        for id in &removed {
            backend.delete(owner, *id)?;
            if self.pending(*id) {
                self.pending.as_mut().ok_or(Error::Protocol)?.withdrawn = true;
            }
            let message = self.messages.remove(id).ok_or(Error::Stale)?;
            for file in message.files {
                self.active.get_mut(&file).ok_or(Error::Stale)?.kind = Kind::Held;
            }
        }
        Ok(Update {
            removed,
            ..Update::default()
        })
    }
}
