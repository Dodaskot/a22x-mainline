//! Journalled call management. A public operation requires both the exact
//! local write receipt and the matching change to these same call objects.
use super::*;
use crate::transport::VoiceCut;
use a22x_ims_runtime as rt;
use a22x_telephony::backend::{CallState as Phase, State};
use calls::ims::{
    client::{LegState, MultiAction},
    EventKind, NoticeKind,
};
use voice::{Change, Manage};

#[cfg(test)]
#[path = "management_group_tests.rs"]
mod group_tests;

/// IMS admits one pending group command per worker. The original opening
/// reservation stays in the single-call journal until that group's MultiDone.
#[derive(Default)]
pub(super) struct GroupJournal {
    pending: [Option<(GroupCommand, Attempt)>; 2],
}

#[derive(Clone, Copy)]
pub(super) struct GroupCommand {
    token: calls::Token,
    epoch: u64,
    // The primary can be retired before the last surviving leg ends.
    objects: Option<(Id, Id)>,
    pub(super) kind: rt::Kind,
}

impl GroupJournal {
    pub(super) fn holds(&self, owner: Binding) -> bool {
        self.pending[owner.slot as usize].is_some_and(|(c, _)| c.token.binding == owner)
    }

    /// The marker of the open command of an ended worker.
    pub(super) fn take(&mut self, owner: Binding) -> Option<Attempt> {
        self.pending[owner.slot as usize]
            .take_if(|(c, _)| c.token.binding == owner)
            .map(|(_, marker)| marker)
    }

    #[cfg(not(feature = "guest"))]
    pub(super) fn idle(&self) -> bool {
        self.pending.iter().all(Option::is_none)
    }

    pub(super) fn record(&mut self, command: GroupCommand, marker: Attempt) -> Result<()> {
        let token = command.token;
        let slot = &mut self.pending[token.binding.slot as usize];
        if slot.is_some() || marker.owner != token.binding || !marker.matches_serial(token.serial) {
            return Err(Error::Stale);
        }
        *slot = Some((command, marker));
        Ok(())
    }

    /// An independent peer change may cross a local request. It can update
    /// the roster but cannot consume another leg's or another epoch's marker.
    fn receipt(&self, event: &ims_adapter::Event, target: Option<Id>) -> Result<Option<Attempt>> {
        use EventKind::{Leg, MultiDone, MultiReady, MultiRefused};
        use NoticeKind::{Publish, Voice};
        let n = &event.notice;
        if event.route != ims_adapter::Route::Voice || n.operation.is_some() {
            return Err(Error::Stale);
        }
        let Some((c, marker)) = self.pending[n.binding.slot as usize] else {
            return match (&n.kind, n.serial) {
                (Voice(Leg { .. } | MultiDone), None) => Ok(None),
                _ => Err(Error::Stale),
            };
        };
        if c.token.binding != n.binding || c.epoch != event.worker_epoch {
            return Err(Error::Stale);
        }
        let matched = match (&n.kind, c.token.operation, c.objects) {
            (
                Publish(MultiReady),
                calls::Operation::Automatic(calls::Automatic::EnableMulti),
                None,
            ) => target.is_none(),
            (Voice(MultiDone), _, Some((primary, _))) => target == Some(primary),
            (
                Voice(Leg { key, state, .. }),
                calls::Operation::Multi {
                    key: expected,
                    action,
                },
                Some((_, id)),
            ) => {
                *key == expected
                    && target == Some(id)
                    && match state {
                        LegState::Active => {
                            matches!(action, MultiAction::Accept | MultiAction::Replace)
                        }
                        LegState::Held => action == MultiAction::Hold,
                        LegState::Ended | LegState::Failed => true,
                        LegState::Waiting
                        | LegState::Dialing
                        | LegState::Alerting
                        | LegState::Joined => false,
                    }
            }
            // The worker names the new leg or refuses it. Either answers the
            // dial. A change of the other call only updates the roster.
            (
                Voice(Leg {
                    state: LegState::Dialing,
                    ..
                }),
                calls::Operation::Add { .. } | calls::Operation::Join { .. },
                Some((_, id)),
            )
            | (
                Voice(MultiRefused(_)),
                calls::Operation::Add { .. } | calls::Operation::Join { .. },
                Some((_, id)),
            ) => target == Some(id),
            (
                Voice(Leg { .. }),
                calls::Operation::Add { .. } | calls::Operation::Join { .. },
                Some(_),
            ) => false,
            (Voice(Leg { .. }), calls::Operation::DropAll, Some(_)) => false,
            _ => return Err(Error::Stale),
        };
        match n.serial {
            Some(s) if matched && s == c.token.serial => Ok(Some(marker)),
            None if !matched && matches!(n.kind, Voice(Leg { .. })) => Ok(None),
            _ => Err(Error::Stale),
        }
    }
}

// Only the boolean leaves MM. Revoke the old offer when a peer changes
// or a different worker registration takes over the same subscription.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct WaitingOffer {
    pub(crate) peer: Option<(Id, Phase)>,
    pub(crate) worker: Option<(u64, u64)>,
}

#[derive(Clone, Copy)]
struct Goal {
    after: [Option<(Id, Phase)>; 2],
    delete: Option<Id>,
    all: bool,
}

impl Goal {
    fn new(b: &Backend, owner: Binding, op: &Op, command: Manage) -> Result<Self> {
        use Phase::*;
        let mut after = [None; 2];
        let mut n = 0;
        for obj in b.objects() {
            let State::Call(phase, _) = obj.state else {
                continue;
            };
            if phase == Ended {
                continue;
            }
            if obj.owner != owner || n >= 2 {
                return Err(Error::WrongState);
            }
            let target = match command {
                Manage::HoldAndAccept => match phase {
                    Active => Held,
                    Held | Waiting => Active,
                    _ => return Err(Error::WrongState),
                },
                Manage::ReleaseAndAccept => match phase {
                    Active => Ended,
                    Held | Waiting => Active,
                    _ => return Err(Error::WrongState),
                },
                Manage::DropWaiting | Manage::Release(_) => match op {
                    Op::DeleteCall(id) | Op::Hangup(id) if *id == obj.id => Ended,
                    Op::HangupAll => Ended,
                    _ => continue,
                },
            };
            after[n] = Some((obj.id, target));
            n += 1;
        }
        let all = matches!(op, Op::HangupAll);
        if n == 0 || all && n != 2 {
            return Err(Error::WrongState);
        }
        Ok(Self {
            after,
            all,
            delete: if let Op::DeleteCall(id) = op {
                Some(*id)
            } else {
                None
            },
        })
    }

    fn satisfied(self, b: &Backend, owner: Binding) -> bool {
        b.line(owner.slot).owner == owner
            && self.after.into_iter().flatten().all(|(id, phase)| {
                b.object(id).is_ok_and(|o| {
                    o.owner == owner && matches!(o.state, State::Call(p, _) if p == phase)
                })
            })
            && (!self.all || !live(b, owner))
    }

    fn includes(self, id: Id) -> bool {
        self.after.into_iter().flatten().any(|(key, _)| key == id)
    }
}

fn live(b: &Backend, owner: Binding) -> bool {
    b.objects()
        .any(|o| o.owner == owner && matches!(o.state, State::Call(p, _) if p != Phase::Ended))
}

#[derive(Clone, Copy)]
pub(super) struct Switch {
    attempt: Attempt,
    serial: u64,
    confirmed: bool,
    replied: bool,
    envelope: bool,
    expires_ns: u64,
    floor: VoiceCut,
    goal: Goal,
}

impl Work {
    pub(super) fn ims_group_plan(&self, token: calls::Token) -> Result<Option<GroupCommand>> {
        let kind = match token.operation {
            calls::Operation::Automatic(calls::Automatic::EnableMulti) => rt::Kind::EnableMulti,
            calls::Operation::Multi { .. }
            | calls::Operation::Add { .. }
            | calls::Operation::Join { .. } => rt::Kind::Multi,
            calls::Operation::DropAll => rt::Kind::DropAll,
            _ => return Ok(None),
        };
        let owner = token.binding;
        if self.ims_voice.1.pending[owner.slot as usize].is_some() {
            return Err(Error::InProgress);
        }
        let epoch = self.ims.worker_epoch(owner).ok_or(Error::Stale)?;
        // The voice service checks its separate IMS multi permission here.
        // CS management alone never grants the worker permission to group.
        let objects = self.voice.group_command_target(token, epoch)?;
        Ok(Some(GroupCommand {
            token,
            epoch,
            objects,
            kind,
        }))
    }

    pub(super) fn ims_group_validate(
        &self,
        event: &ims_adapter::Event,
        target: Option<Id>,
    ) -> Result<()> {
        let owner = event.notice.binding;
        if self.ims.worker_epoch(owner) != Some(event.worker_epoch) {
            return Err(Error::Stale);
        }
        self.ims_voice.1.receipt(event, target).map(|_| ())
    }

    pub(super) fn ims_group_observed(
        &mut self,
        b: &Backend,
        event: &ims_adapter::Event,
        target: Option<Id>,
    ) -> Result<()> {
        let owner = event.notice.binding;
        if b.line(owner.slot).owner != owner
            || self.ims.worker_epoch(owner) != Some(event.worker_epoch)
        {
            return Err(Error::Stale);
        }
        let Some(marker) = self.ims_voice.1.receipt(event, target)? else {
            return Ok(());
        };
        if self.voice.uncertain().is_some() || self.ims.uncertain(owner.slot).is_some() {
            return Err(Error::InProgress);
        }
        let io = self.io()?;
        io.ready()?;
        io.settle(marker)?;
        self.ims_voice.1.pending[owner.slot as usize] = None;
        Ok(())
    }

    pub fn switch_deadline(&self) -> Option<u64> {
        self.switch.map(|s| s.expires_ns)
    }

    pub(super) fn switch_owner(&self) -> Option<Binding> {
        self.switch.map(|s| s.attempt.owner)
    }

    pub fn call_pending(&self, owner: Binding, id: Id) -> bool {
        self.switch_owner() == Some(owner) || self.voice.action_pending(id)
    }

    // The exported profile can support one bearer while the other is
    // disabled. Only the bearer with the current dialog may use its grant.
    pub(super) fn group_allowed(&self) -> bool {
        if self.voice.owns_ims() {
            self.voice.call_management(false)
        } else {
            self.cs_multi
        }
    }

    /// The public flag describes one direct Call.Accept. The caller must
    /// still pass the ordinary action and line checks at dispatch.
    pub(crate) fn waiting_offer(
        &self,
        b: &Backend,
        owner: Binding,
        id: Id,
    ) -> Option<WaitingOffer> {
        if !self.voice_ready
            || !self.group_allowed()
            || self.switch.is_some()
            || self.call.is_some()
            || self.audio.as_ref().is_some_and(|a| a.blocked(owner))
            || self.io.as_ref()?.ready().is_err()
            || self.ims.uncertain(owner.slot).is_some()
            || self.ims_voice.1.holds(owner)
        {
            return None;
        }
        let worker = if self.voice.owns_ims() {
            if !self.ims.readiness(owner).multi {
                return None;
            }
            Some((
                self.ims.worker_epoch(owner)?,
                self.ims.registration_epoch(owner)?,
            ))
        } else {
            None
        };
        let peer = self
            .voice
            .waiting_peer(
                b,
                owner,
                id,
                self.voice_gate(b, owner, None),
                worker.map(|(epoch, _)| epoch),
            )
            .ok()?;
        Some(WaitingOffer { peer, worker })
    }

    /// One more outgoing call can be created on this line now. Discovery only:
    /// CreateCall and Start check the same state again.
    pub fn add_available(&self, b: &Backend, owner: Binding) -> bool {
        self.voice_ready
            && self.voice.owns_ims()
            && self.switch.is_none()
            && self.call.is_none()
            && !self.ims_voice.1.holds(owner)
            && self.ims.uncertain(owner.slot).is_none()
            && self.ims.readiness(owner).multi
            && self.audio.as_ref().is_none_or(|a| !a.blocked(owner))
            && self.io.as_ref().is_some_and(|t| t.ready().is_ok())
            && self.voice.can_add_call(b, owner)
    }

    /// The held call can become one conversation with the current one: both
    /// are ready, and the operator is known to have a conference server.
    pub fn join_available(&self, b: &Backend, id: Id) -> bool {
        let Ok(owner) = b.object(id).map(|o| o.owner) else {
            return false;
        };
        self.conference_server(owner).is_some()
            && self.voice.owns_ims()
            && self.call.is_none()
            && !self.ims_voice.1.holds(owner)
            && self.ims.uncertain(owner.slot).is_none()
            && self.hold_available(b, id)
            && self.voice.can_join(b, id)
    }

    fn conference_server(&self, owner: Binding) -> Option<&str> {
        self.servers[owner.slot as usize]
            .as_ref()
            .filter(|(card, _)| *card == owner)
            .map(|(_, uri)| uri.as_str())
    }

    /// Keep the server of each card's operator. It goes away with the card.
    #[cfg(not(feature = "guest"))]
    pub(crate) fn set_conference_server(&mut self, slot: usize, server: Option<(Binding, &str)>) {
        let kept = &mut self.servers[slot];
        if kept.as_ref().map(|(owner, uri)| (*owner, uri.as_str())) != server {
            *kept = server.map(|(owner, uri)| (owner, uri.to_owned()));
        }
    }

    pub fn hold_available(&self, b: &Backend, id: Id) -> bool {
        self.group_allowed()
            && self.switch.is_none()
            && self.voice.cs().uncertain().is_none()
            && !self.voice.action_pending(id)
            // The voice service checks this visible leg and its generation.
            // A worker on the other line cannot supply group readiness.
            && self.hold_ready_now(b, id)
            && (!self.voice.owns_ims()
                || b.object(id).is_ok_and(|o| self.ims.readiness(o.owner).multi))
            && self.io.as_ref().is_some_and(|t| t.ready().is_ok())
    }

    // The last request's gate may predate a tone or a route change. A
    // property read must not overwrite that gate or issue an operation.
    fn hold_ready_now(&self, b: &Backend, id: Id) -> bool {
        #[cfg(not(feature = "service"))]
        if let Some(audio) = self.voice_fixture.as_ref() {
            return self
                .voice
                .can_change_hold(b, id, audio.local(), audio.busy());
        }
        self.voice.can_change_hold(
            b,
            id,
            self.audio.as_ref().is_some_and(|a| a.local()),
            self.audio.as_ref().is_some_and(|a| a.tone_on()),
        )
    }

    pub(super) fn expects_survivor(&self, owner: Binding, serial: u64, id: Id) -> bool {
        self.switch.is_some_and(|s| {
            s.attempt.owner == owner
                && s.serial == serial
                && s.confirmed
                && s.goal.all
                && s.goal.includes(id)
        })
    }

    pub(super) fn manage(
        &mut self,
        b: &mut Backend,
        change: Change,
        op: &Op,
        cut: VoiceCut,
        start: u64,
        envelope: bool,
    ) -> Result<()> {
        let owner = change.binding;
        let serial = change.serial;
        // prepare() has admitted this CS action and set switching. Apply
        // the roster while that guard is still true. A local reservation
        // or write refusal can clear it before the next publication, but
        // the queued digits must never resume on the old conversation.
        let (goal, attempt) = match self
            .audio_sync(b)
            .and_then(|()| Goal::new(b, owner, op, change.operation))
            .and_then(|goal| {
                Ok((
                    goal,
                    self.io()?.reserve_op(
                        owner,
                        serial,
                        0,
                        crate::transport::OpKind::VoiceManagement,
                    )?,
                ))
            }) {
            Ok(p) => p,
            Err(error) => {
                let u = self.voice.observe(
                    b,
                    owner,
                    boottime()?,
                    calls::Event::Cs(voice::Event::Management {
                        serial,
                        outcome: Outcome::Rejected,
                    }),
                )?;
                self.voice_update(u)?;
                return Err(error);
            }
        };
        let body = change.operation.body();
        self.switch = Some(Switch {
            attempt,
            serial,
            confirmed: false,
            replied: false,
            envelope,
            expires_ns: start.saturating_add(3_000_000_000),
            floor: cut,
            goal,
        });
        self.authority_changed = true;
        self.gate_at(b, owner, Some(cut));
        let result = (|| {
            let deadline = start.saturating_add(500_000_000);
            let now = boottime()?;
            if now >= deadline {
                return Err(Error::Timeout);
            }
            self.voice
                .check_cs(b, now, &voice::Intent::Manage(change))?;
            self.io()?
                .write(attempt, Output::Pair(&body, cut), deadline)
        })();
        match result {
            Ok(Delivery::Written) => Ok(()),
            Ok(Delivery::Unknown) => self.switch_receipt(b, Outcome::Unknown),
            Err(_) => self.switch_receipt(b, Outcome::Rejected),
        }
    }

    fn switch_receipt(&mut self, b: &mut Backend, outcome: Outcome) -> Result<()> {
        let s = self.switch.as_mut().ok_or(Error::Stale)?;
        let owner = s.attempt.owner;
        let mut update = self.voice.observe(
            b,
            owner,
            boottime()?,
            calls::Event::Cs(voice::Event::Management {
                serial: s.serial,
                outcome,
            }),
        )?;
        let reply = update.reply.take().ok_or(Error::Protocol)?;
        if reply.binding != owner || reply.serial != s.serial {
            return Err(Error::Stale);
        }
        match outcome {
            Outcome::Confirmed => {
                reply.result?;
                s.confirmed = true;
                // The private VoiceOperations v1 envelope acknowledges the
                // handoff. Its owner separately watches both pending flags.
                if s.envelope {
                    s.replied = true;
                    self.voice_reply(reply);
                }
            }
            Outcome::Rejected | Outcome::Unknown => {
                let attempt = s.attempt;
                self.switch = None;
                if outcome == Outcome::Rejected {
                    self.io()?.settle(attempt)?;
                } else {
                    self.io()?.unknown();
                }
                self.voice_reply(reply);
            }
        }
        self.voice_update(update)?;
        self.authority_changed = true;
        Ok(())
    }

    pub(super) fn accept_switch(
        &mut self,
        b: &mut Backend,
        event: &Event,
        outcome: Outcome,
    ) -> Result<bool> {
        let Some(s) = self.switch.filter(|s| {
            !s.confirmed && s.attempt.owner == event.owner && s.attempt.tag == event.tag
        }) else {
            return Ok(false);
        };
        if boottime()? >= s.expires_ns || !self.voice.switching() {
            self.fail_switch(Error::Timeout, true)?;
        } else {
            self.switch_receipt(b, outcome)?;
        }
        Ok(true)
    }

    pub(super) fn management_verdict(
        &mut self,
        b: &mut Backend,
        event: &Event,
        code: u16,
    ) -> Result<()> {
        let sec = event.sec.is_some();
        let Some(s) = self.switch.filter(|s| {
            s.attempt.owner == event.owner
                && event.sequence > if sec { s.floor.sec } else { s.floor.calls }
        }) else {
            return Ok(());
        };
        if boottime()? >= s.expires_ns {
            return self.fail_switch(Error::Timeout, true);
        }
        if !self.voice.switching() || !s.confirmed {
            // If one call changed first, a refusal observed in this same
            // batch must still win over publication of a completed pair.
            if code != 0x8000 {
                self.fail_switch(Error::Rejected, true)?;
            }
            return Ok(());
        }
        self.gate(b, event.owner);
        let evidence = if sec {
            voice::Event::SecVerdict {
                sequence: event.sequence.into(),
                code,
            }
        } else {
            voice::Event::Frame(voice::wire::Frame {
                sequence: u64::from(event.sequence),
                command: event.command,
                kind: event.kind,
                data: &event.data,
            })
        };
        let update = self
            .voice
            .observe(b, event.owner, boottime()?, calls::Event::Cs(evidence))?;
        self.voice_update(update)?;
        if code != 0x8000 {
            self.fail_switch(Error::Rejected, false)?;
        }
        Ok(())
    }

    fn complete_switch(&mut self, s: Switch, result: Result<()>) {
        if !s.replied
            && !self
                .completed
                .iter()
                .any(|r| r.serial == s.serial && r.owner == s.attempt.owner)
        {
            self.voice_reply(voice::Reply {
                binding: s.attempt.owner,
                serial: s.serial,
                result,
            });
        }
        self.authority_changed = true;
    }

    fn fail_switch(&mut self, error: Error, ambiguous: bool) -> Result<()> {
        if let Some(s) = self.switch.take() {
            if ambiguous {
                self.io()?.unknown();
            } else {
                self.io()?.settle(s.attempt)?;
            }
            self.complete_switch(s, Err(error));
        }
        self.survivor = None;
        Ok(())
    }

    pub(super) fn retire_switch(&mut self, owner: Binding) -> Result<()> {
        if self.switch.is_some_and(|s| s.attempt.owner == owner) {
            self.fail_switch(Error::WrongState, true)?;
        }
        if self.pair_lease.is_some_and(|a| a.owner == owner) {
            self.pair_lease = None;
            self.io()?.unknown();
        }
        Ok(())
    }

    pub(super) fn survivor_result(&mut self, ticket: Ticket, outcome: Outcome) -> Result<()> {
        if ticket.action() == Action::Hangup
            && self.switch.is_some_and(|s| {
                s.goal.all && s.attempt.owner == ticket.owner() && s.goal.includes(ticket.object())
            })
        {
            match outcome {
                Outcome::Rejected => self.fail_switch(Error::Rejected, true)?,
                Outcome::Unknown => self.fail_switch(Error::Timeout, true)?,
                Outcome::Confirmed => (),
            }
        }
        Ok(())
    }

    pub(super) fn finish_switch(&mut self, b: &mut Backend) -> Result<()> {
        if let Some(old) = self.pair_lease {
            if b.line(old.owner.slot).owner == old.owner && !live(b, old.owner) {
                self.io()?.settle(old)?;
                self.pair_lease = None;
            }
        }
        let Some(s) = self.switch else { return Ok(()) };
        let owner = s.attempt.owner;
        if boottime()? >= s.expires_ns || !self.voice.switching() && !s.confirmed {
            return self.fail_switch(Error::Timeout, true);
        }
        if let Some((serial, ticket, sequence)) = self.survivor.take() {
            if !self.expects_survivor(ticket.owner(), serial, ticket.object())
                || self.call.is_some()
            {
                return self.fail_switch(Error::Stale, true);
            }
            // Only a new solicited inventory for HangupAll may request this
            // distinct ticket. Never reissue the first release operation.
            // Reevaluate the full pair before issuing the surviving
            // leg's distinct release, including a physically held leg.
            self.audio_sync(b)?;
            let cut = match self.io()?.voice_cut(owner) {
                Ok(cut) if cut.calls == sequence => cut,
                _ => {
                    let update = self.voice.observe(
                        b,
                        owner,
                        boottime()?,
                        calls::Event::Cs(voice::Event::Receipt {
                            ticket,
                            outcome: Outcome::Rejected,
                        }),
                    )?;
                    self.voice_update(update)?;
                    return self.fail_switch(Error::Stale, true);
                }
            };
            return self.issue_call(b, ticket, serial, Some(cut));
        }
        if !s.confirmed
            || self.voice.switching()
            || self.call.is_some()
            || !s.goal.satisfied(b, owner)
        {
            return Ok(());
        }
        // A scan can yield after the per-turn event budget. Drain any
        // newer records from both sources before completing the operation.
        match self.io()?.voice_cut(owner) {
            Ok(_) => (),
            Err(Error::InProgress) => return Ok(()),
            Err(e) => return self.fail_switch(e, true),
        }
        if let Some(id) = s.goal.delete {
            if let Some((a, _)) = self
                .active
                .filter(|(a, key)| a.owner == owner && *key == id)
            {
                self.io()?.settle(a)?;
                self.active = None;
            }
            b.delete(owner, id)?;
        }
        self.switch = None;
        if live(b, owner) {
            if let Some(prior) = self.pair_lease.replace(s.attempt) {
                self.io()?.settle(prior)?;
            }
        } else {
            self.io()?.settle(s.attempt)?;
        }
        self.complete_switch(s, Ok(()));
        Ok(())
    }
}

#[cfg(test)]
#[path = "manage_gap_tests.rs"]
mod gap_tests;
