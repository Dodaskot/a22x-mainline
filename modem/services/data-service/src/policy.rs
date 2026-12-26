use super::*;

/// One confirmed settings change withdrew an active peer. Keep only the
/// time already spent draining that peer, never its connection parameters.
#[derive(Clone, Copy)]
pub(super) struct Release {
    from: Binding,
    to: Binding,
    lane: net::Lane,
    withdrawn: u64,
    issued: Option<Operation>,
}

impl Release {
    fn current(self, service: &Service, f: Files) -> bool {
        let Some(lane) = f.lane else { return false };
        service.now.saturating_sub(self.withdrawn) < bearer::SETTLE_NS
            && service.cards[self.from.slot as usize] == Some(self.from)
            && service.cards[self.to.slot as usize] == Some(self.to)
            && service.call.is_none()
            && service.held == [false; 2]
            && service.wwan != Some(false)
            && !service.choice_unsettled()
            && service.uncertain().is_none()
            && f.selected == Some(self.to.slot)
            && f.explicit == f.selected
            && f.radio_on
            && f.mobile_enabled
            && f.status.faults == [Some(0); 4]
            && lane.fail == 0
            && if self.issued.is_none() {
                lane == self.lane
            } else if lane.slot == self.from.slot {
                // The module can still be between accepting the command
                // and handing the shared interface to the new SIM.
                lane.switches == self.lane.switches
                    && lane.phase == self.lane.phase
                    && lane.step <= 4
                    && lane.want == if self.to.slot == Slot::Two { 1 } else { 2 }
            } else {
                lane.slot == self.to.slot
                    && lane.want == 0
                    && lane.step == 0
                    && lane.phase <= 5
                    && self.lane.switches.checked_add(1) == Some(lane.switches)
            }
    }
}

impl Snapshot {
    // A pure change of the unused primary line while data is on SIM2.
    // Compare every other field, including the PDN witnesses and both
    // card generations. Keep no copy of either line after this check.
    pub(super) fn primary_lost(&self, after: &Self) -> bool {
        let (Some(primary), Some(gap)) = (&self.lines[0], &after.lines[0]) else {
            return false;
        };
        if self.lines[1] != after.lines[1]
            || !self.files.same_link(Slot::Two, after.files)
            || primary.state != 8
            || primary.rat != net::PacketRat::Lte
            || !primary
                .registration
                .is_some_and(|r| matches!((r.packet, r.advertised), (2, 1) | (6, 5)))
        {
            return false;
        }
        let mut missing = primary.clone();
        missing.state = 6;
        missing.rat = net::PacketRat::Unconfirmed;
        missing.registration = None;
        missing == *gap
    }
}

fn secondary_ready(view: net::View) -> bool {
    view.selected == Some(Slot::Two)
        && !view.blocked
        && view.present
        && view.lane.is_some_and(|l| l.want == 0)
        && view.secondary.is_some_and(net::Secondary::eligible)
}

impl Service {
    pub(super) fn observe_bearer(
        &mut self,
        binding: Binding,
        event: bearer::Event,
    ) -> Result<bearer::Update, Error> {
        // Take the PDN generation from the same observation as the sample.
        // A reused address alone cannot identify a previous activation.
        let files = self.current.as_ref().ok_or(Error::WrongState)?.files;
        self.bearer.observe_pdn(
            binding,
            self.now,
            event,
            files.status.stamps_ms,
            files.lane.map(|lane| lane.switches),
        )
    }

    pub(super) fn sample(&self, binding: Binding) -> Result<bearer::Snapshot, Error> {
        let current = self.current.as_ref().ok_or(Error::WrongState)?;
        let slot = binding.slot;
        let l = current.lines[slot as usize]
            .as_ref()
            .filter(|l| l.binding == binding)
            .ok_or(Error::Stale)?;
        let f = current.files;
        let usable = match slot {
            Slot::One => self.primary_session,
            Slot::Two => f.status.pdn == Some(5),
        };
        Ok(bearer::Snapshot {
            selected: f.selected,
            owner: f.owner,
            mobile_enabled: f.mobile_enabled && self.wwan != Some(false),
            radio_on: f.radio_on,
            visible: l.visible,
            present: l.present
                && !matches!(l.profile,
                net::ProfileWork::Resolved(b) | net::ProfileWork::Submitted(b) if b!=binding),
            peer_idle: self
                .call
                .as_ref()
                .is_some_and(|c| c.op.binding == binding && c.peer_idle),
            // Use this cut's post-fresh result. Selection and physical
            // ownership are independent of primary Internet management.
            held: l.held
                || (slot == Slot::One && (l.managed || self.primary_removed_ms().is_some())),
            registration: l.registration,
            session: f.session.filter(|_| usable),
            dns64: f.dns64,
            nm_caller: false,
            mms_present: l.mms_present,
            reconnect_pending: self.reconnect.is_some(),
        })
    }

    fn set_current(
        &mut self,
        now_ns: u64,
        snapshot: Snapshot,
        out: &mut Update,
    ) -> Result<(), Error> {
        snapshot.validate(self.cards, now_ns)?;
        let f = snapshot.files;
        if f.monotonic_ms < self.monotonic_ms {
            return Err(Error::Stale);
        }
        self.clock(now_ns)?;
        if self.release.is_some_and(|r| !r.current(self, f)) {
            self.release = None;
        }
        // The retained activation can outlive the link child's receipt.
        // Revoke on the first intervening cut proving a different PDN,
        // even if its alias and addresses have since been reused.
        if self.staged_links
            && self.call.as_ref().is_some_and(|c| {
                matches!(c.setup, SetupPhase::Confirmed | SetupPhase::Rechecked(_))
                    && self
                        .current
                        .as_ref()
                        .is_none_or(|old| !old.files.same_link(c.op.binding.slot, f))
            })
        {
            self.cancel_call(out)?;
        }
        if let Some(old) = &self.current {
            out.changed |= old.lines != snapshot.lines
                || old.files.selected != f.selected
                || old.files.owner != f.owner
                || old.files.mobile_enabled != f.mobile_enabled
                || old.files.radio_on != f.radio_on;
            let stale_target = out.changed
                || old.files.explicit != f.explicit
                || old.files.session != f.session
                || old.files.lane != f.lane
                || old.files.status.stamps_ms != f.status.stamps_ms
                || old.files.status.faults != f.status.faults
                || old.files.status.pdn != f.status.pdn;
            if stale_target {
                self.note_target_change(&snapshot);
                self.revoke_target(out)?;
            }
            if self.selected() != f.selected {
                self.cancel_reconnect();
            }
        } else {
            out.changed = true;
        }
        self.settings.get_or_insert_with(|| {
            if self.monitor.active {
                net::Settings::watched(f.setting())
            } else {
                net::Settings::new(f.setting())
            }
        });
        // A bad observation during a different in-flight action still
        // breaks the continuous SIM2 registration dwell.
        let view = snapshot.view(Slot::Two, self.wwan != Some(false));
        // Observe every cut, including those for which flight temporarily
        // prevents lane(). A transition back cannot reuse either old clock.
        self.dwell_broken |= !secondary_ready(view)
            || self.current.as_ref().is_some_and(|old| {
                old.view(Slot::Two, self.wwan != Some(false))
                    .secondary
                    .map(net::Secondary::packet)
                    != view.secondary.map(net::Secondary::packet)
            });
        let mut usable = false;
        let mut present = false;
        if let Some(line) = &snapshot.lines[0] {
            present = line.present;
            // A READY card may precede the first MM modem publication while
            // the session alias still lacks addresses.
            let missing = !present && !line.ready;
            if missing {
                self.primary.removed(f.monotonic_ms);
            }
            usable = f.status.pdn == Some(5)
                && f.session.is_some()
                && self
                    .primary
                    .fresh(f.monotonic_ms, line.managed, missing, line.ready, f.status);
        }
        self.primary_session = self.primary.session(
            now_ns,
            usable,
            present,
            f.session.is_some_and(|v| v.family().is_some()),
        );
        self.monotonic_ms = f.monotonic_ms;
        self.current = Some(snapshot);
        Ok(())
    }

    pub(super) fn project(&mut self, out: &mut Update) -> Result<(), Error> {
        if self.call.as_ref().is_some_and(|c| self.now >= c.deadline) {
            self.cancel_call(out)?;
        }
        // Refresh both projections from one cut. Neither may inherit a prior
        // registration from the other slot or a replaced generation.
        for binding in self.cards.into_iter().flatten() {
            let sample = self.sample(binding)?;
            let update = self.observe_bearer(binding, bearer::Event::Snapshot(sample))?;
            self.sampled[binding.slot as usize] = true;
            self.absorb(update, out)?;
            // A second Connect may still be waiting for its initial peer
            // read. It has no bearer ticket yet. Do not let that response
            // adopt the PDN which just displaced the original activation.
            if self
                .call
                .as_ref()
                .is_some_and(|c| update.withdrawn == Some(c.op.binding.slot))
            {
                self.cancel_call(out)?;
            }
        }
        if let Some(c) = &self.call {
            let sample = self.sample(c.op.binding)?;
            if !sample.mobile_enabled
                || !sample.radio_on
                || !sample.visible
                || sample.selected != Some(c.op.binding.slot)
            {
                self.cancel_call(out)?;
            }
        }
        Ok(())
    }

    pub fn observe(
        &mut self,
        binding: Binding,
        now_ns: u64,
        snapshot: Snapshot,
    ) -> Result<Update, Error> {
        self.require(binding)?;
        let mut out = Update::default();
        self.set_current(now_ns, snapshot, &mut out)?;
        self.project(&mut out)?;
        // D18 checks selection, session and the grant *after* NM's final
        // still-preparing result. Only this read may release the MM reply.
        if let Some((op, checked)) = self.call.as_ref().and_then(|c| match c.setup {
            SetupPhase::Rechecked(t) => Some((c.op, t)),
            _ => None,
        }) {
            if now_ns <= checked {
                self.cancel_call(&mut out)?;
            } else {
                self.completed(op, Outcome::Confirmed, Some(op.serial), &mut out)?;
            }
        }
        self.lane(None, None, &mut out)?;
        Ok(out)
    }

    /// Explain an idle result of confirm() for SIM2 using only the already
    /// sampled state. This cannot start, reset or extend either dwell.
    pub fn secondary_lane_wait(&self) -> &'static str {
        if self.checking_wwan() {
            return "WWAN check";
        }
        let Some(current) = &self.current else {
            return "no current sample";
        };
        let view = current.view(Slot::Two, self.wwan != Some(false));
        let Some(card) = view.secondary else {
            return "secondary absent";
        };
        match () {
            _ if self.flight.is_some() => "operation in progress",
            _ if self.uncertain().is_some() => "uncertain",
            _ if self.wwan == Some(false) => "WWAN disabled",
            _ if view.blocked => "choice or radio",
            _ if !view.present || !card.ready => "secondary not ready",
            _ if !matches!(card.packet_state, 2 | 6) => "packet registration",
            _ if card.rat == net::PacketRat::Unconfirmed => "packet registration",
            _ if !card.eligible() => "profile or generation",
            _ if !secondary_ready(view) => "lane changed",
            _ if self.dwell_broken || self.secondary_since_ms.is_none() => "dwell interrupted",
            _ if self.secondary_since_ms.is_some_and(|(packet, at)| {
                packet != card.packet()
                    || current.files.monotonic_ms.saturating_sub(at) < card.dwell_ms()
            }) =>
            {
                "packet dwell"
            }
            _ if self.network.deadline_ns().is_some_and(|d| d > self.now) => "lane timer",
            _ => "lane policy",
        }
    }

    /// Independent, immediately preceding read for a possible lane switch.
    /// The caller retains the profile and passes it to the file adapter only
    /// after validating its binding again. No APN is cached by this service.
    pub fn confirm(
        &mut self,
        binding: Binding,
        now_ns: u64,
        second: Snapshot,
        apn: Option<net::Apn<'_>>,
    ) -> Result<Update, Error> {
        self.require(binding)?;
        if self.selected() != Some(binding.slot) {
            return Err(Error::Stale);
        }
        let first = self
            .current
            .as_ref()
            .ok_or(Error::WrongState)?
            .view(binding.slot, self.wwan != Some(false));
        let next = second.view(binding.slot, self.wwan != Some(false));
        // A valid new packet registration starts both clocks now. Discard
        // the earlier confirmation and its borrowed profile on this cut.
        let restart = binding.slot == Slot::Two
            && first.lane.is_some_and(|lane| lane.slot != binding.slot)
            && first.lane == next.lane
            && secondary_ready(first)
            && secondary_ready(next)
            && first.secondary.map(net::Secondary::packet)
                != next.secondary.map(net::Secondary::packet);
        let mut out = Update::default();
        self.set_current(now_ns, second, &mut out)?;
        self.project(&mut out)?;
        if self.selected() == Some(binding.slot) && !restart {
            self.lane(Some(first), apn, &mut out)?;
        } else {
            self.lane(None, None, &mut out)?;
        }
        Ok(out)
    }

    pub(super) fn cancel_reconnect(&mut self) {
        self.network.cancel_reconnect();
        self.reconnect = None;
    }

    pub(super) fn schedule(&mut self, slot: Slot, delay: u64) -> Result<(), Error> {
        if let Some(binding) = self.cards[slot as usize].filter(|_| self.uncertain().is_none()) {
            self.network.schedule_reconnect(binding, self.now, delay)?;
            self.reconnect = Some(binding);
        }
        Ok(())
    }

    /// The chosen SIM has its session and its profile is on, but the device
    /// still carries the latch of our own earlier refusal. Nobody else ends
    /// it: not the choice, not data off and on, not the flight mode. The
    /// ordinary reconnect then brings the data up, with all its checks.
    fn lift_refusal(&mut self, binding: Binding) -> Result<(), Error> {
        let slot = binding.slot;
        // At home only: a profile may allow nothing else, and abroad it would
        // be refused again and again.
        let home = (self.current.as_ref())
            .and_then(|s| s.lines[slot as usize].as_ref())
            .is_some_and(|line| !line.roaming());
        if !(self.refused[slot as usize] || self.late[slot as usize] && home)
            || self.reconnect.is_some()
            || self.now < self.refused_next
            || self.call.is_some()
            || self.held != [false; 2]
            || self.old_peer.is_some()
            || self.wwan == Some(false)
            || self.bearer.connected(slot)
            || self.choice_unsettled()
            || self
                .settings
                .as_ref()
                .is_none_or(|s| s.enabled()[slot as usize] != Some(true))
        {
            return Ok(());
        }
        let f = self.current.as_ref().ok_or(Error::WrongState)?.files;
        if f.explicit != Some(slot)
            || net::data_owner(f.lane, f.selected) != Some(slot)
            || !f.mobile_enabled
            || !f.radio_on
            || self.sample(binding)?.session.is_none()
        {
            return Ok(());
        }
        self.refused_next = self.now.saturating_add(REFUSED_PAUSE_NS);
        self.schedule(slot, 0)
    }

    fn lane(
        &mut self,
        first: Option<net::View>,
        apn: Option<net::Apn<'_>>,
        out: &mut Update,
    ) -> Result<(), Error> {
        if self.flight.is_some() || self.uncertain().is_some() || self.checking_wwan() {
            return Ok(());
        }
        let Some(binding) = self
            .selected()
            .and_then(|s| self.cards[s as usize])
            .or_else(|| self.cards.into_iter().flatten().next())
        else {
            return Ok(());
        };
        if self.dwell_broken {
            let serial = self.serial()?;
            self.network
                .prepare(binding, serial, self.now, net::Request::default())?;
            self.dwell_broken = false;
            self.secondary_since_ms = None;
            // A failed second read cannot seed the next SIM2 dwell with
            // the older, still eligible first read. Start it on the next
            // eligible observation, even if the registration returns late.
            if binding.slot == Slot::Two && first.is_some() {
                return Ok(());
            }
        }
        self.lift_refusal(binding)?;
        let serial = self.serial()?;
        let current = self.current.as_ref().ok_or(Error::WrongState)?;
        let slot = binding.slot;
        let view = current.view(slot, self.wwan != Some(false));
        // D18 data_sim_poll uses time.monotonic() for the PS proof.
        // Keep the independent BOOTTIME scheduling and cooldown in net.
        // Withhold the borrowed SIM2 APN if suspend covered part of the wait.
        let apn = if slot != Slot::Two {
            apn
        } else if !secondary_ready(view)
            || first.is_some_and(|old| !secondary_ready(old) || old.lane != view.lane)
        {
            self.secondary_since_ms = None;
            None
        } else {
            let now = current.files.monotonic_ms;
            let card = view.secondary.ok_or(Error::WrongState)?;
            let since = match self.secondary_since_ms {
                Some((packet, since)) if packet == card.packet() => since,
                _ => {
                    self.secondary_since_ms = Some((card.packet(), now));
                    now
                }
            };
            apn.filter(|_| now.saturating_sub(since) >= card.dwell_ms())
        };
        let connected = Slot::ALL.map(|s| self.bearer.connected(s));
        let preparing = match &self.call {
            None => net::Preparing::No,
            Some(c) if c.pin.is_some() => net::Preparing::Validated,
            Some(_) => net::Preparing::Checking,
        };
        let request = net::Request {
            current: first.unwrap_or(view),
            confirmed: first.map(|_| view),
            apn,
            settings: self.settings.as_ref(),
            session: self.sample(binding)?.session.is_some(),
            connected,
            preparing,
            // A Connect of this SIM held by MM is an activation already
            // under way: asking NM again would cancel it.
            nm_busy: self.call.is_some() || self.old_peer.is_some() || self.held[slot as usize],
        };
        let previous = (current.files.explicit == Some(slot)
            && self.held == [false; 2]
            && self.bearer.can_inspect_target(binding))
        .then_some(self.cards[peer(slot) as usize])
        .flatten();
        match self
            .network
            .prepare_with_inspection(binding, serial, self.now, request, previous)?
        {
            net::Intent::Idle => {
                if connected[slot as usize]
                    || self
                        .settings
                        .as_ref()
                        .is_some_and(|s| s.enabled()[slot as usize] == Some(false))
                {
                    self.reconnect = None;
                }
            }
            net::Intent::Connect { op, .. } => {
                self.queue(Task {
                    op,
                    work: Work::Reconnect,
                });
            }
            net::Intent::Switch { op, from, .. } => {
                self.release = self
                    .release
                    .take()
                    .filter(|r| {
                        r.issued.is_none()
                            && r.lane == from
                            && r.to == op.binding
                            && r.current(self, current.files)
                    })
                    .map(|mut r| {
                        r.issued = Some(op);
                        r
                    });
                self.reconnect = None;
                self.issue(
                    op,
                    Stage::Switch,
                    self.now.saturating_add(bearer::SETUP_NS),
                    Effect::Switch { op, from },
                    out,
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn issue(
        &mut self,
        op: Operation,
        stage: Stage,
        deadline: u64,
        effect: Effect,
        out: &mut Update,
    ) -> Result<(), Error> {
        if self.flight.is_some() || !out.effects.is_empty() || self.uncertain().is_some() {
            return Err(Error::InProgress);
        }
        self.flight = Some(Flight {
            op,
            stage,
            deadline,
        });
        out.effects.push(effect);
        Ok(())
    }

    pub(super) fn observe_network(
        &mut self,
        op: Operation,
        outcome: Outcome,
        out: &mut Update,
    ) -> Result<(), Error> {
        let update = self.network.observe(
            op.binding,
            self.now,
            net::Event {
                serial: op.serial,
                outcome,
            },
        )?;
        let release = self.release.take().filter(|r| {
            r.issued == Some(op)
                && self
                    .current
                    .as_ref()
                    .is_some_and(|s| r.current(self, s.files))
        });
        if let Some(slot) = update.switched_from {
            if let Some(old) = self.cards[slot as usize] {
                let update = match release.filter(|r| r.from == old && r.to == op.binding) {
                    Some(r) => {
                        self.bearer
                            .switched_after_withdrawal(old, r.to, r.withdrawn, self.now)?
                    }
                    None => self
                        .bearer
                        .observe(old, self.now, bearer::Event::Switched)?,
                };
                self.absorb(update, out)?;
            }
            out.resample = true;
        }
        self.reconnect = self.network.deadline_ns().map(|_| op.binding);
        if outcome == Outcome::Unknown {
            self.cancel_reconnect();
            self.cancel_call(out)?;
        }
        Ok(())
    }

    /// Complete a file or link effect using a fresh independent local cut.
    /// NM actions complete through dispatch, never through this method.
    pub fn complete(
        &mut self,
        op: Operation,
        now_ns: u64,
        outcome: Outcome,
        snapshot: Snapshot,
    ) -> Result<Update, Error> {
        self.require(op.binding)?;
        let flight = self
            .flight
            .filter(|f| {
                f.op == op && matches!(f.stage, Stage::Setup(_) | Stage::Store(_) | Stage::Switch)
            })
            .ok_or(Error::Stale)?;
        if matches!(flight.stage, Stage::Setup(_))
            && outcome != Outcome::Rejected
            && self.call.as_ref().is_none_or(|c| {
                c.op != op || !matches!(c.setup, SetupPhase::External | SetupPhase::Retiring)
            })
        {
            return Err(Error::Stale);
        }
        let mut out = Update::default();
        self.set_current(now_ns, snapshot, &mut out)?;
        if matches!(flight.stage, Stage::Setup(_)) {
            if let Some(call) = self
                .call
                .as_mut()
                .filter(|c| c.op == op && c.timing.setup.is_some())
            {
                call.timing.done = Some(self.now);
            }
        }
        self.flight = None;
        let mut detached = None;
        match flight.stage {
            Stage::Setup(_)
                if self.retiring_setup() == Some(op) && outcome == Outcome::Confirmed =>
            {
                // A final child can already have completed when the profile
                // changes. Record the known outcome, but refuse this Connect.
                self.call.as_mut().ok_or(Error::Stale)?.setup = SetupPhase::Confirmed;
                self.cancel_call(&mut out)?;
            }
            Stage::Setup(Some(_))
                if outcome == Outcome::Confirmed && self.now < flight.deadline =>
            {
                self.preparation.start_recheck(op, self.now)?;
                let call = self
                    .call
                    .as_mut()
                    .filter(|c| c.op == op)
                    .ok_or(Error::Stale)?;
                call.setup = SetupPhase::Confirmed;
                call.next = Some(Work::Recheck);
            }
            Stage::Setup(_) => self.completed(op, outcome, None, &mut out)?,
            Stage::Switch => self.observe_network(op, outcome, &mut out)?,
            Stage::Store(target) => {
                let effective = if outcome == Outcome::Confirmed
                    && self
                        .current
                        .as_ref()
                        .and_then(|s| s.files.setting().explicit())
                        != Some(target)
                {
                    Outcome::Unknown
                } else {
                    outcome
                };
                self.settings
                    .as_mut()
                    .ok_or(Error::Stale)?
                    .stored(op, effective)?;
                // The old bearer is withdrawn by project() below. The Store
                // receipt is not a lane sample. Ask for the first fresh cut
                // now, keeping both dwell clocks and the independent confirm.
                let moved = effective == Outcome::Confirmed
                    && target != op.binding.slot
                    && self.cards[target as usize].is_some()
                    && self.wwan != Some(false)
                    && self.current.as_ref().is_some_and(|s| {
                        let f = s.files;
                        f.radio_on
                            && f.mobile_enabled
                            && f.lane.is_some_and(|l| l.fail == 0)
                            && net::data_owner(f.lane, Some(op.binding.slot))
                                == Some(op.binding.slot)
                    });
                out.resample |= moved;
                self.release = None;
                if moved && self.bearer.connected(op.binding.slot) {
                    if let (Some(to), Some(lane)) = (
                        self.cards[target as usize],
                        self.current.as_ref().and_then(|s| s.files.lane),
                    ) {
                        detached = Some(Release {
                            from: op.binding,
                            to,
                            lane,
                            withdrawn: self.now,
                            issued: None,
                        });
                    }
                }
            }
            _ => unreachable!(),
        }
        if self.uncertain().is_some() {
            self.cancel_call(&mut out)?;
            self.cancel_reconnect();
        }
        self.project(&mut out)?;
        if let Some(r) = detached {
            if !self.bearer.connected(r.from.slot)
                && self
                    .current
                    .as_ref()
                    .is_some_and(|s| r.current(self, s.files))
            {
                self.release = Some(r);
            }
        }
        Ok(out)
    }
}

#[test]
fn two_transitions_between_lane_turns_cannot_reuse_an_old_dwell() {
    use net::PacketRat::{Lte, Standalone};
    let one = Binding {
        slot: Slot::One,
        generation: 3,
    };
    let two = Binding {
        slot: Slot::Two,
        generation: 5,
    };
    let sample = |at, rat| {
        let mut cut = super::internet_tests::snapshot(one, at);
        cut.files.explicit = Some(Slot::Two);
        cut.files.selected = Some(Slot::Two);
        cut.files.owner = None;
        cut.lines[1].as_mut().unwrap().rat = rat;
        cut
    };
    for (a, b) in [(Lte, Standalone), (Standalone, Lte)] {
        let mut service = Service::default();
        for binding in [one, two] {
            let _ = service.bind(binding).unwrap();
        }
        let _ = service.observe(one, SEC, sample(SEC, a)).unwrap();
        // Another operation can prevent lane() while set_current() still
        // samples two switches. The old timer must remain invalidated.
        for (now, rat) in [(SEC * 2, b), (SEC * 3, a)] {
            service
                .set_current(now, sample(now, rat), &mut Update::default())
                .unwrap();
        }
        let _ = service.observe(one, 4 * SEC, sample(4 * SEC, a)).unwrap();
        let due = 4 * SEC + SEC / 2;
        for now in [due - 1, due] {
            let apn = net::Apn::new(6, "example", "", "").unwrap();
            let update = service
                .confirm(two, now, sample(now, a), Some(apn))
                .unwrap();
            assert_eq!(update.effects.len(), usize::from(now == due));
        }
    }
}
