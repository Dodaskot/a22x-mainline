//! Enable only the data tile on the selected private MM fixture.
//! The dispatcher checks the caller, current MM owner and idle data lane.
//! The existing observer supplies the sole bound radio controller.
//! There is no power operation, worker, alternate writer or retry path.

use super::{radio, Adapters, Backend, Binding, Error, Observation, Result, Slot, Work};
use crate::{api::Response, engine::Admission};
use a22x_radio_service::{Action, DataChange, Power, Scope};

impl Adapters {
    /// Re-read both markers under the same lease. The observer itself has
    /// no mutation rights. A sleep boundary must return to the main loop.
    fn data_sample(&mut self, owner: Binding, idle: bool) -> Result<(Observation, bool)> {
        if self.radio.uncertain().is_some() || self.radio.blocked() != Some(false) {
            return Err(Error::WrongState);
        }
        let time = a22x_n084_io::clock()?;
        let obs = Observation {
            boot_ns: time.boot_ns,
            monotonic_ns: time.monotonic_ns,
            blocked: false,
            idle,
        };
        let update = self.radio.sample(self.observation(), owner, obs)?;
        let radio::Visibility::Observed {
            data_off,
            radio: Power::On,
        } = update.visibility
        else {
            return Err(Error::WrongState);
        };
        if update.effects.resumed || update.effects.clear_registration {
            return Err(Error::Aborted);
        }
        Self::passive(update)?;
        Ok((obs, data_off))
    }

    fn change_data(
        &mut self,
        owner: Binding,
        serial: u64,
        enabled: bool,
        idle: bool,
    ) -> Result<radio::Update> {
        let (obs, data_off) = self.data_sample(owner, idle)?;
        if data_off != enabled {
            // The marker changed while the engine was reserving the ticket.
            return Err(Error::Stale);
        }
        // Only this invocation has a fresh, reserved journal entry.
        let mut auth = self.observation();
        auth.journal_clear = true;
        self.radio
            .prepare(auth, owner, serial, obs, radio::Method::Enable(enabled))
    }
}

fn confirmed(update: &radio::Update, owner: Binding, serial: u64, enabled: bool) -> bool {
    let effect = &update.effects;
    let expected = if enabled {
        DataChange::Enable
    } else {
        DataChange::Disable
    };
    effect.action
        == (Action::DataChanged {
            scope: Scope::Line(owner),
            serial,
            change: expected,
        })
        && effect.uncertain.is_none()
        && !effect.resumed
        && effect.forget_data_recovery
        && effect.cancel_data_prepare != enabled
        && effect.disconnect_data != enabled
        && update.visibility
            == (radio::Visibility::Observed {
                data_off: !enabled,
                radio: Power::On,
            })
        && update.reply.as_ref().is_some_and(|reply| {
            reply.owner == owner
                && reply.serial == serial
                && matches!(reply.result, Ok(Response::Empty))
        })
}

impl Work {
    pub(crate) fn enable_data(
        &mut self,
        core: &Backend,
        owner: Binding,
        enabled: bool,
    ) -> Result<Admission> {
        if owner.slot != Slot::One || !self.adapter_fixture() {
            return Err(Error::Unsupported);
        }
        let line = core.line(owner.slot);
        if line.owner != owner || !line.state.unlocked() {
            return Err(Error::Stale);
        }
        let idle = self.profile_idle(core);
        if !idle {
            return Err(Error::InProgress);
        }
        self.io()?.ready()?;
        self.io()?.journal_idle()?;
        self.io()?.confirm_line(owner)?;
        let serial = self.next_serial()?;
        let lab = self.lab.as_mut().ok_or(Error::WrongState)?;
        let (_, data_off) = lab.data_sample(owner, idle)?;
        if data_off != enabled {
            return Ok(Admission::Done(Response::Empty));
        }

        let ticket =
            self.io()?
                .reserve_op(owner, serial, 0, crate::transport::OpKind::DataEnable)?;
        let result = self.io()?.confirm_line(owner).and_then(|()| {
            self.lab
                .as_mut()
                .ok_or(Error::WrongState)?
                .change_data(owner, serial, enabled, idle)
        });
        // Err is a definite pre-mutation refusal. A file operation that
        // started returns an Update, including for an uncertain outcome.
        match result {
            Err(error) => {
                self.io()?.settle(ticket)?;
                Err(error)
            }
            Ok(update) => {
                if !confirmed(&update, owner, serial, enabled)
                    || self.io()?.confirm_line(owner).is_err()
                {
                    self.io()?.unknown();
                    return Err(Error::Aborted);
                }
                self.io()?.settle(ticket)?;
                Ok(Admission::Done(Response::Empty))
            }
        }
    }
}
