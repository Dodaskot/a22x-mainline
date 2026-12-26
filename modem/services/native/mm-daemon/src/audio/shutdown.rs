//! Stop only the current lease. The caller must still own MM on every turn.
//! AudioIo owns the helper, TERM deadline, one possible escalation and reap.
use super::*;

pub(super) fn cleanup(command: Command) -> bool {
    matches!(
        command,
        Command::Control(None)
            | Command::Ringback(false)
            | Command::Stop { .. }
            | Command::Dtmf {
                signal: Signal::CsStop,
                ..
            }
    )
}

fn interrupt(state: &mut State, owner: Binding, stopping_empty: bool) -> Result<Update> {
    // An empty roster already scheduled both stops and file removals. Wait
    // for the original receipt instead of scheduling those removals again.
    if stopping_empty || state.quiescent() {
        return Ok(Update::default());
    }
    state.interrupt(owner)
}

#[cfg(all(feature = "service", not(feature = "guest")))]
fn local_ringback(
    state: &State,
    owner: Binding,
    calls: a22x_audio_core::Calls<'_>,
) -> Option<Session> {
    use a22x_audio_core::{Bearer, Phase};
    let [call] = calls.list else { return None };
    let voice = state.session(Helper::Voice)?;
    (owner.generation != 0
        && voice.start.binding() == owner
        && call.bearer == Bearer::Ims
        && call.phase == Phase::RingingOut
        && !call.closing
        && calls.volte_path == Some(call.id)
        && !calls.cs_action
        && !calls.cs_closing
        && calls.multi_pending.is_none()
        && !calls.multi_closing
        && !calls.multi_draining
        && state.local_audio_ready()
        && state.control().is_none()
        && !state.tone_on())
    .then_some(voice)
}

impl Controller {
    /// The last committed roster is bound to the focus and the exact child.
    /// No core interrupt here: that could schedule CP or control-file work.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn finish_aborted_ringback(
        &mut self,
        mut permitted: impl FnMut(Binding) -> bool,
    ) -> Option<bool> {
        let owner = self.owner()?;
        if !self.selected() || !self.local() || self.last.owner != Some(owner) {
            return None;
        }
        let voice = local_ringback(self.get()?, owner, self.last.calls())?;
        self.closing = true;
        Some(
            self.io
                .finish_local_ringback(voice, || permitted(owner))
                .is_ok(),
        )
    }

    pub(super) fn retire(&mut self, t: &mut Transport, owner: Binding) -> Result<()> {
        if self.retiring {
            return Ok(());
        }
        self.discovery.cancel();
        let stopping_empty = self.stopping && self.last.owner.is_none();
        let update = interrupt(self.current(owner)?, owner, stopping_empty)?;
        self.retiring = true;
        self.drain(t, owner, update)?;
        Ok(())
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn shutdown_step(&mut self, work: &mut crate::engine::Work) -> Result<bool> {
        self.closing = true;
        let Some(owner) = self.owner() else {
            return if self.idle() && self.io.owner().is_none() {
                Ok(true)
            } else {
                Err(Error::Aborted)
            };
        };
        if self.io.owner().is_some_and(|binding| binding != owner) {
            return Err(Error::Stale);
        }
        let t = work.io()?;
        t.ready()?;
        self.retire(t, owner)?;
        self.notices(t)?;
        self.release(t)?;
        if self.focus.is_none() {
            Ok(true)
        } else if self.stopping || self.io.pending_release().is_some() {
            Ok(false)
        } else {
            // A disputed effect cannot be reissued or clear the journal.
            Err(Error::Aborted)
        }
    }
}

/// One nonblocking step before relinquishing MM. Keep the controller and
/// its journal even on error. Never poll from Drop or after losing ownership.
#[cfg(all(feature = "service", not(feature = "guest")))]
pub(crate) fn shutdown(work: &mut crate::engine::Work) -> Result<bool> {
    let Some(mut controller) = work.audio.take() else {
        return Ok(true);
    };
    let result = controller.shutdown_step(work);
    work.audio = Some(controller);
    result
}

#[cfg(test)]
#[path = "shutdown_tests.rs"]
mod tests;
