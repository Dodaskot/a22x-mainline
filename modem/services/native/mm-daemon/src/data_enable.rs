// SPDX-License-Identifier: GPL-2.0-or-later
//! Direct D18 Modem.Enable(b). A borrowed invocation and its exclusive
//! journal claim live for this turn only. No pending method or NM call
//! is manufactured to withdraw an existing bearer.
use super::{
    clock, service, stale, Admission, Binding, Connection, Controller, Error, Lines, Operation,
    Result, Slot, Work,
};
use crate::{engine::radio_adapter as radio, transport::HomeClaim};
use a22x_radio_service::{Action, Authority, Observation, Tile};
use service::net::{PreparationStage, Retained};

fn waiting(
    enabled: bool,
    cards: [Option<Binding>; 2],
    pending: Option<Operation>,
    retained: Option<Retained>,
    now: u64,
) -> Result<Option<Operation>> {
    match (pending, retained) {
        (None, None) => Ok(None),
        (Some(op), Some(held))
            if !enabled
                && held.op == op
                && op.serial != 0
                && op.binding.slot == Slot::Two
                && cards[1] == Some(op.binding)
                && held.stage == PreparationStage::Waiting
                && now < held.expires_ns =>
        {
            Ok(Some(op))
        }
        _ => Err(Error::InProgress),
    }
}

struct Turn<'a, 'm> {
    event: radio::Enable<'m>,
    claim: HomeClaim,
    policy: &'a Admission,
    bus: &'a Connection,
    data: &'a mut Controller,
    work: &'a mut Work,
    lines: Lines,
    activation: Option<Operation>,
    forgotten: bool,
    withdrawn: bool,
    resample: bool,
    complete: bool,
}

impl Turn<'_, '_> {
    fn cancel(&mut self, op: Operation) -> Result<()> {
        let update = self.data.service.cancel_activation(op, clock()?.boot_ns)?;
        if !matches!(update.replies.as_slice(), [reply] if reply.binding == op.binding
            && reply.serial == op.serial && matches!(reply.result, Err(Error::WrongState)))
            || !update.effects.is_empty()
        {
            return Err(Error::Aborted);
        }
        self.data.receive(self.work, update)
    }

    fn refresh(&mut self) -> bool {
        self.data.refresh(self.work, self.lines).is_ok()
            && self
                .data
                .sample
                .is_some_and(|s| s.radio_on && s.mobile_enabled == self.event.enabled)
            && self.data.service.uncertain().is_none()
            && self.data.recovery.uncertain().is_none()
    }
}

impl<'m> Tile for Turn<'_, 'm> {
    type Event = radio::Enable<'m>;

    fn current(&self, owner: Binding, serial: u64) -> Option<Self::Event> {
        if self.event.cards[0] != Some(owner)
            || self.event.cards != self.data.bindings
            || (!self.complete
                && self.data.enable_waiting(self.event.enabled).ok()? != self.activation)
            || !self.policy.operational()
            || !self.bus.channel().is_connected()
            || self.policy.confirm_idle().is_err()
            || !self.work.confirms_enable(self.event, self.claim, serial)
        {
            return None;
        }
        Some(self.event)
    }

    fn enabled(event: &Self::Event) -> bool {
        event.enabled
    }

    fn forget_recovery(&mut self) {
        self.data.recovery.foreground();
        self.forgotten = true;
    }

    fn cancel_prepare(&mut self) {
        if let Some(op) = self.activation {
            if self.cancel(op).is_err() {
                return;
            }
        }
        self.withdrawn = self.data.service.retained().is_none();
    }

    fn disconnect(&mut self) {
        // One fresh mobile_enabled=false snapshot invokes watch_active for
        // both slots. Do not send an extra Simple.Disconnect or touch CP.
        self.withdrawn = self.withdrawn
            && self.refresh()
            && Slot::ALL
                .into_iter()
                .all(|slot| !self.data.service.bearer().connected(slot));
    }

    fn radio(&mut self) {
        // The MM owner consumes this request by re-observing Wake after
        // settlement. The data marker conveys no power permission.
        self.resample = self.forgotten && (self.event.enabled || self.withdrawn);
    }

    fn poll(&mut self) {
        self.complete = self.resample && (!self.event.enabled || self.refresh());
    }
}

impl Controller {
    pub(crate) fn enable_waiting(&self, enabled: bool) -> Result<Option<Operation>> {
        let pending = waiting(
            enabled,
            self.bindings,
            self.service.pending(),
            self.service.retained(),
            clock()?.boot_ns,
        )?;
        if !self.idle_except(pending)
            || self.service.wwan_pending()
            || self.service.reply_serial().is_some()
            || self.link.uncertain().is_some()
            || self.files.uncertain().is_some()
        {
            return Err(Error::InProgress);
        }
        Ok(pending)
    }

    pub(crate) fn apply_enable(
        &mut self,
        work: &mut Work,
        bus: &Connection,
        policy: &Admission,
        lines: Lines,
        radio: &mut radio::Controller,
        event: radio::Enable<'_>,
    ) -> Result<Option<radio::Update>> {
        let activation = self.enable_waiting(event.enabled)?;
        let owner = event.cards[0].ok_or(Error::WrongState)?;
        if event.cards != self.bindings
            || !work.completed.is_empty()
            || !policy.operational()
            || !bus.channel().is_connected()
            || !radio.data_only()
            || radio.blocked() != Some(false)
            || radio.uncertain().is_some()
            || radio.mode_uncertain().is_some()
        {
            return Err(Error::WrongState);
        }
        policy.confirm_idle().map_err(stale)?;
        let io = work.io()?;
        if io.owner_epoch() != event.epoch {
            return Err(Error::Stale);
        }
        io.journal_idle()?;
        for b in event.cards.into_iter().flatten() {
            io.confirm_line(b)?;
        }
        let now = clock()?;
        let before = self
            .files
            .snapshot(now.boot_ns, now.monotonic_ns)
            .map_err(stale)?;
        if !before.radio_on
            || self
                .sample
                .is_none_or(|s| !s.radio_on || s.mobile_enabled != before.mobile_enabled)
        {
            return Err(Error::Stale);
        }
        // Unchanged tile: no recovery invalidation, journal, callback or reply
        // to an unrelated activation.
        if before.mobile_enabled == event.enabled {
            return Ok(None);
        }

        let serial = work.next_serial()?;
        let claim = work.io()?.reserve_home(owner, serial)?;
        let auth = Authority {
            epoch: event.epoch,
            owns_name: true,
            authorized: true,
            journal_clear: true,
        };
        let obs = Observation {
            boot_ns: now.boot_ns,
            monotonic_ns: now.monotonic_ns,
            blocked: false,
            idle: true,
        };
        let mut turn = Turn {
            event,
            claim,
            policy,
            bus,
            data: self,
            work,
            lines,
            activation,
            forgotten: false,
            withdrawn: false,
            resample: false,
            complete: false,
        };
        let result = radio.direct_enable(auth, owner, serial, obs, &event, &mut turn);
        if radio.uncertain().is_some() {
            turn.work.io()?.unknown();
            return Err(Error::Aborted);
        }
        let mut update = match result {
            Err(error) => {
                // All failures after marker submission produce a fence above.
                turn.work.io()?.settle_home(claim)?;
                return Err(error);
            }
            Ok(update) => update,
        };
        if update.effects.action == Action::None {
            turn.work.io()?.settle_home(claim)?;
            if update.effects.resumed {
                turn.data.radio_boundary(turn.work)?;
            }
            return Err(Error::Stale);
        }
        if !turn.complete
            || !update.confirms_enable(owner, serial, event.enabled)
            || turn.current(owner, serial) != Some(event)
        {
            turn.work.io()?.unknown();
            return Err(Error::Aborted);
        }
        turn.work.io()?.settle_home(claim)?;
        // Manager::accept owns the only public method return.
        update.reply = None;
        Ok(Some(update))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_matching_unissued_secondary_activation_can_be_cancelled() {
        let one = Binding {
            slot: Slot::One,
            generation: 1,
        };
        let two = Binding {
            slot: Slot::Two,
            generation: 4,
        };
        let cards = [Some(one), Some(two)];
        let op = Operation {
            binding: two,
            serial: 7,
        };
        let held = Retained {
            op,
            expires_ns: 150,
            stage: PreparationStage::Waiting,
        };
        for enabled in [false, true] {
            assert_eq!(waiting(enabled, cards, None, None, 100), Ok(None));
            assert!(waiting(enabled, cards, Some(op), None, 100).is_err());
            assert!(waiting(enabled, cards, None, Some(held), 100).is_err());
        }
        assert_eq!(
            waiting(false, cards, Some(op), Some(held), 149),
            Ok(Some(op))
        );
        assert!(waiting(true, cards, Some(op), Some(held), 149).is_err());
        assert!(waiting(false, cards, Some(op), Some(held), 150).is_err());
        assert!(waiting(false, [Some(one), None], Some(op), Some(held), 100).is_err());
        for bad in [
            Operation { serial: 6, ..op },
            Operation { binding: one, ..op },
        ] {
            assert!(waiting(false, cards, Some(bad), Some(held), 100).is_err());
        }
        for stage in [
            PreparationStage::Initial,
            PreparationStage::Confirming,
            PreparationStage::Setup,
            PreparationStage::Rechecking,
        ] {
            assert!(waiting(
                false,
                cards,
                Some(op),
                Some(Retained { stage, ..held }),
                100
            )
            .is_err());
        }
    }
}
