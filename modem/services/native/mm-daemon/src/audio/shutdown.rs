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

impl Controller {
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
