use super::*;
use dbus::MessageType;

/// Elapsed time of a settings change before it reaches the modem owner.
/// Never record the names, values, object paths or contents of profiles.
pub(super) struct ChoiceTime {
    start: u64,
    edits: u16,
    known: u16,
    due: Option<u64>,
    queued: Option<u64>,
    first: &'static str,
    last: &'static str,
}

impl ChoiceTime {
    fn notice(state: &mut Option<Self>, now: u64, known: bool, due: Option<u64>) {
        if state
            .as_ref()
            .is_some_and(|t| now < t.start || now - t.start >= net::READ_BUDGET_NS)
        {
            *state = None;
        }
        let t = state.get_or_insert(Self {
            start: now,
            edits: 0,
            known: 0,
            due: None,
            queued: None,
            first: "unknown",
            last: "unknown",
        });
        t.edits = t.edits.saturating_add(1);
        t.known = t.known.saturating_add(u16::from(known));
        t.due = due;
    }

    /// The early walk may leave the original quiet deadline armed.
    /// Keep elapsed time only for that already scheduled follow-up.
    fn fallback(mut self, now: u64, due: Option<u64>) -> Option<Self> {
        let due = due?;
        let queued = self.queued.take()?;
        let until = self.start.checked_add(net::READ_BUDGET_NS)?;
        if self.edits < 2
            || queued < self.start
            || queued > now
            || due <= queued
            || due >= until
            || now >= until
        {
            return None;
        }
        self.due = Some(due);
        self.last = "fallback";
        Some(self)
    }

    fn report(&self, now: u64, slot: Slot) -> Option<String> {
        let queued = self.queued?;
        let wait = queued.checked_sub(self.start)?;
        let walk = now.checked_sub(queued)?;
        if wait > net::READ_BUDGET_NS || walk > net::READ_BUDGET_NS {
            return None;
        }
        let due = self
            .due
            .and_then(|t| t.checked_sub(self.start))
            .map_or(-1, |n| (n / 1_000_000) as i64);
        Some(format!(
            "data choice time SIM{} edits={} directed={} due_ms={} queue_ms={} walk_ms={} start={} final={}",
            slot.number(),
            self.edits,
            self.known,
            due,
            wait / 1_000_000,
            walk / 1_000_000,
            self.first,
            self.last,
        ))
    }
}

/// Passive diagnostics only. Neither the timestamps nor the transition
/// boundaries below can be used to admit or reschedule a request.
pub(super) struct TargetTime {
    op: Operation,
    pdn_ms: Option<[u64; 4]>,
    queued: u64,
    read: Option<u64>,
    offer: Option<u64>,
    apply: Option<u64>,
    end: Option<(u64, &'static str)>,
    discard: &'static str,
    primary_cut: Option<(&'static str, &'static str, &'static str)>,
}

impl TargetTime {
    // t_first is absolute MONOTONIC, the other four modem stamps are
    // relative to it. Never subtract them from the owner's BOOTTIME.
    fn pdn(slot: Slot, f: Files) -> Option<[u64; 4]> {
        if f.selected != Some(slot)
            || f.owner != Some(slot)
            || net::data_owner(f.lane, f.selected) != Some(slot)
            || f.lane?.fail != 0
            || f.status.faults != [Some(0); 4]
            || f.status.pdn != Some(5)
            || f.session?.family().is_none()
            || f.monotonic_ms > u64::from(u32::MAX)
        {
            return None;
        }
        let [Some(first), Some(def), Some(act), Some(cfg), Some(up)] = f.status.stamps_ms else {
            return None;
        };
        if first == 0 || def == 0 {
            return None;
        }
        Some([
            act.checked_sub(def)?,
            cfg.checked_sub(act)?,
            up.checked_sub(cfg)?,
            f.monotonic_ms.checked_sub(first.checked_add(up)?)?,
        ])
    }
}

impl Service {
    fn stamp(&mut self, task: Task, set: impl FnOnce(&mut TargetTime, u64)) {
        if let Some(t) = self
            .target_time
            .as_mut()
            .filter(|t| task.work == Work::Reconnect && t.op == task.op && t.end.is_none())
        {
            set(t, self.now);
        }
    }

    /// Take one anonymous result after the local journal is settled.
    /// NM acknowledging ActivateConnection does not prove a default route.
    pub fn take_reconnect_time(&mut self) -> Option<String> {
        let (end, result) = self.target_time.as_ref()?.end?;
        let t = self.target_time.take()?;
        let ms = |at: Option<u64>| {
            at.and_then(|n| n.checked_sub(t.queued))
                .map_or(-1, |n| (n / 1_000_000) as i64)
        };
        let detail = t.primary_cut.map_or_else(String::new, |(raw, ps, lte)| {
            format!(" raw1={raw} ps1={ps} lte1={lte}")
        });
        let [def_act, act_cfg, cfg_up, up_seen] = t.pdn_ms.map_or([-1; 4], |v| v.map(|d| d as i64));
        Some(format!(
            "data reconnect time SIM{} result={result}{}{detail} def_act_ms={def_act} act_cfg_ms={act_cfg} cfg_up_ms={cfg_up} up_seen_ms={up_seen} read_ms={} offer_ms={} apply_ms={} end_ms={}",
            t.op.binding.slot.number(), t.discard, ms(t.read), ms(t.offer), ms(t.apply), ms(Some(end))
        ))
    }
}

impl Service {
    pub(super) fn queue(&mut self, task: Task) {
        debug_assert!(self.flight.is_none());
        if task.work == Work::Choice {
            if let Some(t) = &mut self.choice_time {
                t.queued = Some(self.now);
            }
        }
        if task.work == Work::Reconnect {
            self.target_time = Some(TargetTime {
                op: task.op,
                pdn_ms: self
                    .current
                    .as_ref()
                    .filter(|s| s.files.now_ns == self.now)
                    .and_then(|s| TargetTime::pdn(task.op.binding.slot, s.files)),
                queued: self.now,
                read: None,
                offer: None,
                apply: None,
                end: None,
                discard: "",
                primary_cut: None,
            });
        }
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
        self.stamp(task, |t, now| t.read = Some(now));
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
        out.resample |= self.sample_due();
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
            // The broad settings watch also invalidates work on malformed
            // edits. Only the exact authenticated Updated shape may bring
            // the next read forward, and only on an otherwise idle lane.
            let updated = (matches!(notice, nm::Notice::SettingsChanged { cancelled: None })
                && self.flight.is_none()
                && self.call.is_none()
                && message.member().as_deref() == Some("Updated")
                && self.nm.before_poll(conn, message))
            .then(|| message.path())
            .flatten();
            self.notice_profile(notice, &mut out, updated.as_deref())?;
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
        self.notice_profile(notice, out, None)
    }

    fn notice_profile(
        &mut self,
        notice: nm::Notice,
        out: &mut Update,
        path: Option<&str>,
    ) -> Result<(), Error> {
        let edited = matches!(notice, nm::Notice::SettingsChanged { .. });
        if !matches!(notice, nm::Notice::Complete(_)) {
            self.release = None;
        }
        let cancelled = match notice {
            nm::Notice::Complete(completion) => return self.result(completion, out),
            nm::Notice::OwnerChanged { manager, cancelled } => {
                self.choice_time = None;
                if manager == nm::Manager::Network {
                    // A new NetworkManager has latched nothing.
                    self.refused = [false; 2];
                }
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
                    let before = settings.edit_state(path);
                    self.network.settings_updated(settings, self.now, path);
                    ChoiceTime::notice(
                        &mut self.choice_time,
                        self.now,
                        path.is_some(),
                        settings.deadline_ns(),
                    );
                    if let Some(time) = &mut self.choice_time {
                        if time.edits == 1 {
                            time.first = before;
                        }
                        time.last = settings.edit_state(path);
                    }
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
        // An NM edit can arrive during cold-start interface setup. A sent
        // child still has an owner and can provide a conclusive receipt.
        if !edited || !self.retire_setup() {
            self.cancel_call(out)?;
        }
        // A profile edit leaves the activation after a data move in place:
        // its target is read from the settings when it is due. GNOME
        // Settings edits both profiles when the data SIM is chosen, and NM
        // stamps a profile when it activates it. Either cancelled the only
        // request that brought the data back on the new SIM.
        if !edited {
            self.cancel_reconnect();
        }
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
                let elapsed = self.choice_time.take();
                if let Some(store) =
                    nm_snapshot.complete_settings(settings, self.now, s.files.setting())?
                {
                    if let Some(report) = elapsed.and_then(|t| t.report(self.now, store.selected)) {
                        eprintln!("a22x-modemd: {report}");
                    }
                    self.issue(
                        op,
                        Stage::Store(store.selected),
                        self.now.saturating_add(bearer::SETUP_NS),
                        Effect::Store(store),
                        out,
                    )?;
                } else {
                    if let Some(t) = elapsed.filter(|t| t.edits >= 2) {
                        if let Some(report) = t.report(self.now, op.binding.slot) {
                            eprintln!("a22x-modemd: {report} stored=false");
                        }
                        if settings.unsettled() {
                            self.choice_time = t.fallback(self.now, settings.deadline_ns());
                        }
                    }
                    // The lane may have reached phase 5 during the quiet window.
                    out.resample |= self.reconnect.is_some();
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
                    let early = self.network.inspecting(op);
                    if early && !nm_snapshot.latched_idle() {
                        return Err(Error::WrongState);
                    }
                    let selected = match (
                        self.settings.as_mut(),
                        self.cards[peer(slot) as usize],
                        s.files.lane,
                    ) {
                        (Some(settings), Some(from), Some(lane))
                            if s.files.explicit == Some(slot) =>
                        {
                            self.network
                                .take_selection(settings, from, op, lane, self.now)
                        }
                        _ => None,
                    };
                    if early && selected.is_none() {
                        return Err(Error::Stale);
                    }
                    #[cfg(not(test))]
                    let explicit = selected.is_some();
                    let intent = nm_snapshot.target_after_selection(
                        line.modem.view(),
                        line.roaming(),
                        selected,
                        self.refused[slot as usize],
                    );
                    #[cfg(not(test))]
                    if let Err(error) = &intent {
                        eprintln!(
                            "a22x-modemd: NM reconnect SIM{} refused (selection={} error={error:?})",
                            slot.number(), explicit
                        );
                    }
                    intent?
                };
                self.issue(
                    op,
                    Stage::Offer(task),
                    intent.deadline_ns(),
                    Effect::Nm(intent),
                    out,
                )?;
                self.stamp(task, |t, now| t.offer = Some(now));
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
            || self.network.inspecting(task.op)
                && (self.held != [false; 2]
                    || !self.bearer.can_inspect_target(task.op.binding)
                    || self.current.as_ref().and_then(|s| s.files.explicit) != Some(slot))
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
        self.stamp(task, |t, now| t.apply = Some(now));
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
            if outcome == Outcome::Confirmed {
                // Its Connect ends the refusal. Leave NetworkManager time.
                self.refused_next = self.now.saturating_add(REFUSED_PAUSE_NS);
            }
            self.stamp(task, |t, now| {
                let name = match outcome {
                    Outcome::Confirmed => "accepted",
                    Outcome::Rejected => "rejected",
                    Outcome::Unknown => "unknown",
                };
                t.end = Some((now, name));
            });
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
        self.stamp(task, |t, now| t.end = Some((now, "withdrawn")));
        let op = task.op;
        match task.work {
            Work::Choice => {
                if let Some(settings) = &mut self.settings {
                    let _ = settings.complete(op, self.now, Err(error), net::Setting::Invalid);
                }
            }
            Work::Disconnect | Work::OldPeer => self.old_link = None,
            Work::Wwan => {}
            Work::Reconnect if self.network.defer_inspection(op) => out.resample = true,
            Work::Reconnect => self.observe_network(op, Outcome::Rejected, out)?,
            _ if self.call.as_ref().is_none_or(|c| c.op != op) => {}
            Work::Recheck => self.completed(op, Outcome::Confirmed, None, out)?,
            _ => self.cancel_call(out)?,
        }
        Ok(())
    }

    pub(super) fn note_target_change(&mut self, after: &Snapshot) {
        let Some(Flight {
            stage: Stage::Read(t),
            ..
        }) = self.flight
        else {
            return;
        };
        if t.work != Work::Reconnect {
            return;
        }
        let peer = self.current.as_ref().is_some_and(|s| s.primary_lost(after));
        let cause = match (self.network.inspecting(t.op), peer) {
            (false, false) => " discard=regular-change",
            (false, true) => " discard=regular-peer",
            (true, false) => " discard=early-change",
            (true, true) if self.nm.unread_target(t.op, self.now) => " discard=early-peer-unread",
            (true, true) => " discard=early-peer-other",
        };
        // The published primary Modem.State may map both raw 6 and 7
        // to 7. A packet admission witness is separate from that overlay
        // and from the public 3GPP status. Do not retain any identifiers.
        let primary = after.lines[0].as_ref();
        let raw = match primary.map(|l| l.state) {
            Some(6) => "6",
            Some(7) => "7",
            Some(8) => "8",
            Some(_) => "other",
            None => "none",
        };
        let prior = self
            .current
            .as_ref()
            .and_then(|s| s.lines[0].as_ref())
            .and_then(|l| l.registration);
        let ps = match (prior, primary.and_then(|l| l.registration)) {
            (Some(_), None) => "lost",
            (None, None) => "absent",
            (None, Some(_)) => "gained",
            (Some(a), Some(b)) if a == b => "retained",
            _ => "changed",
        };
        let lte = match primary.map(|l| l.rat) {
            Some(net::PacketRat::Lte) => "confirmed",
            Some(_) => "unknown",
            None => "none",
        };
        self.stamp(t, |time, _| {
            time.discard = cause;
            time.primary_cut = Some((raw, ps, lte));
        });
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

    /// On final shutdown only, drop an isolated background read. This
    /// invalidates the NM connection. Never retire a call, activation,
    /// handoff, write or outstanding reconciliation as a side effect.
    pub fn retire_survey(&mut self) -> Result<(), Error> {
        if self.call.is_some() || self.uncertain().is_some() {
            return Err(Error::InProgress);
        }
        let Some(f) = self.flight else { return Ok(()) };
        let (Stage::Queue(task) | Stage::Read(task)) = f.stage else {
            return Err(Error::InProgress);
        };
        if task.op != f.op || !matches!(task.work, Work::Choice | Work::Wwan) {
            return Err(Error::InProgress);
        }
        let mut out = Update::default();
        self.abort_flight(&mut out)?;
        if self.pending().is_some()
            || self.uncertain().is_some()
            || self.reply_serial().is_some()
            || !out.replies.is_empty()
            || !out.effects.is_empty()
            || out.changed
            || out.resample
            || out.reset_mms
            || out.forget_primary
            || out.primary_down
            || out.wwan_enabled.is_some()
            || out.settings_changed
            || out.owner_changed.is_some()
        {
            return Err(Error::Aborted);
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
        self.release = None;
        self.current = None;
        out.resample = true;
        Ok(out)
    }
}

#[cfg(test)]
#[test]
fn choice_time_uses_only_relative_intervals_from_the_current_walk() {
    let mut trace = None;
    ChoiceTime::notice(&mut trace, SEC, false, Some(2 * SEC));
    ChoiceTime::notice(&mut trace, SEC + 25_000_000, true, Some(SEC + 25_000_000));
    trace.as_mut().unwrap().queued = Some(SEC + 39_000_000);
    assert_eq!(
        trace
            .take()
            .unwrap()
            .report(SEC + 182_000_000, Slot::Two)
            .unwrap(),
        "data choice time SIM2 edits=2 directed=1 due_ms=25 queue_ms=39 walk_ms=143 start=unknown final=unknown"
    );
    for late in [0, SEC + net::READ_BUDGET_NS] {
        ChoiceTime::notice(&mut trace, SEC, false, Some(2 * SEC));
        trace.as_mut().unwrap().queued = Some(SEC);
        ChoiceTime::notice(&mut trace, late, true, Some(late));
        let fresh = trace.take().unwrap();
        assert_eq!(fresh.edits, 1);
        assert!(fresh.report(late, Slot::One).is_none());
    }
}

#[cfg(test)]
#[test]
fn a_deferred_walk_times_the_original_quiet_window_only_once() {
    const MS: u64 = 1_000_000;
    let trace = || {
        let mut t = None;
        ChoiceTime::notice(&mut t, SEC, true, Some(SEC + 1500 * MS));
        ChoiceTime::notice(&mut t, SEC + 25 * MS, true, Some(SEC + 25 * MS));
        let mut t = t.unwrap();
        t.queued = Some(SEC + 30 * MS);
        t
    };
    let end = SEC + 664 * MS;
    let due = SEC + 1500 * MS;
    let first = trace();
    assert!(first
        .report(end, Slot::One)
        .unwrap()
        .contains("queue_ms=30 walk_ms=634"));
    let mut next = first.fallback(end, Some(due)).unwrap();
    assert!(next.report(due, Slot::Two).is_none());
    next.queued = Some(due + 4 * MS);
    assert_eq!(
        next.report(due + 258 * MS, Slot::Two).unwrap(),
        "data choice time SIM2 edits=2 directed=2 due_ms=1500 queue_ms=1504 walk_ms=254 start=unknown final=fallback"
    );
    assert!(next.fallback(due + 258 * MS, Some(due)).is_none());
    for stale in [
        None,
        Some(SEC),
        Some(SEC + 30 * MS),
        Some(SEC + net::READ_BUDGET_NS),
        Some(u64::MAX),
    ] {
        assert!(trace().fallback(end, stale).is_none());
    }
    for now in [0, SEC + net::READ_BUDGET_NS, u64::MAX] {
        assert!(trace().fallback(now, Some(due)).is_none());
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

#[test]
fn a_new_held_connect_or_loss_of_selection_cancels_the_early_read_without_writing() {
    use crate::internet_tests::snapshot;
    use net::nm::{Connection, Value::*};
    let from = Binding {
        slot: Slot::Two,
        generation: 5,
    };
    let target = Binding {
        slot: Slot::One,
        generation: 3,
    };
    let file = net::Setting::Text("2");
    let switched = 4 * SEC;
    let now = switched + 2 * SEC;
    let mut s = Service::default().with_staged_links();
    for b in [target, from] {
        let _ = s.bind(b).unwrap();
    }
    let mut settings = net::Settings::watched(file);
    settings.changed(0);
    let read = settings.poll(from, 1, 2 * SEC, true).unwrap().unwrap();
    let row = Connection {
        path: "/org/freedesktop/NetworkManager/Settings/2",
        sections: &[
            ("connection", &[("type", Text("gsm"))]),
            ("gsm", &[("device-id", Text(DEVICE_IDS[0]))]),
            (
                "ipv4",
                &[("method", Text("auto")), ("route-metric", I64(1040))],
            ),
        ],
        version: 3,
        rechecked: Some(3),
    };
    let choice = net::nm_choice(":1.5", &[row], ":1.5");
    assert_eq!(
        settings
            .complete(read, 2 * SEC, choice, file)
            .unwrap()
            .unwrap()
            .selected,
        Slot::One
    );
    settings.stored(read, Outcome::Confirmed).unwrap();
    let view = net::View {
        lane: Some(net::Lane {
            slot: Slot::Two,
            phase: 5,
            want: 0,
            step: 0,
            fail: 0,
            switches: 0,
        }),
        selected: Some(Slot::One),
        present: true,
        ..Default::default()
    };
    let request = net::Request {
        current: view,
        confirmed: Some(view),
        settings: Some(&settings),
        session: true,
        ..Default::default()
    };
    let _ = s
        .observe(target, switched, snapshot(target, switched))
        .unwrap();
    let serial = s.serial().unwrap();
    let net::Intent::Switch { op, .. } = s
        .network
        .prepare(target, serial, switched, request)
        .unwrap()
    else {
        panic!()
    };
    s.network
        .observe(
            target,
            switched,
            net::Event {
                serial: op.serial,
                outcome: Outcome::Confirmed,
            },
        )
        .unwrap();
    s.settings = Some(settings);
    s.reconnect = Some(target);
    let _ = s
        .bearer
        .observe(from, switched, bearer::Event::Switched)
        .unwrap();
    let too_soon = now - 1;
    let u = s
        .observe(target, too_soon, snapshot(target, too_soon))
        .unwrap();
    assert!(
        s.flight.is_none() && u.effects.is_empty(),
        "old bearer not yet settled"
    );
    let u = s.observe(target, now, snapshot(target, now)).unwrap();
    assert!(u.effects.is_empty());
    let Stage::Queue(task) = s.flight.unwrap().stage else {
        panic!()
    };
    assert!(s.network.inspecting(task.op));
    assert_eq!(s.check_target(task), Ok(()));
    for held in [[true, false], [false, true]] {
        s.set_held(held);
        assert!(s.check_target(task).is_err());
    }
    s.set_held([false; 2]);
    s.current.as_mut().unwrap().files.explicit = None;
    assert!(s.check_target(task).is_err());
    let mut out = Update::default();
    s.abort_flight(&mut out).unwrap();
    assert!(out.effects.is_empty() && out.resample);
    assert_eq!(s.network.deadline_ns(), Some(switched + 3 * SEC));
    let timing = s.take_reconnect_time().unwrap();
    assert!(timing.starts_with("data reconnect time SIM1 result=withdrawn "));
    assert!(timing.ends_with("read_ms=-1 offer_ms=-1 apply_ms=-1 end_ms=0"));
    assert!(s.take_reconnect_time().is_none());
}

#[test]
fn reconnect_times_separate_the_modem_clock_from_the_nm_queue_and_hide_all_ids() {
    use crate::internet_tests::snapshot;
    const MS: u64 = 1_000_000;
    for binding in [
        Binding {
            slot: Slot::One,
            generation: 3,
        },
        Binding {
            slot: Slot::Two,
            generation: 5,
        },
    ] {
        let mut service = Service::default();
        let _ = service.bind(binding).unwrap();
        let slot = binding.slot.number();
        let task = Task {
            op: Operation {
                binding,
                serial: INTERNAL + 3,
            },
            work: Work::Reconnect,
        };
        service.now = 901 * SEC;
        let mut s = snapshot(binding, service.now);
        s.files.monotonic_ms = 9_137;
        s.files.status.stamps_ms = [1000, 4000, 4012, 4670, 8000].map(Some);
        service.current = Some(s);
        service.queue(task);
        assert!(service.take_reconnect_time().is_none());
        let mut foreign = task;
        foreign.op.serial += 1;
        service.stamp(foreign, |_, _| panic!("another operation"));
        foreign = task;
        foreign.op.binding.generation += 1;
        service.stamp(foreign, |_, _| panic!("another generation"));
        service.stamp(
            Task {
                work: Work::Disconnect,
                ..task
            },
            |_, _| panic!("not an activation"),
        );
        service.now += 3 * MS;
        service.stamp(task, |t, now| t.read = Some(now));
        service.now += 211 * MS;
        service.stamp(task, |t, now| t.offer = Some(now));
        service.now += 7 * MS;
        service.stamp(task, |t, now| t.apply = Some(now));
        service.now += 84 * MS;
        service.stamp(task, |t, now| t.end = Some((now, "accepted")));
        service.stamp(task, |_, _| panic!("already complete"));
        assert_eq!(service.take_reconnect_time().unwrap(), format!("data reconnect time SIM{slot} result=accepted def_act_ms=12 act_cfg_ms=658 cfg_up_ms=3330 up_seen_ms=137 read_ms=3 offer_ms=214 apply_ms=221 end_ms=305"));
        assert!(service.take_reconnect_time().is_none());
        assert_eq!(service.pending(), Some(task.op));
    }
}

#[test]
fn invalid_pdn_stamps_never_create_elapsed_time_or_authority() {
    let owner = Binding {
        slot: Slot::One,
        generation: 3,
    };
    let mut f = crate::internet_tests::snapshot(owner, 10 * SEC).files;
    f.status.stamps_ms = [100, 110, 150, 500, 1000].map(Some);
    assert_eq!(TargetTime::pdn(owner.slot, f), Some([40, 350, 500, 8900]));
    for case in 0..10 {
        let mut bad = f;
        match case {
            0 => bad.owner = Some(Slot::Two),
            1 => bad.status.faults[0] = Some(1),
            2 => bad.status.stamps_ms[0] = None,
            3 => bad.status.stamps_ms[1] = Some(0),
            4 => bad.status.stamps_ms[2] = Some(30),
            5 => bad.status.stamps_ms[4] = Some(u64::MAX),
            6 => bad.monotonic_ms = u64::MAX,
            7 => bad.monotonic_ms = 1099,
            8 => bad.session = None,
            _ => bad.lane.as_mut().unwrap().phase = 3,
        }
        assert_eq!(TargetTime::pdn(owner.slot, bad), None);
    }
}
