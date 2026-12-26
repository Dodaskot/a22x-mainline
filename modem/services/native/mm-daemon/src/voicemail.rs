// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only voicemail indication for the same lines as GetMobileLines.
//! Cache just two fixed-size indications. No file or bus I/O on the read path.
use super::{
    modem, signal, sim, Binding, HashMap, Manager, Message, ObjectPath, Result, Slot, EXT, ROOT,
};
use a22x_inbox_service::Voicemail;

type Row = (ObjectPath, u32, u64, bool, bool, i32);
pub(super) type Statuses = HashMap<ObjectPath, Row>;
type Observed = [Option<(u64, Voicemail)>; 2];

#[derive(Default)]
pub(super) struct Published(Observed);

/// Unknown, waiting without a count, explicit clear and positive counts
/// are four distinct states. 255 has the protocol's saturated meaning.
fn encode(value: Option<Voicemail>) -> (bool, bool, i32) {
    match value {
        None => (false, false, -1),
        Some(Voicemail::Waiting) => (true, true, -1),
        Some(Voicemail::Count(n)) => (true, n != 0, i32::from(n)),
    }
}

fn statuses(
    mut binding: impl FnMut(Slot) -> Option<(Binding, u64)>,
    mut value: impl FnMut(Binding) -> Option<Voicemail>,
) -> Statuses {
    Slot::ALL
        .into_iter()
        .filter_map(|slot| {
            let (owner, epoch) = binding(slot)?;
            if owner.slot != slot || owner.generation == 0 || epoch == 0 {
                return None;
            }
            let (known, waiting, count) = encode(value(owner));
            Some((
                modem(slot),
                (
                    sim(slot),
                    u32::from(slot.number()),
                    epoch,
                    known,
                    waiting,
                    count,
                ),
            ))
        })
        .collect()
}

impl Published {
    /// A plain invalidation only. The client must read the new snapshot
    /// through the same desktop authorization gate as GetMobileLines.
    fn update(&mut self, next: Observed) -> Option<Message> {
        if self.0 == next {
            return None;
        }
        self.0 = next;
        Some(signal(ROOT, EXT, "VoicemailChanged"))
    }
}

impl Manager<'_> {
    fn voicemail_owner(&self, slot: Slot) -> Option<(Binding, u64)> {
        let owner = self.authority_binding(slot)?;
        let epoch = self.authority.epoch(slot as usize, owner.generation)?;
        Some((owner, epoch))
    }

    fn voicemail_value(&self, owner: Binding) -> Option<Voicemail> {
        let rx = self.work.incoming.as_ref()?;
        if rx.faulted() || self.backend.line(owner.slot).owner != owner {
            return None;
        }
        rx.inbox.voicemail(owner)
    }

    pub(super) fn voicemail_snapshot(&self) -> Statuses {
        statuses(
            |slot| self.voicemail_owner(slot),
            |owner| self.voicemail_value(owner),
        )
    }

    pub(super) fn publish_voicemail(&mut self) -> Result<()> {
        let next = if self.work.incoming.is_some() {
            Slot::ALL.map(|slot| {
                let (owner, epoch) = self.voicemail_owner(slot)?;
                Some((epoch, self.voicemail_value(owner)?))
            })
        } else {
            [None; 2]
        };
        if let Some(message) = self.voicemail.update(next) {
            self.send(message)?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "voicemail_tests.rs"]
mod tests;
