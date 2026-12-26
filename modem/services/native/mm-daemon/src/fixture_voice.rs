//! Opt-in datagram fixture. This module is absent in both service builds.
use super::*;
use a22x_telephony::backend::{CallState, Direction, State as Object};

impl Work {
    /// `groups`: several calls of one SIM over IMS, as `ims-groups` allows.
    pub fn enable_voice_fixture(&mut self, groups: bool) -> Result<()> {
        if self.voice_fixture.is_some()
            || self.audio.is_some()
            || !self.io()?.private_datagram()
            || self.serial != 0
        {
            return Err(Error::Unsupported);
        }
        self.enable_multi()?;
        if groups {
            self.enable_ims_groups()?;
        }
        self.voice_fixture = Some(Default::default());
        Ok(())
    }

    /// One notice of a synthetic IMS worker, through the real dispatcher.
    pub(super) fn fixture_worker(&mut self, b: &mut Backend, event: Event) -> Result<()> {
        let text = std::str::from_utf8(&event.data).map_err(|_| Error::Protocol)?;
        if event.command == ims_adapter::fixture::SERVER {
            // What the settings of this card's operator would name.
            let server = (!text.is_empty()).then_some((event.owner, text));
            self.set_conference_server(event.owner.slot as usize, server);
            return Ok(());
        }
        let notice = self
            .ims
            .lab_notice(event.owner, event.command, event.tag, text)?;
        let target = self.ims_voice_target(&notice)?;
        self.ims_voice_event(b, &notice, target, true)
    }

    pub(crate) fn fixture_registration(&self, owner: Binding) -> Option<bool> {
        let line = self.ims.readiness(owner);
        line.worker.then_some(line.registered)
    }

    pub(crate) fn fixture_flush(&mut self) -> Result<()> {
        for write in self.ims.lab_writes() {
            self.io()?
                .fixture_send(write.owner, write.serial, write.code, &write.number)?;
        }
        Ok(())
    }

    pub(super) fn exact_calls(
        &self,
        b: &Backend,
        owner: Binding,
        active: Id,
        waiting: Option<Id>,
    ) -> Result<()> {
        if !self
            .voice_fixture
            .as_ref()
            .is_some_and(|driver| driver.local())
            || self.voice.active(b) != Some((owner, active))
            || b.line(owner.slot).owner != owner
            || !b.line(owner.slot).state.unlocked()
        {
            return Err(Error::WrongState);
        }
        if self.switch.is_some()
            || self.voice.switching()
            || self.voice.closing()
            || self.voice.uncertain().is_some()
            || self.voice.cs().uncertain().is_some()
            || self.call.is_some()
            || b.unresolved().is_some()
        {
            return Err(Error::InProgress);
        }
        let mut live = 0;
        for obj in b.objects() {
            let Object::Call(phase, _) = obj.state else {
                continue;
            };
            if phase == CallState::Ended {
                continue;
            }
            if obj.owner != owner || self.voice.action_pending(obj.id) {
                return Err(Error::InProgress);
            }
            if !(obj.id == active && phase == CallState::Active
                || Some(obj.id) == waiting
                    && phase == CallState::Waiting
                    && obj.direction == Direction::Incoming)
            {
                return Err(Error::WrongState);
            }
            live += 1;
        }
        if live != 1 + usize::from(waiting.is_some()) {
            return Err(Error::WrongState);
        }
        Ok(())
    }

    pub(super) fn fixture_tones(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        serial: u64,
        call: Id,
        tones: &str,
    ) -> Result<Admission> {
        if tones.is_empty()
            || tones.len() > a22x_audio_core::MAX_TONES
            || !tones.bytes().all(|c| b"0123456789*#ABCD".contains(&c))
        {
            return Err(Error::InvalidArgs);
        }
        self.exact_calls(b, owner, call, None)?;
        self.send_tones(b, owner, serial, call, tones, true)
    }
}
