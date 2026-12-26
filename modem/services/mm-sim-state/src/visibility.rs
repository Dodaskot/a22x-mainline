// SPDX-License-Identifier: MIT
use super::*;

/// Presentation also accepts normalized labels from a previously parsed
/// record. The kernel reader must use primary_report instead.
pub fn primary_status(label: &str) -> Status {
    match label {
        "ABSENT" => Status::Absent,
        "LOCKED" => Status::Locked,
        _ => primary_report(label).unwrap_or(Status::Unknown),
    }
}

/// Exact tokens of the two-row card report. A PF failure gives no usable
/// card evidence. In particular it cannot prove an empty tray.
pub fn primary_report(label: &str) -> Option<Status> {
    Some(match label {
        "NO_REPORT" => Status::NoReport,
        "READY" => Status::Ready,
        "CARD_NOT_PRESENT" => Status::Absent,
        "CARD_ERROR" => Status::Error,
        "PIN_REQUIRED" => Status::Pin,
        "PUK_REQUIRED" => Status::Puk,
        "CARD_BLOCKED" => Status::Blocked,
        "SIM_LOCK_REQUIRED" | "LOCK_SC" | "LOCK_FD" | "LOCK_PN" | "LOCK_PU" | "LOCK_PP"
        | "LOCK_PC" => Status::Locked,
        "INSIDE_PF_ERROR" => Status::Unknown,
        _ => return None,
    })
}

fn available(status: Status) -> Option<bool> {
    match status {
        Status::Unknown | Status::NoReport => None,
        Status::Absent | Status::Error => Some(false),
        _ => Some(true),
    }
}

impl Input {
    fn check(&self) -> Result<()> {
        let r = self.radio;
        match self.witness {
            Witness::Primary(u32::MAX) => return Err(Error::Stale),
            Witness::Primary(0) if self.status != Status::NoReport => {
                return Err(Error::InvalidArgs)
            }
            Witness::Secondary(g)
                if g.serial == 0
                    || g.card.run_ns != self.run_ns
                    || g.card.epoch == 0
                    || g.card.card_event < g.card.epoch
                    || available(self.status) != Some(true) =>
            {
                return Err(Error::Stale)
            }
            _ => {}
        }
        let coherent = match self.status {
            Status::Ready => r.status.unlocked() && r.unlock == 1,
            Status::Puk => r.status == LineState::Puk && r.unlock != 1,
            Status::Pin | Status::Blocked | Status::Locked => {
                r.status == LineState::Pin && r.unlock != 1
            }
            _ => !r.status.visible(),
        };
        if !coherent
            || r.quality.0 > 100
            || !r.quality.1 && r.quality.0 != 0
            || !r.status.registered() && r.quality.1
            || r.packet > 2
            || !r.status.unlocked()
                && (self.ready != Readiness::default() || r.circuit || r.packet == 2)
        {
            return Err(Error::Protocol);
        }
        Ok(())
    }
}

/// Values for the outer publisher. Group them by interface. Link covers
/// Sim and the singleton SimSlots list together. Active precedes Link.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Active(bool),
    Identity(Identity),
    Link(bool),
    State(i32),
    UnlockRequired(u32),
    AccessTechnologies(u32),
    SignalQuality((u32, bool)),
    RegistrationState(u32),
    PacketServiceState(u32),
    Readiness(Readiness),
}

/// Cleanup requests addressed to the previous owner. The MM owner also
/// interrupts its child services before applying the replacement Line.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Withdrawal {
    pub forget_network: bool,
    pub withdraw_internet: bool,
    pub clear_initial: bool,
    pub clear_profile_and_alerts: bool,
    pub reset_centre_ussi_volte: bool,
    pub cb_after_boottime_ns: Option<u64>,
}

/// Identity of one offer to register a SIM object. A definitive refusal
/// may produce a new attempt on the *same* binding at a later observation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ExportTicket {
    owner: Binding,
    epoch: u32,
    run_ns: u64,
    witness: Witness,
    attempt: u64,
}
impl ExportTicket {
    pub fn owner(self) -> Binding {
        self.owner
    }
    pub fn attempt(self) -> u64 {
        self.attempt
    }
}

/// Independent read-back of the exact slot, supplied by the object owner.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Publication {
    Vacant(Slot),
    Published(Binding),
    Unknown,
}

#[derive(Default)]
pub(super) struct ExportState {
    attempts: u64,
    offered: Option<ExportTicket>,
    uncertain: Option<ExportTicket>,
}
impl ExportState {
    pub(super) fn retire(&mut self) {
        self.attempts = 0;
        self.offered = None;
        // An unconfirmed registration is still a hold on the slot.
    }
}

#[must_use]
pub struct Update {
    pub previous: Option<View>,
    pub new: Option<View>,
    /// Always retire the old generation first, including locked cards.
    pub need_withdraw: Option<Binding>,
    /// The new native line, including an explicit tombstone for interrupt.
    pub line: Option<Line>,
    pub changes: Vec<Change>,
    pub notify: bool,
    pub inserted: bool,
    /// External registration is a prerequisite for confirm_export.
    pub export_sim: Option<Binding>,
    /// Use the exact ticket for a checked publication or a retry.
    pub export_ticket: Option<ExportTicket>,
    /// Unregister after clients have seen the link removal.
    pub unexport_sim: Option<Binding>,
    pub cleanup: Withdrawal,
    /// Only a resolved SIM2 lookup for an explicitly held profile.
    pub publish_home: Option<(Binding, Home)>,
}

impl Update {
    pub(super) fn between(previous: Option<View>, new: Option<View>) -> Self {
        let mut changes = Vec::new();
        if let (Some(a), Some(b)) = (previous, new) {
            let link = a.sim_exposed != b.sim_exposed;
            if link {
                changes.push(Change::Active(b.sim_exposed));
            }
            if a.identity != b.identity {
                changes.push(Change::Identity(b.identity));
            }
            if link {
                changes.push(Change::Link(b.sim_exposed));
            }
            let (x, y) = (a.radio, b.radio);
            if x.state() != y.state() {
                changes.push(Change::State(y.state()));
            }
            if x.unlock != y.unlock {
                changes.push(Change::UnlockRequired(y.unlock));
            }
            if x.access != y.access {
                changes.push(Change::AccessTechnologies(y.access));
            }
            if x.quality != y.quality {
                changes.push(Change::SignalQuality(y.quality));
            }
            if x.registration != y.registration {
                changes.push(Change::RegistrationState(y.registration));
            }
            if x.packet != y.packet {
                changes.push(Change::PacketServiceState(y.packet));
            }
            if a.ready != b.ready {
                changes.push(Change::Readiness(b.ready));
            }
        }
        let need_withdraw = previous
            .map(|p| p.owner)
            .filter(|o| Some(*o) != new.map(|v| v.owner));
        let unexport_sim = previous
            .filter(|p| p.sim_exposed && !new.is_some_and(|n| n.sim_exposed))
            .map(|p| p.owner);
        Self {
            previous,
            new,
            need_withdraw,
            line: new.map(View::line),
            notify: !changes.is_empty() && new.is_some_and(|v| v.visible),
            changes,
            inserted: false,
            export_sim: None,
            export_ticket: None,
            unexport_sim,
            cleanup: Withdrawal::default(),
            publish_home: None,
        }
    }
}

/// Global modem lifecycle, separate from a single card change.
#[must_use]
pub struct Presence {
    pub transition: Option<bool>,
    pub updates: Vec<Update>,
    /// Apply at most once per MM lifetime, without saving it again.
    pub restore_modes: Option<u32>,
    /// On every negative observation, clear MMS, cached routes, both data
    /// bindings and the temporary alias, even if the modem was already down.
    pub clear_data: bool,
    /// Abort the outbox and call work, terminate live calls (reason 6),
    /// close multi and audio, and withdraw both authorities on the down edge.
    pub stop_services: bool,
}

/// Per-call facts in the owner's frozen list, in publication order.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CallAtWithdrawal {
    Ended,
    Active,
    Volte { hangup_pending: bool },
}

/// The caller retains object identities and registrations. Indices in the
/// ordered effects below refer only to this snapshot, never to a later list.
#[derive(Default)]
pub struct PresenceResources<'a> {
    pub sim_linked: bool,
    pub sim_registered: bool,
    pub modem_interfaces: usize,
    /// Existing registration handles, including the bearer, excluding SIM.
    pub registrations: usize,
    pub secondary_data: bool,
    pub outbox: bool,
    pub multi_active_or_draining: bool,
    pub authority: bool,
    pub calls: &'a [CallAtWithdrawal],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresenceEffect {
    ResetMms,
    ForgetNetwork,
    WithdrawInternet,
    WithdrawSecondary,
    ClearAlias,
    RestoreModes(u32),
    ExportSim,
    ExportBearer,
    ExportModem(usize),
    SetVisible(bool),
    InterfacesAdded,
    AbortOutbox,
    ClearCircuitState,
    DropMulti,
    FinishMulti,
    ClearVolte(usize),
    HangupVolte(usize),
    Terminate { index: usize, reason: u8 },
    RefreshAudio,
    WithdrawAuthority(Slot),
    InterfacesRemoved,
    UnexportSim,
    Unregister(usize),
}

impl Presence {
    /// Consume the transition once. The external owner verifies and executes
    /// each effect in order. Never announce a partially exported modem.
    /// Always return the line withdrawals, even when a port failed. In that
    /// case the owner must stop and reconcile any unconfirmed external work.
    #[must_use = "Always retire returned lines, including on port failure."]
    pub fn apply(
        self,
        resources: PresenceResources<'_>,
        mut port: impl FnMut(PresenceEffect) -> Result<()>,
    ) -> (Vec<Update>, Result<()>) {
        use PresenceEffect::*;
        let result = (|| {
            if self.clear_data {
                port(ResetMms)?;
                port(ForgetNetwork)?;
                port(WithdrawInternet)?;
                if resources.secondary_data {
                    port(WithdrawSecondary)?;
                }
                port(ClearAlias)?;
            }
            if self.transition == Some(true) {
                if let Some(mask) = self.restore_modes {
                    // A definite refusal of the optional saved choice is
                    // nonfatal. An ambiguous write always stops this batch.
                    match port(RestoreModes(mask)) {
                        Ok(()) | Err(Error::Rejected) => {}
                        Err(e) => return Err(e),
                    }
                }
                if resources.sim_linked && !resources.sim_registered {
                    port(ExportSim)?;
                }
                port(ExportBearer)?;
                for i in 0..resources.modem_interfaces {
                    port(ExportModem(i))?;
                }
                port(SetVisible(true))?;
                port(InterfacesAdded)?;
            } else if self.stop_services {
                if resources.outbox {
                    port(AbortOutbox)?;
                }
                port(ClearCircuitState)?;
                if resources.multi_active_or_draining {
                    port(DropMulti)?;
                    port(FinishMulti)?;
                }
                for (index, call) in resources.calls.iter().enumerate() {
                    match call {
                        CallAtWithdrawal::Ended => continue,
                        CallAtWithdrawal::Active => {}
                        CallAtWithdrawal::Volte { hangup_pending } => {
                            port(ClearVolte(index))?;
                            if !hangup_pending {
                                port(HangupVolte(index))?;
                            }
                        }
                    }
                    port(Terminate { index, reason: 6 })?;
                }
                port(RefreshAudio)?;
                port(SetVisible(false))?;
                if resources.authority {
                    for slot in Slot::ALL {
                        port(WithdrawAuthority(slot))?;
                    }
                }
                port(InterfacesRemoved)?;
                if resources.sim_registered {
                    port(UnexportSim)?;
                }
                for i in 0..resources.registrations {
                    port(Unregister(i))?;
                }
            }
            Ok(())
        })();
        (self.updates, result)
    }
}

impl State {
    pub fn set_present(&mut self, on: bool, saved_modes: Option<u32>) -> Result<Presence> {
        let edge = self.present != on;
        let mut result = Presence {
            transition: edge.then_some(on),
            updates: Vec::new(),
            restore_modes: None,
            clear_data: !on,
            stop_services: edge && !on,
        };
        if !edge {
            return Ok(result);
        }
        if on && !self.modes_done {
            self.modes_done = true;
            result.restore_modes = saved_modes.filter(|m| matches!(*m, 2 | 6 | 14));
        }
        if !on {
            // Validate both generation increments before retiring either.
            if self
                .lanes
                .iter()
                .any(|l| l.view.is_some() && l.generation == u64::MAX)
            {
                return Err(Error::TooMany);
            }
            for slot in Slot::ALL {
                if let Some(v) = self.line(slot) {
                    result.updates.push(self.interrupt(v.owner)?);
                }
            }
        }
        self.present = on;
        Ok(result)
    }

    /// The caller's MM owner epoch and driver run are immutable. Rebuild
    /// the owner on a changed epoch only after it has withdrawn both lines.
    pub fn observe(&mut self, owner_epoch: u32, now_ns: u64, input: Input) -> Result<Update> {
        self.observe_at(
            owner_epoch,
            Clocks {
                boottime_ns: now_ns,
                monotonic_ns: now_ns,
            },
            input,
        )
    }

    /// Use paired clocks when available. The CB cutoff is boot-relative,
    /// while the removed-data timer must not advance during suspend.
    pub fn observe_at(&mut self, owner_epoch: u32, now: Clocks, input: Input) -> Result<Update> {
        let now_ns = now.boottime_ns;
        if owner_epoch == 0
            || input.run_ns == 0
            || input.run_ns > now.monotonic_ns
            || now.monotonic_ns > now_ns
        {
            return Err(Error::InvalidArgs);
        }
        if !self.present {
            return Err(Error::WrongState);
        }
        let incarnation = (owner_epoch, input.run_ns);
        if self.incarnation.is_some_and(|i| i != incarnation) {
            return Err(Error::Stale);
        }
        input.check()?;
        let slot = input.witness.slot();
        let primary = slot == Slot::One;
        let i = slot as usize;
        let old = self.line(slot);
        let card = available(input.status);
        if primary && card.is_none() && old.is_none() {
            return Ok(Update::between(None, None));
        }
        if self.lanes[i].last.is_some_and(|(prev, status)| {
            !input.witness.follows(prev)
                || input.witness.same_card(prev) && status != input.status
                || !primary && old.is_none() && input.witness == prev
        }) {
            return Err(Error::Stale);
        }
        self.clock(now_ns)?;
        let fresh = old.is_none_or(|v| v.witness != input.witness);
        let generation = self.lanes[i]
            .generation
            .checked_add(u64::from(fresh))
            .ok_or(Error::TooMany)?;
        let owner = Binding { slot, generation };
        let inserted = primary && self.primary_missing && card == Some(true);
        // Keep the link for incomplete evidence, never resurrect or
        // authorize services from it. Explicit removal always clears it.
        let sim_exposed = card != Some(false) && old.is_some_and(|v| v.sim_exposed);
        let new = View {
            owner,
            run_ns: input.run_ns,
            witness: input.witness,
            status: input.status,
            radio: input.radio,
            ready: input.ready,
            visible: true,
            sim_exposed,
            identity: old
                .filter(|_| !fresh)
                .map(|p| p.identity)
                .unwrap_or_default(),
        };
        let mut result = Update::between(old, Some(new));
        self.incarnation = Some(incarnation);
        if fresh {
            self.retire(slot);
        }
        let export = &mut self.lanes[i].export;
        if !sim_exposed
            && card == Some(true)
            && export.offered.is_none()
            && export.uncertain.is_none()
        {
            export.attempts = export.attempts.checked_add(1).ok_or(Error::TooMany)?;
            let ticket = ExportTicket {
                owner,
                epoch: owner_epoch,
                run_ns: input.run_ns,
                witness: input.witness,
                attempt: export.attempts,
            };
            export.offered = Some(ticket);
            result.export_sim = Some(owner);
            result.export_ticket = Some(ticket);
        }
        self.lanes[i].generation = generation;
        self.lanes[i].view = Some(new);
        self.lanes[i].last = Some((input.witness, input.status));
        self.refresh_gates(new);
        result.inserted = inserted;
        if primary {
            let lost_ready = fresh && old.is_some_and(View::unlocked);
            if let Some(present) = card {
                self.primary_missing = !present;
                if !present && self.removed_ms.is_none() {
                    self.removed_ms = Some(now.monotonic_ns / 1_000_000);
                    result.cleanup.withdraw_internet = true;
                }
            }
            result.cleanup.forget_network = lost_ready || card == Some(false);
            result.cleanup.reset_centre_ussi_volte = lost_ready;
            result.cleanup.cb_after_boottime_ns = lost_ready.then_some(now_ns);
            result.cleanup.clear_initial = input.status != Status::Ready || lost_ready;
            result.cleanup.clear_profile_and_alerts = lost_ready || fresh && card == Some(false);
            if inserted {
                self.restart = Restart::Needed;
            }
        }
        Ok(result)
    }

    pub fn sync_primary_sim(
        &mut self,
        owner_epoch: u32,
        now_ns: u64,
        input: Input,
    ) -> Result<Update> {
        if input.witness.slot() != Slot::One {
            return Err(Error::InvalidArgs);
        }
        self.observe(owner_epoch, now_ns, input)
    }

    /// The backend and dispatcher must agree *before* committing a new
    /// registration. A rejected generation must not withdraw a valid path
    /// or consume its export ticket.
    pub fn observe_line_at(
        &mut self,
        owner_epoch: u32,
        now: Clocks,
        input: Input,
        expected: Line,
    ) -> Result<Update> {
        let slot = input.witness.slot();
        let lane = &self.lanes[slot as usize];
        let fresh = lane.view.is_none_or(|v| v.witness != input.witness);
        if expected.owner.slot != slot
            || expected.state != input.radio.status
            || lane.generation.checked_add(u64::from(fresh)) != Some(expected.owner.generation)
            || available(input.status) != Some(true)
        {
            return Err(Error::Stale);
        }
        self.observe_at(owner_epoch, now, input)
    }

    /// The owner of the lines gives a slot which has never had a card its
    /// first generation. The first card gets the next one.
    pub fn open_empty(&mut self, slot: Slot) -> Result<Binding> {
        let lane = &mut self.lanes[slot as usize];
        if lane.view.is_some() || lane.generation != 0 {
            return Err(Error::Stale);
        }
        lane.generation = 1;
        Ok(Binding {
            slot,
            generation: 1,
        })
    }

    /// A property refresh cannot install a different SIM.
    pub fn update(&mut self, owner: Binding, radio: Radio, ready: Readiness) -> Result<Update> {
        let v = self.current(owner)?;
        let input = Input {
            run_ns: v.run_ns,
            witness: v.witness,
            status: v.status,
            radio,
            ready,
        };
        input.check()?;
        let new = View { radio, ready, ..v };
        self.lanes[owner.slot as usize].view = Some(new);
        self.refresh_gates(new);
        Ok(Update::between(Some(v), Some(new)))
    }

    /// Compatibility for observers of an external publication. A negative
    /// boolean cannot establish that the call had no effect. Only the exact
    /// checked ticket may authorize or acknowledge a subsequent attempt.
    pub fn confirm_export(&mut self, owner: Binding, exported: bool) -> Result<Update> {
        let ticket = self.lanes[owner.slot as usize]
            .export
            .offered
            .filter(|t| t.owner == owner && t.attempt == 1)
            .ok_or(Error::Stale)?;
        let old = self.current(owner)?;
        let outcome = if exported {
            Outcome::Confirmed
        } else {
            Outcome::Unknown
        };
        Ok(self.record_export(old, ticket, outcome))
    }

    /// Check the published slot immediately before registration. A matching
    /// object needs only a local link. Only a definitely vacant slot may call
    /// register, once. Rejected means no effect, Unknown retains the hold.
    pub fn publish_sim(
        &mut self,
        ticket: ExportTicket,
        actual: Publication,
        register: impl FnOnce() -> Outcome,
    ) -> Result<Update> {
        let old = self.current(ticket.owner)?;
        let state = &mut self.lanes[ticket.owner.slot as usize].export;
        if state.offered != Some(ticket) || old.sim_exposed {
            return Err(Error::Stale);
        }
        let outcome = match actual {
            Publication::Published(owner) if owner == ticket.owner => Outcome::Confirmed,
            Publication::Vacant(slot) if slot == ticket.owner.slot => {
                // Leave the hold intact even if the callback unwinds.
                state.offered = None;
                state.uncertain = Some(ticket);
                register()
            }
            Publication::Unknown => return Err(Error::InProgress),
            _ => return Err(Error::Stale),
        };
        Ok(self.record_export(old, ticket, outcome))
    }

    fn record_export(&mut self, old: View, ticket: ExportTicket, outcome: Outcome) -> Update {
        let lane = &mut self.lanes[old.owner.slot as usize];
        lane.export.offered = None;
        lane.export.uncertain = (outcome == Outcome::Unknown).then_some(ticket);
        let new = View {
            sim_exposed: outcome == Outcome::Confirmed,
            ..old
        };
        lane.view = Some(new);
        Update::between(Some(old), Some(new))
    }

    pub fn uncertain_export(&self, slot: Slot) -> Option<ExportTicket> {
        self.lanes[slot as usize].export.uncertain
    }

    /// Reconcile an unknown result without performing any external action.
    /// A retired binding cannot publish into a later generation. A verified
    /// vacancy releases the slot only for a later validated observation.
    pub fn reconcile_export(
        &mut self,
        ticket: ExportTicket,
        actual: Publication,
    ) -> Result<Option<Update>> {
        let owner = ticket.owner;
        if self.uncertain_export(owner.slot) != Some(ticket) {
            return Err(Error::Stale);
        }
        match actual {
            Publication::Published(b) if b == owner => {
                let old = self.current(owner)?;
                Ok(Some(self.record_export(old, ticket, Outcome::Confirmed)))
            }
            Publication::Vacant(slot) if slot == owner.slot => {
                self.lanes[slot as usize].export.uncertain = None;
                Ok(None)
            }
            Publication::Unknown => Err(Error::InProgress),
            _ => Err(Error::Stale),
        }
    }

    pub fn removed_ms(&self) -> Option<u64> {
        self.removed_ms
    }

    /// Clear the data hold only after the external owner established a
    /// replacement binding, never because a timer happened to fire.
    pub fn data_bound(&mut self, owner: Binding) -> Result<()> {
        if owner.slot != Slot::One || !self.current(owner)?.unlocked() {
            return Err(Error::WrongState);
        }
        self.removed_ms = None;
        Ok(())
    }

    pub fn interrupt(&mut self, owner: Binding) -> Result<Update> {
        let old = self.current(owner)?;
        let i = owner.slot as usize;
        let generation = self.lanes[i]
            .generation
            .checked_add(1)
            .ok_or(Error::TooMany)?;
        self.retire(owner.slot);
        self.lanes[i].generation = generation;
        self.lanes[i].view = None;
        let mut result = Update::between(Some(old), None);
        result.line = Some(Line {
            owner: Binding {
                generation,
                ..owner
            },
            state: LineState::Absent,
        });
        if owner.slot == Slot::One {
            result.cleanup = Withdrawal {
                forget_network: true,
                withdraw_internet: true,
                clear_initial: true,
                clear_profile_and_alerts: true,
                reset_centre_ussi_volte: true,
                cb_after_boottime_ns: None,
            };
        }
        Ok(result)
    }
}
