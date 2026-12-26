// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only cellular IMS registration, using the same public line identities
//! as GetMobileLines. A grant does not imply any particular service or RAT.
use super::{
    modem, signal, sim, Binding, HashMap, Manager, Message, ObjectPath, Result, Slot, EXT, ROOT,
};

// 0 unknown, 1 current worker without a published registration, 2 registered.
// Absence of a card is represented by absence of its row.
type Observation = [Option<(u64, Option<bool>)>; 2];
pub(super) type Rows = HashMap<ObjectPath, (ObjectPath, u32, u64, u32)>;

#[derive(Default)]
pub(super) struct Published(Observation);

impl Published {
    fn update(&mut self, next: Observation) -> Option<Message> {
        if self.0 == next {
            return None;
        }
        self.0 = next;
        Some(signal(ROOT, EXT, "ImsRegistrationChanged"))
    }
}

fn observe(
    mut binding: impl FnMut(Slot) -> Option<(Binding, u64)>,
    mut registered: impl FnMut(Binding) -> Option<bool>,
) -> Observation {
    Slot::ALL.map(|slot| {
        let (owner, epoch) = binding(slot)?;
        if owner.slot != slot || owner.generation == 0 || epoch == 0 {
            return None;
        }
        Some((epoch, registered(owner)))
    })
}

fn encode(lines: Observation) -> Rows {
    Slot::ALL
        .into_iter()
        .zip(lines)
        .filter_map(|(slot, item)| {
            let (epoch, value) = item?;
            let state = match value {
                None => 0,
                Some(false) => 1,
                Some(true) => 2,
            };
            Some((
                modem(slot),
                (sim(slot), u32::from(slot.number()), epoch, state),
            ))
        })
        .collect()
}

impl Manager<'_> {
    pub(super) fn current_registration(&self, owner: Binding) -> Option<bool> {
        if self.backend.line(owner.slot).owner != owner {
            return None;
        }
        #[cfg(all(test, feature = "service", not(feature = "guest")))]
        if let Some(lab) = &self.line_status.lab {
            return lab.ims[owner.slot as usize];
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        {
            self.live.registration(&self.work, owner)
        }
        #[cfg(not(feature = "service"))]
        {
            self.work.fixture_registration(owner)
        }
        #[cfg(all(feature = "service", feature = "guest"))]
        {
            None
        }
    }

    fn observe_registration(&self) -> Observation {
        observe(
            |slot| {
                let owner = self.authority_binding(slot)?;
                let epoch = self.authority.epoch(slot as usize, owner.generation)?;
                Some((owner, epoch))
            },
            |owner| self.current_registration(owner),
        )
    }

    pub(super) fn ims_registration(&self) -> Rows {
        encode(self.observe_registration())
    }

    pub(super) fn publish_registration(&mut self) -> Result<()> {
        let next = self.observe_registration();
        if let Some(message) = self.registration.update(next) {
            self.send(message)?;
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        self.publish_line_status()?;
        #[cfg(all(feature = "swu", not(feature = "guest")))]
        self.publish_wifi_calling()?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "ims_registration_tests.rs"]
mod tests;
