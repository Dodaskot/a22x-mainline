//! A borrow of the current D18 publication. No queue, file or bus access.
use super::{Backend, Binding, Error, Id, Inbox, Kind, Message, Payload, Result};
use a22x_telephony::backend::{Direction, Object, SmsState, State};

/// The owner has accepted the complete assembly and published its backend
/// object. Opaque file IDs are in part order and have no authority on their
/// own. The owner must still authorize any client operation independently.
pub struct Published<'a> {
    pub object: &'a Object,
    pub timestamp: &'a str,
    pub files: &'a [u64],
    pub data: Option<&'a [u8]>,
    pub pending: bool,
}

impl Inbox {
    /// Read one line in publication order from the original MM backend.
    /// No history, draft, held MMS fragment or unfinished part is included.
    /// Fail the entire view if backend ownership changed between owner ticks.
    /// The borrow prevents a concurrent replacement or removal of any row.
    pub fn snapshot<'a>(
        &'a self,
        backend: &'a Backend,
        owner: Binding,
    ) -> Result<Vec<Published<'a>>> {
        self.healthy()?;
        let line = backend.line(owner.slot);
        if !self.current(owner) || line.owner != owner || !line.state.unlocked() {
            return Err(Error::Stale);
        }
        let mut visible = Vec::new();
        for (&id, message) in &self.messages {
            if message.owner.slot != owner.slot {
                continue;
            }
            visible.push(self.publication(backend, owner, id, message).map_err(|e| {
                if e == Error::NotFound {
                    Error::Stale
                } else {
                    e
                }
            })?);
        }
        Ok(visible)
    }

    /// The caller checks the current line before requesting a row, either
    /// via refresh (delete) or the read-only line check (snapshot).
    pub(super) fn publication<'a>(
        &'a self,
        backend: &'a Backend,
        owner: Binding,
        id: Id,
        message: &'a Message,
    ) -> Result<Published<'a>> {
        let object = backend.object(id)?;
        if message.owner != owner
            || object.owner != owner
            || object.direction != Direction::Incoming
            || object.state != State::Sms(SmsState::Received)
            || message.files.is_empty()
        {
            return Err(Error::Stale);
        }
        let (kind, names, data) = match &message.payload {
            Payload::Text(key) => (Kind::Sms, Some(self.core.files(owner, *key)?), None),
            Payload::Mms(body) => (Kind::Published(id), None, Some(body.as_slice())),
        };
        if names.is_some_and(|files| files.len() != message.files.len()) {
            return Err(Error::Protocol);
        }
        for (index, file) in message.files.iter().enumerate() {
            let active = self.active.get(file).ok_or(Error::Stale)?;
            if active.owner != owner
                || active.kind != kind
                || active.record.slot() != Some(owner.slot)
                || self.inventory.get(&active.record.name) != Some(file)
                || names.is_some_and(|files| files[index] != active.record.name)
            {
                return Err(Error::Stale);
            }
        }
        Ok(Published {
            object,
            timestamp: &message.timestamp,
            files: &message.files,
            data,
            pending: self.pending(id),
        })
    }
}
