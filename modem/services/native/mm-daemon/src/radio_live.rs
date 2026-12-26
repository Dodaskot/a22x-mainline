// SPDX-License-Identifier: GPL-2.0-or-later
//! The selected MM service owns one radio observer. D18 .12 uses the
//! regular history poll. There is no second listener, writer or power grant.
use super::{
    failure, invalid, modem, Connection, Manager, Message, MessageType, MethodErr, Result, Slot,
    Work, MODEM, SIMPLE,
};
use crate::{
    admission::Admission,
    data,
    engine::radio_adapter::{self as radio, secondary_follow::AutomaticSecond},
    profiles::Wake,
    source::{Lines, Radio, Source, Witness},
};
use a22x_profile_native::{CardKey, Status};
use a22x_radio_service::{
    events::Pending, Action, Authority, Binding, Callbacks, DataChange, Notification, Observation,
    PolicyError as Error, Power, Scope, Snapshot,
};
use a22x_telephony::backend::Backend;

type Checked<T> = std::result::Result<T, Error>;

/// Absence of marker admission disables this path for the bus lifetime.
/// It never redirects a write to the journal or a fixture directory.
pub(super) struct Owner {
    epoch: u32,
    run_ns: u64,
    wake: Wake,
    second: Option<AutomaticSecond>,
    scanned: bool,
    flight_held: Hold,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hold {
    Clear,
    Restricted,
    Off,
}

fn passive(epoch: u32) -> Authority {
    Authority {
        epoch,
        owns_name: true,
        authorized: true,
        journal_clear: false,
    }
}

fn lines(core: &Backend, source: Lines) -> Checked<[Option<Binding>; 2]> {
    let mut bindings = [None; 2];
    for slot in Slot::ALL {
        let line = core.line(slot);
        let current = source[slot as usize].is_some_and(|r| r.status.unlocked());
        if current != line.state.unlocked() {
            return Err(Error::Stale);
        }
        if current {
            bindings[slot as usize] = Some(line.owner);
        }
    }
    Ok(bindings)
}

/// A projected secondary line can outlive the primary. Keep its backend
/// binding distinct from the card witness in the current source poll.
fn secondary_current(
    owner: Binding,
    projected: Option<Binding>,
    line: Option<Radio>,
    card: Option<CardKey>,
    run_ns: u64,
) -> bool {
    let Some(Radio {
        owner: Witness::Secondary(generation),
        card: Status::Ready,
        status,
        unlock: 1,
        ..
    }) = line
    else {
        return false;
    };
    owner.slot == Slot::Two
        && !matches!(owner.generation, 0 | u64::MAX)
        && projected == Some(owner)
        && status.unlocked()
        && !matches!(generation.serial, 0 | u64::MAX)
        && !matches!(run_ns, 0 | u64::MAX)
        && generation.card.run_ns == run_ns
        && generation.card.epoch != 0
        && generation.card.epoch <= generation.card.card_event
        && generation.card.card_event < u64::MAX
        && card == Some(generation.card)
}

fn direct_request(m: &Message) -> Checked<bool> {
    if m.msg_type() != MessageType::MethodCall
        || m.get_no_reply()
        || m.interface().as_deref() != Some(MODEM)
        || m.member().as_deref() != Some("Enable")
        || m.path().is_none_or(|path| path != modem(Slot::One))
    {
        return Err(Error::Unsupported);
    }
    m.read1::<bool>().map_err(|_| Error::InvalidArgs)
}

fn held_activation(m: &Message) -> bool {
    m.msg_type() == MessageType::MethodCall
        && !m.get_no_reply()
        && m.interface().as_deref() == Some(SIMPLE)
        && m.member().as_deref() == Some("Connect")
        && m.path().is_some_and(|path| path == modem(Slot::Two))
}

/// A signal has no method reply. The data controller consumes its own
/// ordered recovery, cancellation, disconnect and resample callbacks.
fn observation(update: radio::Update, binding: Binding) -> Checked<Option<Snapshot>> {
    let e = update.effects;
    if update.reply.is_some()
        || update.reset_ussi
        || e.uncertain.is_some()
        || e.retire.iter().any(Option::is_some)
        || e.follow.is_some()
        || e.restore.is_some()
    {
        return Err(Error::Aborted);
    }
    if e.resumed || e.suspended || e.clear_registration || e.stop_receivers {
        return Ok(None);
    }
    let snapshot = e.snapshot.ok_or(Error::Stale)?;
    if e.disconnect_data || e.forget_data_recovery || e.cancel_data_prepare {
        return Err(Error::Aborted);
    }
    let expected = match e.action {
        Action::None => snapshot.change == DataChange::None,
        Action::DataChanged {
            scope: Scope::Line(owner),
            change,
            serial,
        } => {
            owner == binding
                && serial != 0
                && owner.slot == Slot::One
                && change != DataChange::None
                && change == snapshot.change
                && (change == DataChange::Disable) == snapshot.data_off
        }
        _ => false,
    };
    if !expected {
        return Err(Error::Aborted);
    }
    let visible = match update.visibility {
        radio::Visibility::Observed { data_off, radio } => {
            data_off == snapshot.data_off && radio == snapshot.radio
        }
        radio::Visibility::Secondary(owner) => {
            owner == binding && owner.slot == Slot::Two && e.action == Action::None
        }
        _ => false,
    };
    if !visible {
        return Err(Error::Stale);
    }
    Ok(Some(snapshot))
}

/// Start with the independently sampled switches. Restrict immediately,
/// even if a later marker or owner check fails.
struct FlightReadback {
    blocked: bool,
    awake: bool,
    interruption: Option<Checked<()>>,
}

impl FlightReadback {
    fn begin(authority: &mut super::authority::View, blocked: bool, awake: bool) -> Self {
        if blocked || !awake {
            authority.observe_blocked(Some(true));
        }
        authority.observe_sealed(blocked);
        Self {
            blocked,
            awake,
            interruption: None,
        }
    }

    /// A sleep gap and a restriction in one poll share one interruption.
    fn interrupt(
        &mut self,
        run: Option<u64>,
        notify: impl FnOnce(Option<u64>) -> Checked<()>,
    ) -> Checked<()> {
        *self.interruption.get_or_insert_with(|| notify(run))
    }

    /// D18 can report !awake during the IMS grace period. Cancel pending
    /// work then, but require a matching radio-off marker to record the run.
    fn restrict(
        &mut self,
        held: &mut Hold,
        run_ns: u64,
        current: Option<&Reading>,
        notify: impl FnOnce(Option<u64>) -> Checked<()>,
    ) -> Checked<()> {
        if self.awake || *held == Hold::Off {
            return Ok(());
        }
        let off = current.is_some_and(|r| r.sample.radio == Power::Off);
        if off || *held == Hold::Clear {
            *held = if off { Hold::Off } else { Hold::Restricted };
            self.interrupt(off.then_some(run_ns), notify)?;
        }
        Ok(())
    }

    fn finish(&self, radio_on: Option<bool>, current: Option<Snapshot>) -> Option<Reading> {
        let sample = current?;
        let on = sample.radio == Power::On;
        if sample.change != DataChange::None
            || sample.blocked != self.blocked
            || radio_on != Some(on)
            || (self.awake && !on)
            || (!self.awake && on && (!self.blocked || !sample.data_off))
        {
            return None;
        }
        Some(Reading {
            sample,
            awake: self.awake,
        })
    }
}

struct Reading {
    sample: Snapshot,
    awake: bool,
}

impl Reading {
    /// Only the last observation in the turn can end a flight hold.
    /// A data receipt never attests to a change in radio power.
    fn confirms(&self, expected: Snapshot) -> bool {
        self.sample.monotonic_ns >= expected.monotonic_ns
            && self.sample.data_off == expected.data_off
            && self.sample.radio == expected.radio
            && self.sample.blocked == expected.blocked
    }

    fn settle(self, authority: &mut super::authority::View, held: &mut Hold) {
        if self.awake {
            *held = Hold::Clear;
            if !self.sample.blocked {
                authority.observe_blocked(Some(false));
            }
        }
    }

    fn settle_secondary(
        self,
        owner: Binding,
        authority: &mut super::authority::View,
        held: &mut Hold,
        confirm: impl FnOnce(Binding) -> Checked<()>,
    ) -> Checked<()> {
        let slot = Slot::Two as usize;
        if owner.slot != Slot::Two || !authority.accepts(slot, owner.generation) {
            return Ok(());
        }
        if self.awake && !self.sample.blocked && authority.epoch(slot, owner.generation).is_none() {
            match confirm(owner) {
                Ok(()) => (),
                Err(Error::Stale | Error::WrongState) => return Ok(()),
                Err(error) => return Err(error),
            }
        }
        self.settle(authority, held);
        Ok(())
    }
}

fn confirm_enable(current: Option<Reading>, expected: Snapshot, enabled: bool) -> Checked<Reading> {
    current
        .filter(|r| {
            r.confirms(expected) && r.awake && !r.sample.blocked && r.sample.data_off != enabled
        })
        .ok_or(Error::Aborted)
}

impl Owner {
    fn new(policy: &Admission, epoch: u32, run_ns: u64) -> Self {
        let second = policy
            .profile
            .radio_markers()
            .ok()
            .and_then(|markers| radio::Controller::admitted_run(markers, epoch).ok())
            .and_then(|mut radio| {
                *radio.callbacks(passive(epoch)).ok()? = Callbacks::new(false);
                AutomaticSecond::new(radio, run_ns).ok()
            });
        Self {
            epoch,
            run_ns,
            wake: Wake::default(),
            second,
            scanned: false,
            flight_held: Hold::Clear,
        }
    }

    fn current(&self, epoch: u32, run: Option<u64>) -> bool {
        self.epoch == epoch && run == Some(self.run_ns)
    }

    fn scan(&mut self, work: &mut Work) -> Checked<()> {
        self.scanned = false;
        let Some(second) = &mut self.second else {
            return work.scan();
        };
        let callbacks = second.radio.callbacks(passive(self.epoch))?;
        // Polling mode always scans, independent of any pending method.
        // Work::scan retains the existing USSD timer and transport ordering.
        let pending = Pending::default();
        let mut result = None;
        let scanned = callbacks.scan(Notification::Tick(pending), |history| {
            let scan = work.scan();
            if scan.is_err() {
                history.radio_fault();
            }
            result = Some(scan);
            pending
        });
        result.ok_or(Error::Aborted)??;
        if !scanned || callbacks.faulted() || !callbacks.timer_armed() {
            return Err(Error::Aborted);
        }
        self.scanned = true;
        Ok(())
    }

    fn synchronize(&mut self, work: &mut Work, bindings: [Option<Binding>; 2]) -> Checked<bool> {
        let Some(second) = &mut self.second else {
            return Ok(false);
        };
        // Retirement of the matching live receivers and profile is already
        // ordered by Manager::update. Never repeat those withdrawals here.
        for slot in Slot::ALL {
            if let Some(old) = second
                .radio
                .binding(slot)
                .filter(|b| Some(*b) != bindings[slot as usize])
            {
                let retired = second.radio.interrupt(old)?;
                if retired.effects.retire[slot as usize] != Some(old)
                    || retired.effects.uncertain.is_some()
                    || retired.reply.is_some()
                {
                    return Err(Error::Aborted);
                }
            }
        }
        for binding in bindings.into_iter().flatten() {
            if second.radio.binding(binding.slot) != Some(binding) {
                // A card may disappear after Manager::update. This read
                // precedes the only possible mutation and owns no ticket.
                // Let the next normal MM observation retire the old line.
                match work.io()?.confirm_line(binding) {
                    Ok(()) => (),
                    Err(Error::Stale | Error::WrongState) => return Ok(false),
                    Err(error) => return Err(error),
                }
                second.radio.bind(passive(self.epoch), binding)?;
            }
        }
        Ok(true)
    }

    /// This profile has only a data grant. Consume a superseded timer by
    /// its own identity without synthesizing a permit from rfkill or WWAN.
    fn inhibit_follow(second: &mut AutomaticSecond) -> Checked<()> {
        if let Some(timer) = second.timer().cloned() {
            if !second.cancel(&timer) {
                return Err(Error::Stale);
            }
        }
        if !second.radio.data_only()
            || second.radio.uncertain().is_some()
            || second.radio.mode_uncertain().is_some()
        {
            return Err(Error::Aborted);
        }
        Ok(())
    }

    fn observe(
        &mut self,
        policy: &Admission,
        authority: &mut super::authority::View,
        work: &mut Work,
        data: &mut data::Controller,
        bindings: [Option<Binding>; 2],
        idle: bool,
    ) -> Checked<Option<Reading>> {
        let Some(second) = &mut self.second else {
            return Ok(None);
        };
        Self::inhibit_follow(second)?;
        let now = a22x_n084_io::clock()?;
        let Some((blocked, awake)) = self.wake.sample(&policy.profile.root, now.monotonic_ns)
        else {
            return Ok(None);
        };
        let mut flight = FlightReadback::begin(authority, blocked, awake);
        if bindings == [None, None] {
            return Ok(None);
        }
        let obs = Observation {
            boot_ns: now.boot_ns,
            monotonic_ns: now.monotonic_ns,
            blocked,
            idle,
        };
        let current = 'read: {
            for owner in bindings.into_iter().flatten() {
                let update = match second.radio.sample(passive(self.epoch), owner, obs) {
                    Ok(update) => update,
                    // Missing or changed evidence cannot authorize the event.
                    Err(Error::Protocol | Error::Stale | Error::WrongState) => break 'read None,
                    Err(error) => return Err(error),
                };
                let secondary = update.visibility == radio::Visibility::Secondary(owner);
                let Some(sample) = observation(update, owner)? else {
                    flight.interrupt(None, |run| data.radio_event(work, run))?;
                    break 'read None;
                };
                if data.radio_on() != Some(sample.radio == Power::On) {
                    break 'read None;
                }
                if bindings == [None, Some(owner)] && secondary {
                    break 'read flight.finish(data.radio_on(), Some(sample));
                }
            }
            flight.finish(data.radio_on(), second.radio.flight_sample(bindings, obs))
        };
        flight.restrict(
            &mut self.flight_held,
            self.run_ns,
            current.as_ref(),
            |run| data.radio_event(work, run),
        )?;
        Ok(current)
    }

    fn enable(
        &mut self,
        admission: (&Admission, &Connection),
        authority: &mut super::authority::View,
        work: &mut Work,
        data: &mut data::Controller,
        lines: Lines,
        event: radio::Enable<'_>,
    ) -> Checked<()> {
        let (policy, bus) = admission;
        // A sensitive method is preceded by a full source poll. Never
        // acquire a new binding here, even if a card has since reappeared.
        let second = self.second.as_ref().ok_or(Error::Unsupported)?;
        if Slot::ALL.map(|s| second.radio.binding(s)) != event.cards {
            return Err(Error::Stale);
        }
        let primary = event.cards[0].ok_or(Error::WrongState)?;
        let before = self
            .observe(policy, authority, work, data, event.cards, true)?
            .filter(|s| !s.sample.blocked && s.awake)
            .ok_or(Error::WrongState)?;
        let second = self.second.as_mut().ok_or(Error::WrongState)?;
        let (expected, current) = if let Some(update) =
            data.apply_enable(work, bus, policy, lines, &mut second.radio, event)?
        {
            let receipt = observation(update, primary)?.ok_or(Error::Aborted)?;
            if receipt.radio != Power::On || receipt.change == DataChange::None {
                return Err(Error::Aborted);
            }
            // Dispatch publishes the withdrawn bearer and any refused
            // activation before the method return. No power grant here.
            (
                receipt,
                self.observe(policy, authority, work, data, event.cards, false)?,
            )
        } else {
            (before.sample, Some(before))
        };
        confirm_enable(current, expected, event.enabled)?.settle(authority, &mut self.flight_held);
        Ok(())
    }

    fn retire(&mut self) -> Checked<()> {
        self.scanned = false;
        if let Some(second) = &mut self.second {
            let update = second.owner_lost();
            if update.effects.uncertain.is_some()
                || update.reply.is_some()
                || second.radio.mode_uncertain().is_some()
                || second.timer().is_some()
            {
                return Err(Error::Aborted);
            }
        }
        self.second = None;
        Ok(())
    }
}

impl Manager<'_> {
    /// Entered from poll, after name acquisition. The initial snapshots in
    /// Manager::update, before policy.claim, cannot grant even this binding.
    pub(super) fn radio_scan(&mut self, source: &Source) -> Result<()> {
        self.read_radio(source)?;
        if let Some(wire) = self.work.io().ok().and_then(|io| io.access_device()) {
            self.live.sec_scan(wire.cp_scan);
        }
        Ok(())
    }

    fn read_radio(&mut self, source: &Source) -> Result<()> {
        let Some(policy) = self.policy.filter(|p| p.operational()) else {
            return self.work.scan().map_err(|_| "event snapshot".into());
        };
        let epoch = Self::bus_epoch(self.connection)?.get();
        if !self.connection.channel().is_connected()
            || self.work.io().map_err(|_| "radio transport")?.owner_epoch() != epoch
        {
            return Err("radio owner".into());
        }
        if self.radio.is_none() {
            policy.current(self.connection)?;
            let run = source.epoch().ok_or("radio run")?;
            self.radio = Some(Owner::new(policy, epoch, run));
        }
        let owner = self.radio.as_mut().ok_or("radio observer")?;
        if !owner.current(epoch, source.epoch()) {
            owner.retire().map_err(|_| "radio withdrawal")?;
            return Err("radio epoch".into());
        }
        owner
            .scan(&mut self.work)
            .map_err(|_| "event snapshot".into())
    }

    /// The external idle predicate excludes the data controller's own
    /// in-flight state. apply_wwan checks that separately at commit.
    fn radio_idle(&self) -> bool {
        self.pending.is_empty() && self.radio_quiet()
    }

    fn radio_quiet(&self) -> bool {
        self.work.completed.is_empty()
            && !self.controls_busy()
            && self.work.profile_idle(&self.backend)
            && self.ims.idle(&self.work)
            && !self.ims.fault()
            && self.live.idle()
            && self
                .modes
                .as_ref()
                .is_none_or(crate::modes::Controller::idle)
            && self.work.cb.as_ref().is_none_or(|cb| !cb.busy())
            && self
                .work
                .incoming
                .as_ref()
                .is_none_or(|rx| !rx.needs_sample())
    }

    /// Direct MODEM.Enable(b) only, after dispatch validated its signature,
    /// peer and published object. The pending MM invocation, if any, must
    /// be the very same SIM2 activation retained by the data controller.
    pub(super) fn radio_enable(
        &mut self,
        m: &Message,
    ) -> std::result::Result<(Binding, super::Admission), MethodErr> {
        let enabled = direct_request(m).map_err(|e| failure(e.mm()))?;
        let request = m.get_serial().filter(|n| *n != 0).ok_or_else(invalid)?;
        let sender = m
            .sender()
            .filter(|s| s.starts_with(':'))
            .ok_or_else(|| failure("Unauthorized"))?;
        let policy = self
            .policy
            .filter(|p| p.operational())
            .ok_or_else(|| failure("Unauthorized"))?;
        if !self.connection.channel().is_connected()
            || !policy.permit_write(self.connection, None)
            || policy.verify_writer(self.connection).is_err()
            || !self.allowed(m, true)
        {
            return Err(failure("Unauthorized"));
        }
        let cards = lines(&self.backend, self.radios).map_err(|e| failure(e.mm()))?;
        let primary = cards[0].ok_or_else(|| failure("WrongState"))?;
        if cards != Slot::ALL.map(|s| self.projected_binding(s)) {
            return Err(failure("WrongState"));
        }
        if !self.radio_quiet() {
            return Err(failure("InProgress"));
        }
        let epoch = Self::bus_epoch(self.connection)
            .map_err(|_| failure("Aborted"))?
            .get();
        let owner = self
            .radio
            .as_mut()
            .filter(|o| o.epoch == epoch && !o.scanned)
            .ok_or_else(|| failure("WrongState"))?;
        let data = self.data.as_mut().ok_or_else(|| failure("Unsupported"))?;
        let waiting = data.enable_waiting(enabled).map_err(|e| failure(e.mm()))?;
        if self.pending.len() != usize::from(waiting.is_some())
            || waiting.is_some_and(|op| {
                !self
                    .pending
                    .get(&op.serial)
                    .and_then(|pending| pending.direct(op.binding))
                    .is_some_and(held_activation)
            })
        {
            return Err(failure("InProgress"));
        }
        let event = radio::Enable {
            sender: &sender,
            request,
            epoch,
            cards,
            enabled,
        };
        let result = owner.enable(
            (policy, self.connection),
            &mut self.authority,
            &mut self.work,
            data,
            self.radios,
            event,
        );
        result.map_err(|e| failure(e.mm()))?;
        Ok((primary, super::Admission::Done(crate::api::Response::Empty)))
    }

    /// Immediately after data.poll and before the IMS turn or publication.
    pub(super) fn radio_step(&mut self, source: &Source) -> Result<()> {
        let idle = self.radio_idle();
        let projected = self.projected_binding(Slot::Two);
        let (Some(owner), Some(policy), Some(data)) =
            (&mut self.radio, self.policy, &mut self.data)
        else {
            return Ok(());
        };
        if !std::mem::take(&mut owner.scanned) || !policy.operational() {
            return Ok(());
        }
        let epoch = Self::bus_epoch(self.connection)?.get();
        if !self.connection.channel().is_connected() || !owner.current(epoch, source.epoch()) {
            owner.retire().map_err(|_| "radio withdrawal")?;
            return Err("radio epoch".into());
        }
        let bindings = lines(&self.backend, self.radios).map_err(|_| "radio lines")?;
        if !owner
            .synchronize(&mut self.work, bindings)
            .map_err(|_| "radio binding")?
        {
            return Ok(());
        }
        let observed = match bindings {
            [None, Some(two)]
                if !secondary_current(
                    two,
                    projected,
                    self.radios[1],
                    source
                        .profile_sample
                        .filter(|s| s.sample().status() == Status::Ready)
                        .map(|s| s.key()),
                    owner.run_ns,
                ) =>
            {
                [None, None]
            }
            _ => bindings,
        };
        let current = owner
            .observe(
                policy,
                &mut self.authority,
                &mut self.work,
                data,
                observed,
                idle,
            )
            .map_err(|_| "radio observation")?;
        if let [None, Some(two)] = observed {
            // A passive restoration has no data tile or primary operation.
            if let Some(read) = current {
                read.settle_secondary(
                    two,
                    &mut self.authority,
                    &mut owner.flight_held,
                    |binding| self.work.io()?.confirm_line(binding),
                )
                .map_err(|_| "secondary radio witness")?;
            }
            return Ok(());
        }
        let (Some(second), Some(primary), Some(before)) = (&mut owner.second, bindings[0], current)
        else {
            return Ok(());
        };
        let (expected, current) = if let Some(update) = data
            .apply_wwan(
                &mut self.work,
                self.connection,
                policy,
                self.radios,
                &mut second.radio,
                Some(before.sample.blocked),
                idle,
            )
            .map_err(|_| "radio data marker")?
        {
            let Some(receipt) = observation(update, primary).map_err(|_| "radio result")? else {
                return data
                    .radio_boundary(&mut self.work)
                    .map_err(|_| "radio boundary".into());
            };
            // The marker transaction is over. Any mismatch defers
            // restoration to the normal poll without replaying the tile.
            let current = owner
                .observe(
                    policy,
                    &mut self.authority,
                    &mut self.work,
                    data,
                    bindings,
                    false,
                )
                .map_err(|_| "radio resample")?;
            (receipt, current)
        } else {
            (before.sample, Some(before))
        };
        if let Some(current) = current.filter(|r| r.confirms(expected)) {
            current.settle(&mut self.authority, &mut owner.flight_held);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_radio_service::{Due, Effects};

    const LINE: Binding = Binding {
        slot: Slot::One,
        generation: 1,
    };

    const SECOND: Binding = Binding {
        slot: Slot::Two,
        generation: 7,
    };

    #[test]
    fn secondary_only_requires_its_own_current_card_and_projection() {
        use a22x_profile_native::Generation;
        use a22x_telephony::subscription::LineState;
        let card = CardKey {
            run_ns: 31_000_000,
            epoch: 2,
            card_event: 4,
        };
        let line = Radio {
            owner: Witness::Secondary(Generation { card, serial: 3 }),
            card: Status::Ready,
            status: LineState::Searching,
            unlock: 1,
            registration: 4,
            access: 0,
            packet: 0,
            packet_code: None,
            packet_act: None,
            circuit: false,
            quality: (0, false),
            modem_state: None,
        };
        let matches = |owner, projected, line, key| {
            secondary_current(owner, projected, line, key, card.run_ns)
        };
        assert!(matches(SECOND, Some(SECOND), Some(line), Some(card)));
        for projected in [
            None,
            Some(LINE),
            Some(Binding {
                generation: 8,
                ..SECOND
            }),
        ] {
            assert!(!matches(SECOND, projected, Some(line), Some(card)));
        }
        for key in [
            None,
            Some(CardKey {
                card_event: 5,
                ..card
            }),
            Some(CardKey { epoch: 3, ..card }),
            Some(CardKey { run_ns: 1, ..card }),
        ] {
            assert!(!matches(SECOND, Some(SECOND), Some(line), key));
        }
        for changed in [
            None,
            Some(Radio {
                owner: Witness::Primary(4),
                ..line
            }),
            Some(Radio {
                card: Status::Pin,
                ..line
            }),
            Some(Radio {
                status: LineState::Absent,
                ..line
            }),
            Some(Radio { unlock: 2, ..line }),
        ] {
            assert!(!matches(SECOND, Some(SECOND), changed, Some(card)));
        }
    }

    #[test]
    fn secondary_only_can_resume_without_rebinding_primary_or_reusing_children() {
        let (io, root) = crate::transport::Transport::interface_fixture(SECOND);
        let mut controller =
            radio::Controller::open(std::fs::File::open(root).unwrap(), 9).unwrap();
        let auth = passive(9);
        controller.bind(auth, SECOND).unwrap();
        let mut obs = Observation {
            boot_ns: 9_000_000_000,
            monotonic_ns: 8_000_000_000,
            blocked: true,
            idle: true,
        };
        let mut view = super::super::authority::View::default();
        let owners = [0, SECOND.generation];
        view.refresh(owners).unwrap();
        let mut held = Hold::Off;
        let _ = FlightReadback::begin(&mut view, true, false);
        let first = controller.sample(auth, SECOND, obs).unwrap();
        assert_eq!(first.visibility, radio::Visibility::Secondary(SECOND));
        assert_eq!(observation(first, LINE), Err(Error::Stale));
        assert!(view.refresh(owners).unwrap());
        obs.boot_ns += a22x_radio_service::flight::SLEEP_NS;
        obs.blocked = false;
        let resume = controller.sample(auth, SECOND, obs).unwrap();
        assert_eq!(resume.visibility, radio::Visibility::Withdraw);
        assert_eq!(observation(resume, SECOND), Ok(None));
        for stale in [true, false] {
            obs.boot_ns += 1;
            obs.monotonic_ns += 1;
            let current = controller.sample(auth, SECOND, obs).unwrap();
            assert_eq!(current.visibility, radio::Visibility::Secondary(SECOND));
            let sample = observation(current, SECOND).unwrap();
            let reading = FlightReadback::begin(&mut view, false, true)
                .finish(Some(true), sample)
                .unwrap();
            reading
                .settle_secondary(SECOND, &mut view, &mut held, |owner| {
                    assert_eq!(owner, SECOND);
                    if stale {
                        Err(Error::Stale)
                    } else {
                        io.confirm_line(owner)
                    }
                })
                .unwrap();
            assert!(controller.blocked().is_none());
            assert!(controller
                .flight_sample([None, Some(SECOND)], obs)
                .is_none());
            assert!(controller.binding(Slot::One).is_none());
            if stale {
                assert!(!view.refresh(owners).unwrap());
                assert!(held == Hold::Off);
                assert_eq!(view.generations(), [0; 2]);
            }
        }
        assert!(held == Hold::Clear);
        assert!(view.update(owners, Some(true), || 12).unwrap());
        assert_eq!(view.generations(), [0, 8]);
        assert_eq!(view.child(1, SECOND.generation, 12), None);
        assert_eq!(view.child(1, SECOND.generation, 13), Some(8));
    }

    #[test]
    fn enable_is_a_direct_primary_method_and_power_remains_unsupported() {
        use crate::bus::{methods, validate_with, MM};
        for slot in Slot::ALL {
            let call = |member| Message::new_method_call(MM, modem(slot), MODEM, member).unwrap();
            for enabled in [false, true] {
                let m = call("Enable").append1(enabled);
                validate_with(&m, MODEM, "Enable", methods).unwrap();
                assert!(Manager::sensitive(&m) && Manager::mutating(&m));
                assert_eq!(
                    direct_request(&m),
                    if slot == Slot::One {
                        Ok(enabled)
                    } else {
                        Err(Error::Unsupported)
                    }
                );
            }
            for m in [
                call("Enable"),
                call("Enable").append1(1u32),
                call("Enable").append2(true, false),
            ] {
                assert!(validate_with(&m, MODEM, "Enable", methods).is_err());
            }
            let mut quiet = call("Enable").append1(false);
            quiet.set_no_reply(true);
            assert_eq!(direct_request(&quiet), Err(Error::Unsupported));
            for power in [0u32, 1, 2, 3, u32::MAX] {
                let m = call("SetPowerState").append1(power);
                validate_with(&m, MODEM, "SetPowerState", methods).unwrap();
                assert!(!Manager::mutating(&m));
                assert_eq!(direct_request(&m), Err(Error::Unsupported));
            }
            let held = Message::new_method_call(MM, modem(slot), SIMPLE, "Connect").unwrap();
            assert_eq!(held_activation(&held), slot == Slot::Two);
            assert_eq!(direct_request(&held), Err(Error::Unsupported));
        }
    }

    fn received(change: DataChange) -> radio::Update {
        let data_off = change == DataChange::Disable;
        radio::Update {
            effects: Effects {
                snapshot: Some(Snapshot {
                    radio: Power::On,
                    change,
                    data_off,
                    blocked: false,
                    monotonic_ns: 55,
                    idle: true,
                }),
                action: Action::DataChanged {
                    scope: LINE.into(),
                    serial: 1,
                    change,
                },
                ..Effects::default()
            },
            visibility: radio::Visibility::Observed {
                data_off,
                radio: Power::On,
            },
            reset_ussi: false,
            reply: None,
        }
    }

    #[test]
    fn r1_flight_and_resume_interrupt_once_and_sleep_alone_has_no_flight_verdict() {
        assert_eq!(AutomaticSecond::initial_profile(), Ok(true));
        let mut switches = a22x_radio_service::flight::WakeSwitches::default();
        let on = received(DataChange::None).effects.snapshot.unwrap();
        assert!(switches.observe(on));
        let off = Snapshot {
            monotonic_ns: on.monotonic_ns + 1,
            blocked: true,
            ..received(DataChange::Disable).effects.snapshot.unwrap()
        };
        let mut view = super::super::authority::View::default();
        let mut flight = FlightReadback::begin(&mut view, off.blocked, switches.observe(off));
        assert!(!flight.awake);
        let mut events = Vec::new();
        let mut notify = |run| {
            events.push(run);
            Ok(())
        };
        let run = 1_000_000;
        let mut held = Hold::Clear;
        flight.interrupt(None, &mut notify).unwrap();
        flight.restrict(&mut held, run, None, &mut notify).unwrap();
        assert!(held == Hold::Restricted);
        let mut resume = FlightReadback::begin(&mut view, false, true);
        resume.interrupt(None, &mut notify).unwrap();
        assert_eq!(events, [None, None]);

        let mut failed = FlightReadback::begin(&mut view, true, false);
        assert_eq!(
            failed.interrupt(Some(run), |_| Err(Error::Aborted)),
            Err(Error::Aborted)
        );
        assert_eq!(failed.interrupt(None, |_| panic!()), Err(Error::Aborted));
    }

    #[test]
    fn pending_data_off_cannot_report_a_flight_run_before_the_radio_marker() {
        let mut view = super::super::authority::View::default();
        let mut held = Hold::Clear;
        let mut events = Vec::new();
        let run = 1_000_000;
        let pending = Snapshot {
            blocked: true,
            data_off: true,
            ..received(DataChange::None).effects.snapshot.unwrap()
        };
        let off = Snapshot {
            radio: Power::Off,
            ..pending
        };
        for (marker, radio_on, valid) in [
            (pending, true, true),
            (
                Snapshot {
                    data_off: false,
                    ..pending
                },
                true,
                false,
            ),
            (off, true, false),
            (off, false, true),
            (off, false, true),
        ] {
            let mut flight = FlightReadback::begin(&mut view, true, false);
            let reading = flight.finish(Some(radio_on), Some(marker));
            assert_eq!(reading.is_some(), valid);
            flight
                .restrict(&mut held, run, reading.as_ref(), |event| {
                    events.push(event);
                    Ok(())
                })
                .unwrap();
            if radio_on {
                assert!(held == Hold::Restricted);
                assert_eq!(events, [None]);
            }
        }
        assert!(held == Hold::Off);
        assert_eq!(events, [None, Some(run)]);
    }

    #[test]
    fn both_grants_return_only_after_one_complete_unblocked_readback() {
        use a22x_radio_core::{Event, State};
        let mut view = super::super::authority::View::default();
        let peer = Binding {
            slot: Slot::Two,
            generation: 7,
        };
        let owners = [Some(LINE), Some(peer)];
        let generations = [LINE.generation, peer.generation];
        let mut state = State::default();
        let snapshot = received(DataChange::None).effects.snapshot.unwrap();
        view.refresh(generations).unwrap();
        assert_eq!(view.generations(), generations);

        // A confirmed soft block is sufficient even if both reads fail.
        assert!(FlightReadback::begin(&mut view, true, false)
            .finish(None, None)
            .is_none());
        assert_eq!(view.generations(), [0; 2]);
        assert!(view.refresh(generations).unwrap());
        state.observe(LINE, 100, Event::Sample(snapshot)).unwrap();
        let incomplete = state.flight_sample(owners, 100);
        assert!(FlightReadback::begin(&mut view, false, true)
            .finish(Some(true), incomplete)
            .is_none());
        assert!(!view.refresh(generations).unwrap());
        assert_eq!(view.generations(), [0; 2]);

        state.observe(peer, 100, Event::Sample(snapshot)).unwrap();
        let both = state.flight_sample(owners, 100);
        for data in [None, Some(false)] {
            assert!(FlightReadback::begin(&mut view, false, true)
                .finish(data, both)
                .is_none());
            assert!(!view.refresh(generations).unwrap());
            assert_eq!(view.generations(), [0; 2]);
        }
        let current = FlightReadback::begin(&mut view, false, true)
            .finish(Some(true), both)
            .unwrap();
        let mut held = Hold::Off;
        assert_eq!(current.sample, snapshot);
        assert!(!view.refresh(generations).unwrap());
        current.settle(&mut view, &mut held);
        assert!(held == Hold::Clear);
        assert!(view.update(generations, Some(true), || 17).unwrap());
        assert_eq!(view.generations(), [2, 8]);
        for (i, owner) in generations.into_iter().enumerate() {
            assert_eq!(view.child(i, owner, 17), None);
            assert_eq!(view.child(i, owner, 18), Some(owner + 1));
        }
        assert!(!view.refresh(generations).unwrap());
    }

    #[test]
    fn enable_needs_readback_even_after_a_confirmed_data_receipt() {
        for enabled in [false, true] {
            let change = if enabled {
                DataChange::Enable
            } else {
                DataChange::Disable
            };
            let written = received(change).effects.snapshot.unwrap();
            let read = Snapshot {
                change: DataChange::None,
                ..written
            };
            let mut view = super::super::authority::View::default();
            let mut confirm = |sample| {
                let current =
                    FlightReadback::begin(&mut view, false, true).finish(Some(true), sample);
                confirm_enable(current, written, enabled).map(|_| ())
            };
            assert_eq!(confirm(Some(read)), Ok(()));
            for incomplete in [
                None,
                Some(written),
                Some(Snapshot {
                    blocked: true,
                    ..read
                }),
                Some(Snapshot {
                    radio: Power::Off,
                    ..read
                }),
                Some(Snapshot {
                    data_off: enabled,
                    ..read
                }),
            ] {
                assert_eq!(confirm(incomplete), Err(Error::Aborted));
            }
        }
    }

    #[test]
    fn tile_readback_after_flight_keeps_both_grants_held_until_the_final_sample() {
        for (change, enabled) in [(DataChange::Disable, false), (DataChange::Enable, true)] {
            let mut view = super::super::authority::View::default();
            let owners = [3, 5];
            view.refresh(owners).unwrap();
            let mut held = Hold::Off;
            FlightReadback::begin(&mut view, true, false);
            assert!(view.refresh(owners).unwrap());

            let receipt = observation(received(change), LINE).unwrap().unwrap();
            let after = Snapshot {
                change: DataChange::None,
                monotonic_ns: 56,
                ..receipt
            };
            let before = Snapshot {
                data_off: enabled,
                monotonic_ns: 54,
                ..after
            };
            // The first complete reading precedes a marker change.
            let pre = FlightReadback::begin(&mut view, false, true)
                .finish(Some(true), Some(before))
                .unwrap();
            assert!(pre.confirms(before));
            assert!(!view.refresh(owners).unwrap());
            for mixed in [
                None,
                Some(Snapshot {
                    data_off: enabled,
                    ..after
                }),
                Some(Snapshot {
                    monotonic_ns: 54,
                    ..after
                }),
                Some(Snapshot {
                    radio: Power::Off,
                    ..after
                }),
                Some(Snapshot {
                    blocked: true,
                    ..after
                }),
            ] {
                let on = mixed.is_none_or(|s| s.radio == Power::On);
                let blocked = mixed.is_some_and(|s| s.blocked);
                let current = FlightReadback::begin(&mut view, blocked, on).finish(Some(on), mixed);
                // WWAN and direct Enable use the same receipt check.
                assert!(!current.as_ref().is_some_and(|r| r.confirms(receipt)));
                assert!(matches!(
                    confirm_enable(current, receipt, enabled),
                    Err(Error::Aborted)
                ));
                assert!(held == Hold::Off && !view.refresh(owners).unwrap());
                assert_eq!(view.generations(), [0; 2]);
            }
            let current =
                FlightReadback::begin(&mut view, false, true).finish(Some(true), Some(after));
            confirm_enable(current, receipt, enabled)
                .unwrap()
                .settle(&mut view, &mut held);
            assert!(held == Hold::Clear && view.update(owners, Some(true), || 0).unwrap());
            assert_eq!(view.generations(), [4, 6]);
            assert!(!view.refresh(owners).unwrap());
        }
    }

    #[test]
    fn data_receipt_preserves_voice_and_never_replays_consumed_effects() {
        for change in [DataChange::Enable, DataChange::Disable] {
            let receipt = received(change);
            let expected = receipt.effects.snapshot;
            assert_eq!(observation(receipt, LINE), Ok(expected));
            let mut update = received(change);
            update.effects.disconnect_data = true;
            assert_eq!(observation(update, LINE), Err(Error::Aborted));
            let mut update = received(change);
            update.effects.snapshot.as_mut().unwrap().data_off ^= true;
            assert!(observation(update, LINE).is_err());
            let wrong = Binding {
                generation: 2,
                ..LINE
            };
            assert!(observation(received(change), wrong).is_err());
        }
    }

    #[test]
    fn no_power_from_a_data_receipt_or_a_stale_sample() {
        let mut update = received(DataChange::Disable);
        update.effects.follow = Some(Due { edge: 1, at_ns: 20 });
        assert_eq!(observation(update, LINE), Err(Error::Aborted));
        let mut update = received(DataChange::Enable);
        update.visibility = radio::Visibility::Withdraw;
        assert_eq!(observation(update, LINE), Err(Error::Stale));
        let mut update = received(DataChange::Enable);
        update.effects.action = Action::None;
        update.effects.resumed = true;
        assert_eq!(observation(update, LINE), Ok(None));
        let auth = passive(9);
        assert!(auth.owns_name && auth.authorized && !auth.journal_clear);
    }

    #[test]
    fn epoch_and_full_run_are_both_required() {
        let owner = Owner {
            epoch: 9,
            run_ns: 10_000_123,
            wake: Wake::default(),
            second: None,
            scanned: false,
            flight_held: Hold::Clear,
        };
        assert!(owner.current(9, Some(10_000_123)));
        assert!(!owner.current(9, Some(10_000_124)));
        assert!(!owner.current(10, Some(10_000_123)));
        assert!(!owner.current(9, None));
    }

    #[test]
    fn card_change_before_binding_stops_only_this_observation() {
        let (io, root) = crate::transport::Transport::interface_fixture(LINE);
        let mut work = Work::new(Some(io));
        let controller = radio::Controller::open(std::fs::File::open(root).unwrap(), 9).unwrap();
        let mut owner = Owner {
            epoch: 9,
            run_ns: 10_000_123,
            wake: Wake::default(),
            second: Some(AutomaticSecond::new(controller, 10_000_123).unwrap()),
            scanned: false,
            flight_held: Hold::Clear,
        };
        assert!(owner.synchronize(&mut work, [Some(LINE), None]).unwrap());
        let next = Binding {
            generation: 2,
            ..LINE
        };
        assert!(!owner.synchronize(&mut work, [Some(next), None]).unwrap());
        let radio = &owner.second.as_ref().unwrap().radio;
        assert!(radio.binding(Slot::One).is_none());
        assert!(radio.uncertain().is_none());
    }
}
