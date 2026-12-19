//! Opt-in datagram fixture. This module is absent in both service builds.
use super::*;
use a22x_telephony::backend::{CallState, Direction, State as Object};

impl Work {
    pub fn enable_voice_fixture(&mut self) -> Result<()> {
        if self.voice_fixture.is_some()
            || self.audio.is_some()
            || !self.io()?.private_datagram()
            || self.serial != 0
        {
            return Err(Error::Unsupported);
        }
        self.enable_multi()?;
        self.voice_fixture = Some(Default::default());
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
