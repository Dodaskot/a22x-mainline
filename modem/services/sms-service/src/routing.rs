//! D18 per-SIM dispatch. A preferred subscription selects a new legacy
//! draft only. It never moves an existing message or an outstanding write.
#[cfg(test)]
mod tests;

use super::{
    current, Backend, Binding, Direction, Error, Gate, Id, Message, Result, Routing, Service, Slot,
    SmsOptions, SmsState,
};

/// Decode one successfully read setting. An empty or malformed value is
/// present and selects SIM1. Only a failed read allows migration to voice.
pub fn sms_setting(value: &str) -> Slot {
    if value.trim() == "2" {
        Slot::Two
    } else {
        Slot::One
    }
}

/// Supply successful reads as Some(sms_setting(value)). Do not read the
/// older voice setting when a messaging setting has already been resolved.
pub fn preferred_sms_lane(sms: Option<Slot>, voice: impl FnOnce() -> Option<Slot>) -> Slot {
    sms.or_else(voice).unwrap_or(Slot::One)
}

impl Message {
    pub(super) fn visible_on(self, core: &Backend, slot: Slot) -> bool {
        let line = core.line(slot);
        self.targets.contains(slot)
            && current(core, self.owner)
            && line.owner.generation != 0
            && line.state.unlocked()
            && (slot != Slot::One || self.primary == Some(line.owner))
    }

    /// Ordered destinations for Added or Deleted. For a deletion keep the
    /// message captured before removal. A hidden secondary modem receives
    /// no signal, including when a legacy primary mirror remains visible.
    pub fn message_signal(
        self,
        core: &Backend,
        secondary_exported: bool,
    ) -> impl Iterator<Item = Binding> + '_ {
        Slot::ALL
            .into_iter()
            .filter(move |&slot| {
                (slot == Slot::One || secondary_exported) && self.visible_on(core, slot)
            })
            .map(|slot| core.line(slot).owner)
    }
}

impl Service {
    // A legacy Modem/0 draft can belong to SIM2. Keep the primary
    // generation that exposed it until the original object is retired.
    // Dropping only the alias would make it a new, directly usable SIM2
    // draft after the primary card was replaced.
    pub(super) fn source_current(&self, core: &Backend, id: Id) -> bool {
        self.aliases
            .get(&id)
            .is_none_or(|alias| current(core, *alias) && core.line(alias.slot).state.unlocked())
    }

    pub(super) fn create_message(
        &mut self,
        core: &mut Backend,
        modem: Binding,
        number: String,
        text: String,
        options: SmsOptions,
    ) -> Result<Message> {
        if modem.generation == 0 || !core.line(modem.slot).state.unlocked() {
            return Err(Error::WrongState);
        }
        let selected = if modem.slot == Slot::One && self.routing != Routing::Explicit {
            let [voice, sms, _] = core.preferences();
            preferred_sms_lane(sms, || voice)
        } else {
            modem.slot
        };
        let line = core.line(selected);
        // A legacy alias has no explicit witness for the other card.
        // Keep its registration gate. Explicit local drafts can be created
        // while their own confirmed card searches, just like MM Create.
        if selected != modem.slot && !line.state.registered() {
            return Err(Error::WrongState);
        }
        let id = core.draft_sms(line.owner, number, text, options)?;
        if self.routing == Routing::LegacySend && selected != modem.slot {
            self.aliases.retain(|key, _| core.object(*key).is_ok());
            self.aliases.insert(id, modem);
        }
        Ok(self.message(core, core.object(id)?))
    }

    /// Public D18 object and line checks, before shared transport admission.
    /// This read-only result never admits a request or advances a serial.
    pub fn check_send(&self, core: &Backend, owner: Binding, id: Id, gate: Gate) -> Result<()> {
        let object = core.object(id)?;
        if object.owner != owner || !current(core, owner) || !self.source_current(core, id) {
            return Err(Error::Stale);
        }
        let state = self.queue.state(core, id)?;
        if state == SmsState::Sending {
            return Err(Error::InProgress);
        }
        if object.direction != Direction::Outgoing
            || state != SmsState::Draft
            || !core.line(owner.slot).state.unlocked()
            || self.queue.uncertain(owner.slot)
            || !gate.open()
        {
            return Err(Error::WrongState);
        }
        Ok(())
    }
}
