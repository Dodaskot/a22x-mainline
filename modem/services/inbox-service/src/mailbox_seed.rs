// SPDX-License-Identifier: GPL-2.0-or-later
//! Optional in-process bootstrap of an unknown mailbox. No transport.
use crate::{Backend, Binding, CardRecord, Error, Inbox, Result};
use a22x_inbox_core::sim_mail::decode_card;
use std::sync::Arc;

/// One in-process operation. No Clone, serialisation or link between runs.
#[must_use]
pub struct MailboxSeed {
    owner: Binding,
    stamp: Arc<()>,
    started_ns: u64,
    deadline_ns: u64,
}

impl Inbox {
    fn seed_slot(&self, backend: &Backend, owner: Binding) -> Result<usize> {
        self.healthy()?;
        let line = backend.line(owner.slot);
        if !self.current(owner)
            || owner.generation == 0
            || line.owner != owner
            || !line.state.unlocked()
        {
            return Err(Error::Stale);
        }
        let slot = owner.slot as usize;
        if self.voicemail[slot].is_some() {
            return Err(Error::WrongState);
        }
        Ok(slot)
    }

    /// The caller owns the deadline, line selection and asynchronous read.
    /// Call again to supersede an earlier operation, without retaining its bytes.
    pub fn begin_mailbox_seed(
        &mut self,
        backend: &Backend,
        owner: Binding,
        now_ns: u64,
        deadline_ns: u64,
    ) -> Result<MailboxSeed> {
        let index = self.seed_slot(backend, owner)?;
        if now_ns < self.boottime_ns {
            return Err(Error::Stale);
        }
        if now_ns >= deadline_ns {
            return Err(Error::Timeout);
        }
        let stamp = Arc::new(());
        self.mailbox_read[index] = Some(Arc::clone(&stamp));
        Ok(MailboxSeed {
            owner,
            stamp,
            started_ns: now_ns,
            deadline_ns,
        })
    }

    /// Complete once using record one of the indicated line, before the
    /// caller's deadline. A newer durable SMS always has priority. The return
    /// value only says whether an unknown state became reportable.
    pub fn complete_mailbox_seed(
        &mut self,
        backend: &Backend,
        seed: MailboxSeed,
        observed: Binding,
        now_ns: u64,
        mwis: CardRecord<'_>,
        cphs: CardRecord<'_>,
    ) -> Result<bool> {
        let index = seed.owner.slot as usize;
        if !self.mailbox_read[index]
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &seed.stamp))
        {
            return Err(Error::Stale);
        }
        self.mailbox_read[index] = None;
        if observed != seed.owner || now_ns < seed.started_ns || now_ns < self.boottime_ns {
            return Err(Error::Stale);
        }
        if now_ns >= seed.deadline_ns {
            return Err(Error::Timeout);
        }
        self.seed_slot(backend, seed.owner)?;
        let Some(value) = decode_card(mwis, cphs)? else {
            return Ok(false);
        };
        self.voicemail[index] = Some((seed.owner, value));
        Ok(true)
    }
}
