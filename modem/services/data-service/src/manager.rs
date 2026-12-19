use super::*;
use dbus::MessageType;

impl Service {
    pub(super) fn queue(&mut self, task: Task) {
        debug_assert!(self.flight.is_none());
        let mut deadline = self.now.saturating_add(net::READ_BUDGET_NS);
        if let Some(c) = self.call.as_ref().filter(|c| c.op == task.op) {
            deadline = deadline.min(c.deadline);
            if let Some(d) = self.preparation.deadline_ns() {
                deadline = deadline.min(d);
            }
        }
        self.flight = Some(Flight {
            op: task.op,
            deadline,
            stage: Stage::Queue(task),
        });
    }

    fn next(&mut self) -> Result<(), Error> {
        if self.flight.is_some() || self.uncertain().is_some() || self.current.is_none() {
            return Ok(());
        }
        if let Some(c) = &mut self.call {
            if matches!(c.setup, SetupPhase::Rechecked(_)) {
                return Ok(());
            }
            if let Some(work) = c.next.take() {
                let op = c.op;
                self.queue(Task { op, work });
                return Ok(());
            }
        }
        if self.wwan_pending() {
            return Ok(());
        }
        if self.call.is_none() && self.monitor.requested() {
            if let Some(binding) = self.cards.into_iter().flatten().next() {
                let serial = self.serial()?;
                self.monitor.started();
                self.queue(Task {
                    op: Operation { binding, serial },
                    work: Work::Wwan,
                });
                return Ok(());
            }
        }
        if let Some(binding) = self.old_peer.take() {
            if self.owner() == Some(peer(binding.slot)) && self.require(binding).is_ok() {
                let serial = self.serial()?;
                self.queue(Task {
                    op: Operation { binding, serial },
                    work: Work::OldPeer,
                });
                return Ok(());
            }
        }
        if self.choice_deadline().is_none_or(|due| self.now < due) {
            return Ok(());
        }
        let Some(binding) = self
            .selected()
            .and_then(|s| self.cards[s as usize])
            .or_else(|| self.cards.into_iter().flatten().next())
        else {
            return Ok(());
        };
        let serial = self.serial()?;
        if let Some(op) = self
            .settings
            .as_mut()
            .ok_or(Error::WrongState)?
            .poll(binding, serial, self.now, true)?
        {
            self.choice_delay = None;
            self.queue(Task {
                op,
                work: Work::Choice,
            });
        }
        Ok(())
    }

    fn start(
        &mut self,
        conn: &Connection,
        owner: &str,
        task: Task,
        deadline: u64,
    ) -> Result<(), Error> {
        let op = task.op;
        let slot = op.binding.slot;
        self.require(op.binding)?;
        let query = match task.work {
            Work::Wwan => nm::Query::Wwan,
            Work::Start | Work::CheckPeer => nm::Query::Peer(peer(slot)),
            Work::OldPeer => nm::Query::Peer(slot),
            Work::Prepare(_) => nm::Query::Preparing,
            Work::Recheck => nm::Query::Recheck(
                self.call
                    .as_ref()
                    .filter(|c| c.op == op)
                    .and_then(|c| c.pin.as_ref())
                    .ok_or(Error::Stale)?,
            ),
            Work::Choice => nm::Query::Choice,
            Work::Disconnect => nm::Query::Disconnect,
            Work::Reconnect => nm::Query::Reconnect(
                self.settings
                    .as_ref()
                    .and_then(|s| s.reconnect_target(slot))
                    .ok_or(Error::WrongState)?,
            ),
        };
        self.nm
            .snapshot(conn, owner, op, self.now, deadline, query)?;
        self.flight = Some(Flight {
            op,
            deadline,
            stage: Stage::Read(task),
        });
        Ok(())
    }

    /// Drive one queued read on the supplied connection. No blocking calls.
    pub fn step(
        &mut self,
        conn: &Connection,
        mm_owner: &str,
        now_ns: u64,
    ) -> Result<Update, Error> {
        self.clock(now_ns)?;
        let mut out = Update::default();
        if let Some(notice) = self.nm.poll(self.now) {
            self.notice(notice, &mut out)?;
        }
        if self.flight.is_some_and(|f| f.deadline <= self.now) {
            self.abort_flight(&mut out)?;
        }
        if self.call.as_ref().is_some_and(|c| self.now >= c.deadline) {
            self.cancel_call(&mut out)?;
        }
        if self.bearer.deadline_ns().is_some_and(|d| d <= self.now) {
            if let Some(b) = self
                .cards
                .into_iter()
                .flatten()
                .find(|b| self.sampled[b.slot as usize])
            {
                let update = self.bearer.observe(b, self.now, bearer::Event::Tick)?;
                self.absorb(update, &mut out)?;
            }
        }
        out.resample |= [self.network.deadline_ns(), self.primary.deadline_ns()]
            .into_iter()
            .flatten()
            .any(|d| d <= self.now);
        self.next()?;
        if let Some(Flight {
            stage: Stage::Queue(task),
            deadline,
            ..
        }) = self.flight
        {
            if let Err(error) = self.start(conn, mm_owner, task, deadline) {
                self.flight = None;
                self.failed(task, error, &mut out)?;
            }
        }
        Ok(out)
    }

    pub fn dispatch(
        &mut self,
        conn: &Connection,
        now_ns: u64,
        message: &Message,
    ) -> Result<Update, Error> {
        self.clock(now_ns)?;
        let mut out = Update::default();
        let previous = self.wwan_event();
        let was_present = self.nm.network_present();
        let notice = self.nm.dispatch(conn, now_ns, message);
        if let Some(notice) = notice {
            if matches!(
                notice,
                nm::Notice::OwnerChanged {
                    manager: nm::Manager::Network,
                    ..
                }
            ) {
                // Both a validated signal and an error from GetNameOwner
                // invalidate cached paths. Only the latter needs a pause.
                self.choice_delay = match message.msg_type() {
                    MessageType::Error => conn
                        .channel()
                        .unique_name()
                        .map(|bus| (bus.into(), now_ns.saturating_add(30 * SEC))),
                    _ => None,
                };
            }
            self.notice(notice, &mut out)?;
        } else if !was_present && self.nm.observing(conn) && nm::network_appeared(message) {
            // Only the first acquisition after absence wakes a probe.
            // Replaying it must not discard a newer pending WWAN value.
            self.choice_delay = None;
            self.monitor.rebind();
            out.resample = true;
        }
        if previous.is_some()
            && self.wwan_event().is_none()
            && out.owner_changed.is_none()
            && message.msg_type() == MessageType::Signal
        {
            // Explicit invalidation supplies no replacement value. Re-read
            // once on this connection, without reviving the old grant.
            self.monitor.rebind();
            out.forget_primary = true;
            out.resample = true;
        }
        Ok(out)
    }

    fn notice(&mut self, notice: nm::Notice, out: &mut Update) -> Result<(), Error> {
        let cancelled = match notice {
            nm::Notice::Complete(completion) => return self.result(completion, out),
            nm::Notice::OwnerChanged { manager, cancelled } => {
                out.owner_changed = Some(manager);
                self.monitor.lost();
                self.wwan = self.wwan.filter(|enabled| !enabled);
                // A release never undoes a previous disable. A replacement
                // (as opposed to a loss) can be inspected immediately.
                if self.nm.network_present() {
                    self.monitor.rebind();
                }
                cancelled
            }
            nm::Notice::SettingsChanged { cancelled } => {
                out.settings_changed = true;
                if let Some(settings) = &mut self.settings {
                    settings.changed(self.now);
                }
                cancelled
            }
            nm::Notice::WwanEnabled { enabled, cancelled } => {
                self.record_wwan(enabled, out);
                if enabled {
                    if let Some(result) = cancelled {
                        self.result(result, out)?;
                    }
                    out.resample = true;
                    return Ok(());
                }
                cancelled
            }
        };
        if let Some(result) = cancelled {
            self.result(result, out)?;
        }
        if let Some(Flight {
            stage: Stage::Offer(t) | Stage::Queue(t),
            ..
        }) = self.flight
        {
            self.flight = None;
            self.failed(t, Error::Stale, out)?;
        }
        if out.owner_changed.is_some() {
            if let Some(settings) = &mut self.settings {
                settings.owner_changed();
            }
            if self
                .flight
                .is_some_and(|f| matches!(f.stage, Stage::Store(_)))
            {
                self.flight = None;
            }
            self.preparation.owner_changed();
        }
        self.cancel_call(out)?;
        self.cancel_reconnect();
        self.old_peer = None;
        self.old_link = None;
        if self.current.is_some() && self.wwan == Some(false) {
            self.project(out)?;
        }
        out.resample = true;
        Ok(())
    }

    fn result(&mut self, result: nm::Completion, out: &mut Update) -> Result<(), Error> {
        let op = result.operation();
        let Some(f) = self.flight.filter(|f| f.op == op) else {
            return Ok(());
        };
        match (f.stage, result) {
            (Stage::Read(task), nm::Completion::Read(s)) => {
                self.flight = None;
                if let Err(error) = self.read(task, s, out) {
                    self.failed(task, error, out)?;
                }
            }
            (Stage::Read(task), nm::Completion::Failed { error, .. }) => {
                self.flight = None;
                self.failed(task, error, out)?;
            }
            (Stage::Apply(task), nm::Completion::Applied { outcome, .. }) => {
                self.flight = None;
                self.applied(task, outcome, out)?;
            }
            _ => return Err(Error::Stale),
        }
        Ok(())
    }

    fn read(
        &mut self,
        task: Task,
        nm_snapshot: nm::Snapshot,
        out: &mut Update,
    ) -> Result<(), Error> {
        let op = task.op;
        let slot = op.binding.slot;
        self.require(op.binding)?;
        let s = self.current.as_ref().ok_or(Error::WrongState)?;
        let line = s.lines[slot as usize].as_ref().ok_or(Error::Stale)?;
        match task.work {
            Work::Wwan => {
                let enabled = nm_snapshot.wwan_enabled()?;
                if self
                    .wwan_event()
                    .is_none_or(|event| event.enabled() != enabled)
                {
                    return Err(Error::Stale);
                }
                self.notice(
                    nm::Notice::WwanEnabled {
                        enabled,
                        cancelled: None,
                    },
                    out,
                )?;
            }
            Work::Start | Work::CheckPeer => {
                self.peer_read(task, nm_snapshot.peer_idle()?, nm_snapshot.owner(), out)?
            }
            Work::Prepare(check) => {
                let (id, pin) =
                    nm_snapshot.preparing(&mut self.preparation, self.now, line.modem.view())?;
                self.prepared(op, check, id, pin, out)?;
            }
            Work::Recheck => {
                let id = nm_snapshot.still_preparing(&mut self.preparation, self.now)?;
                self.rechecked(op, id, out)?;
            }
            Work::Choice => {
                let settings = self.settings.as_mut().ok_or(Error::WrongState)?;
                if let Some(store) =
                    nm_snapshot.complete_settings(settings, self.now, s.files.setting())?
                {
                    self.issue(
                        op,
                        Stage::Store(store.selected),
                        self.now.saturating_add(bearer::SETUP_NS),
                        Effect::Store(store),
                        out,
                    )?;
                }
            }
            Work::OldPeer => {
                if self.owner() == Some(peer(slot)) {
                    // A missing peer field blocks Connect but cannot prove
                    // that the previous SIM still owns a busy NM device.
                    self.old_link = Some(nm_snapshot.old_peer()?);
                    self.queue(Task {
                        op,
                        work: Work::Disconnect,
                    });
                }
            }
            Work::Reconnect | Work::Disconnect => {
                self.check_target(task)?;
                let intent = if task.work == Work::Disconnect {
                    let old = self.old_link.take().ok_or(Error::Stale)?;
                    nm_snapshot.disconnect_peer(old, line.modem.view(), self.now)?
                } else {
                    nm_snapshot.target(line.modem.view(), line.roaming())?
                };
                self.issue(
                    op,
                    Stage::Offer(task),
                    intent.deadline_ns(),
                    Effect::Nm(intent),
                    out,
                )?;
            }
        }
        Ok(())
    }
}

impl Service {
    fn check_target(&self, task: Task) -> Result<(), Error> {
        self.require(task.op.binding)?;
        let slot = task.op.binding.slot;
        let target = if task.work == Work::Disconnect {
            peer(slot)
        } else {
            slot
        };
        let b = self.cards[target as usize].ok_or(Error::WrongState)?;
        let snapshot = self.sample(b)?;
        if self.uncertain().is_some()
            || !snapshot.mobile_enabled
            || !snapshot.radio_on
            || !snapshot.visible
            || !snapshot.present
            || snapshot.owner != Some(target)
            // An old peer check can finish after the new modem has
            // succeeded. Disconnecting then would flush the shared link.
            || task.work == Work::Disconnect && self.bearer.connected(target)
            || task.work == Work::Reconnect
                && (self.bearer.connected(slot)
                    || self.call.is_some()
                    || snapshot.session.is_none())
        {
            return Err(Error::WrongState);
        }
        Ok(())
    }

    /// The owner may pass back the original one-shot intent only after MM
    /// admission and another check of its local generation and selection.
    pub fn apply(
        &mut self,
        conn: &Connection,
        mm_owner: &str,
        now_ns: u64,
        intent: nm::Intent,
    ) -> Result<Update, Error> {
        self.clock(now_ns)?;
        let op = intent.operation();
        let Some(Flight {
            stage: Stage::Offer(task),
            deadline,
            ..
        }) = self.flight.filter(|f| f.op == op)
        else {
            return Err(Error::Stale);
        };
        let result = self
            .check_target(task)
            .and_then(|_| self.nm.apply(conn, mm_owner, op, now_ns, deadline, intent));
        if let Err(error) = result {
            self.flight = None;
            self.applied(task, Outcome::Rejected, &mut Update::default())?;
            return Err(error);
        }
        self.flight = Some(Flight {
            op,
            deadline,
            stage: Stage::Apply(task),
        });
        Ok(Update::default())
    }

    /// Explicit local refusal before NM dispatch.
    pub fn decline(&mut self, op: Operation, now_ns: u64) -> Result<Update, Error> {
        self.clock(now_ns)?;
        let Some(Flight {
            stage: Stage::Offer(task),
            ..
        }) = self.flight.filter(|f| f.op == op)
        else {
            return Err(Error::Stale);
        };
        self.flight = None;
        let mut out = Update::default();
        self.applied(task, Outcome::Rejected, &mut out)?;
        Ok(out)
    }

    fn applied(&mut self, task: Task, outcome: Outcome, out: &mut Update) -> Result<(), Error> {
        if task.work == Work::Reconnect {
            self.observe_network(task.op, outcome, out)?;
        } else if task.work == Work::Disconnect
            && outcome == Outcome::Confirmed
            && self.check_target(task).is_ok()
        {
            self.schedule(peer(task.op.binding.slot), 3 * SEC)?;
        }
        if outcome == Outcome::Unknown {
            self.cancel_reconnect();
            self.cancel_call(out)?;
        }
        out.resample = true;
        Ok(())
    }

    fn failed(&mut self, task: Task, error: Error, out: &mut Update) -> Result<(), Error> {
        let op = task.op;
        match task.work {
            Work::Choice => {
                if let Some(settings) = &mut self.settings {
                    let _ = settings.complete(op, self.now, Err(error), net::Setting::Invalid);
                }
            }
            Work::Disconnect | Work::OldPeer => self.old_link = None,
            Work::Wwan => {}
            Work::Reconnect => self.observe_network(op, Outcome::Rejected, out)?,
            _ if self.call.as_ref().is_none_or(|c| c.op != op) => {}
            Work::Recheck => self.completed(op, Outcome::Confirmed, None, out)?,
            _ => self.cancel_call(out)?,
        }
        Ok(())
    }

    pub(super) fn revoke_target(&mut self, out: &mut Update) -> Result<(), Error> {
        // A completed switch may still be waiting behind another read.
        // Its old-device check is only valid for the original lane.
        self.old_peer = None;
        let Some(f) = self.flight else { return Ok(()) };
        let task = match f.stage {
            Stage::Read(t) | Stage::Apply(t) | Stage::Offer(t) | Stage::Queue(t) => t,
            _ => return Ok(()),
        };
        if !matches!(
            task.work,
            Work::Reconnect | Work::OldPeer | Work::Disconnect
        ) {
            return Ok(());
        }
        if matches!(f.stage, Stage::Read(_) | Stage::Apply(_)) {
            let result = self.nm.revoke_target(f.op)?;
            return self.result(result, out);
        }
        self.abort_flight(out)
    }

    pub(super) fn abort_flight(&mut self, out: &mut Update) -> Result<(), Error> {
        let Some(f) = self.flight else { return Ok(()) };
        let op = f.op;
        match f.stage {
            Stage::Read(_) | Stage::Apply(_) => {
                if let Some(result) = self.nm.reset() {
                    self.result(result, out)?;
                }
                self.monitor.lost();
                self.wwan = self.wwan.filter(|enabled| !enabled);
                if let Some(settings) = &mut self.settings {
                    settings.owner_changed();
                }
                self.preparation.owner_changed();
            }
            Stage::Queue(t) | Stage::Offer(t) => {
                self.flight = None;
                self.failed(t, Error::Timeout, out)?;
            }
            Stage::Setup(_) => {
                self.flight = None;
                self.cancel_call(out)?;
            }
            Stage::Store(_) => {
                self.flight = None;
                self.settings
                    .as_mut()
                    .ok_or(Error::WrongState)?
                    .stored(op, Outcome::Unknown)?;
                self.cancel_call(out)?;
                self.cancel_reconnect();
            }
            Stage::Switch => {
                self.flight = None;
                self.observe_network(op, Outcome::Unknown, out)?;
            }
        }
        Ok(())
    }

    /// Mandatory before changing the underlying connection.
    pub fn reset(&mut self, now_ns: u64) -> Result<Update, Error> {
        self.clock(now_ns)?;
        let mut out = Update::default();
        self.abort_flight(&mut out)?;
        self.cancel_call(&mut out)?;
        self.cancel_reconnect();
        let _ = self.nm.reset();
        self.choice_delay = None;
        self.monitor.rebind();
        if let Some(settings) = &mut self.settings {
            settings.owner_changed();
        }
        self.preparation.owner_changed();
        self.old_peer = None;
        self.old_link = None;
        self.wwan = self.wwan.filter(|enabled| !enabled);
        self.current = None;
        out.resample = true;
        Ok(out)
    }
}

#[cfg(test)]
#[test]
fn both_lane_changes_expire_the_old_peer_without_replaying_disconnect() {
    use crate::internet_tests::{begin, peer_checked, snapshot};
    let cards = [
        Binding {
            slot: Slot::One,
            generation: 3,
        },
        Binding {
            slot: Slot::Two,
            generation: 5,
        },
    ];
    for old in cards {
        let target = cards[peer(old.slot) as usize];
        let now = 9 * SEC;
        let switched = || {
            let mut s = Service::default().with_staged_links();
            for b in cards {
                let _ = s.bind(b).unwrap();
            }
            let _ = s.observe(old, SEC, snapshot(old, SEC)).unwrap();
            let cut = s.bearer.observe(old, SEC, bearer::Event::Switched).unwrap();
            s.absorb(cut, &mut Update::default()).unwrap();
            let _ = s
                .observe(target, now - 1, snapshot(target, now - 1))
                .unwrap();
            assert!(s.old_peer.is_none());
            let _ = s.observe(target, now, snapshot(target, now)).unwrap();
            assert_eq!(s.old_peer, Some(old));
            s
        };
        for (queued, cause) in [(false, 0), (true, 0), (false, 1), (true, 1), (true, 2)] {
            let mut s = switched();
            if queued {
                s.next().unwrap();
                assert!(s.pending().is_some_and(|op| op.binding == old));
            }
            let _ = s
                .observe(target, now + 1, snapshot(target, now + 1))
                .unwrap();
            assert_eq!(s.pending().is_some(), queued);
            assert_eq!(s.old_peer.is_some(), !queued);
            let mut drift = snapshot(target, now + 2);
            match cause {
                0 => drift.files.lane.as_mut().unwrap().switches += 1,
                1 => drift.files.status.stamps_ms[4] = Some(50),
                _ => drift.files.status.faults[1] = Some(1),
            }
            let out = s.observe(target, now + 2, drift).unwrap();
            assert!(out.effects.is_empty() && s.pending().is_none() && s.old_peer.is_none());
            let _ = s
                .observe(target, now + 3, snapshot(target, now + 3))
                .unwrap();
            assert!(s.pending().is_none() && s.old_peer.is_none());
        }
        // Even a previously valid cleanup cannot be authorized after the
        // target obtained its own bearer on the shared interface.
        let mut s = switched();
        let task = Task {
            op: Operation {
                binding: old,
                serial: INTERNAL | 1,
            },
            work: Work::Disconnect,
        };
        assert_eq!(s.check_target(task), Ok(()));
        let op = begin(&mut s, target, 1);
        peer_checked(&mut s, op);
        s.dispatch_setup(op, now).unwrap();
        let up = s
            .complete(op, now + 1, Outcome::Confirmed, snapshot(target, now + 1))
            .unwrap();
        assert!(up.replies[0].result.is_ok());
        assert_eq!(s.check_target(task), Err(Error::WrongState));
        assert_eq!(
            s.projection(target).unwrap().active_path(),
            Some(bearer::path(target.slot))
        );

        for outcome in [Outcome::Rejected, Outcome::Unknown, Outcome::Confirmed] {
            let mut s = switched();
            s.next().unwrap();
            let op = s.pending().unwrap();
            let task = Task {
                op,
                work: Work::Disconnect,
            };
            s.flight.as_mut().unwrap().stage = Stage::Apply(task);
            let mut out = Update::default();
            s.result(nm::Completion::Applied { op, outcome }, &mut out)
                .unwrap();
            let confirmed = outcome == Outcome::Confirmed;
            assert_eq!(s.reconnect, confirmed.then_some(target));
            assert_eq!(s.network.deadline_ns(), confirmed.then_some(now + 3 * SEC));
            s.notice(
                nm::Notice::OwnerChanged {
                    manager: nm::Manager::Network,
                    cancelled: None,
                },
                &mut out,
            )
            .unwrap();
            s.result(
                nm::Completion::Applied {
                    op,
                    outcome: Outcome::Confirmed,
                },
                &mut out,
            )
            .unwrap();
            assert!(out.effects.is_empty() && out.replies.is_empty());
            assert!(s.reconnect.is_none() && s.network.deadline_ns().is_none());
        }
    }
}

#[cfg(test)]
#[test]
fn owner_loss_before_or_after_nm_ack_cannot_publish_the_old_activation() {
    use crate::internet_tests::{held_link, snapshot};
    for ack in [false, true] {
        let (mut service, op) = held_link();
        if ack {
            service
                .rechecked(op, op.serial, &mut Update::default())
                .unwrap();
        }
        let mut out = Update::default();
        service
            .notice(
                nm::Notice::OwnerChanged {
                    manager: nm::Manager::Network,
                    cancelled: None,
                },
                &mut out,
            )
            .unwrap();
        assert_eq!(out.owner_changed, Some(nm::Manager::Network));
        assert_eq!(
            out.replies,
            [Reply {
                binding: op.binding,
                serial: op.serial,
                result: Err(Error::WrongState)
            }]
        );
        assert!(out.effects.is_empty() && service.retained().is_none());
        assert!(service.pending().is_none() && service.uncertain().is_none());
        assert_eq!(
            service.rechecked(op, op.serial, &mut Update::default()),
            Err(Error::Stale)
        );
        let now = service.now + 1;
        let next = service
            .observe(op.binding, now, snapshot(op.binding, now))
            .unwrap();
        assert!(next.effects.is_empty() && next.replies.is_empty());
        assert!(service
            .projection(op.binding)
            .unwrap()
            .active_path()
            .is_none());
    }
}
