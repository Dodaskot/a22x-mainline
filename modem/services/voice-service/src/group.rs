use super::*;

impl Service {
    /// Profile capability for Modem.Voice.A22xCallManagement. The worker's
    /// current registration and the live call pair only affect can_hold.
    /// This property is not an admission check for either bearer.
    pub fn call_management(&self, cs_multi: bool) -> bool {
        cs_multi || self.multi
    }

    fn group_lane(&self, owner: Binding, worker_epoch: u64) -> Result<Lane, Error> {
        let lane = self.lane(owner)?;
        if !self.multi
            || worker_epoch == 0
            || lane.worker_epoch != Some(worker_epoch)
            || !lane.ready
            || lane.stopped
        {
            return Err(Error::Stale);
        }
        Ok(lane)
    }

    /// Attribute an IMS group notice before it can be queued. A new waiting
    /// leg has no MM object yet. The initial Active and final MultiDone both
    /// refer to the original primary, even when another leg now has audio.
    pub fn group_target(
        &self,
        owner: Binding,
        worker_epoch: u64,
        n: &ims::Notice,
    ) -> Result<Option<Id>, Error> {
        let lane = self.group_lane(owner, worker_epoch)?;
        if n.binding != owner || !lane.multi || n.operation.is_some() {
            return Err(Error::Stale);
        }
        let ims::NoticeKind::Voice(event) = &n.kind else {
            return Err(Error::InvalidArgs);
        };
        if let Some(end) = lane.ending {
            return match event {
                // Attribute both crossed events to the retiring primary,
                // including after Delete. Only MultiDone clears the latch.
                EventKind::Leg { key, state, .. } if lane.retires(end, *key, *state, n.serial) => {
                    end.id.map(Some).ok_or(Error::Stale)
                }
                EventKind::MultiDone
                    if end.active
                        && n.serial
                            .is_none_or(|s| s == end.serial || Some(s) == end.dial) =>
                {
                    end.id.map(Some).ok_or(Error::Stale)
                }
                _ => Err(Error::Stale),
            };
        }
        let d = self
            .dialog
            .as_ref()
            .filter(|d| d.owner == owner)
            .ok_or(Error::Stale)?;
        match event {
            EventKind::MultiDone if d.grouped() => Ok(Some(d.primary)),
            EventKind::MultiDone => Err(Error::Stale),
            EventKind::Leg { key, state, .. } => {
                if !key.valid() {
                    return Err(Error::Protocol);
                }
                if let Some(leg) = d.key(*key) {
                    if n.serial.is_some() && n.serial != leg.control {
                        return Err(Error::Stale);
                    }
                    return Ok(Some(leg.id));
                }
                if n.serial.is_some()
                    || d.draining
                    || !self.gate.present
                    || key.serial <= lane.last_leg
                    || d.group[usize::from(key.position - 1)].is_some()
                {
                    return Err(Error::Stale);
                }
                match state {
                    LegState::Active if !d.grouped() && d.active => Ok(Some(d.primary)),
                    LegState::Waiting if d.grouped() && lane.registered => Ok(None),
                    _ => Err(Error::Stale),
                }
            }
            _ => Err(Error::InvalidArgs),
        }
    }

    // Both the MM journal and the final handoff must refer to the same calls
    // as prepare. A key alone cannot identify the peer a switch may release.
    pub(super) fn check_group_flight(&self, token: Token) -> Result<(), Error> {
        if !matches!(
            token.operation,
            Operation::Multi { .. } | Operation::DropAll
        ) {
            return Ok(());
        }
        let p = self
            .flight
            .filter(|p| p.token == token && !p.taken && !p.uncertain)
            .ok_or(Error::Stale)?;
        let d = self
            .dialog
            .as_ref()
            .filter(|d| d.owner == token.binding && d.grouped() && !d.draining)
            .ok_or(Error::Stale)?;
        if let Operation::Multi { key, action } = token.operation {
            let leg = d
                .key(key)
                .filter(|l| !l.hidden && !l.closing)
                .ok_or(Error::Stale)?;
            // Drop addresses only this leg. The peer may have left independently.
            if action == MultiAction::Drop && p.affected.contains(&Some(leg.id)) {
                return Ok(());
            }
        }
        if d.group.map(|l| l.map(|l| l.id)) != p.affected {
            return Err(Error::Stale);
        }
        Ok(())
    }

    /// Return the original primary and exact target of an unissued command.
    /// Enabling the worker has no target. Only take_ims can issue the write.
    pub fn group_command_target(
        &self,
        token: Token,
        worker_epoch: u64,
    ) -> Result<Option<(Id, Id)>, Error> {
        let lane = self.group_lane(token.binding, worker_epoch)?;
        if token.operation == Operation::Automatic(Automatic::EnableMulti) {
            return if lane.enable_issued
                && lane.enable_serial.is_none()
                && !lane.multi
                && self
                    .flight
                    .is_some_and(|p| p.token == token && !p.taken && !p.uncertain)
            {
                Ok(None)
            } else {
                Err(Error::Stale)
            };
        }
        self.check_group_flight(token)?;
        let d = self
            .dialog
            .as_ref()
            .filter(|_| lane.multi)
            .ok_or(Error::Stale)?;
        match token.operation {
            Operation::Multi { key, .. } => d
                .key(key)
                .map(|l| Some((d.primary, l.id)))
                .ok_or(Error::Stale),
            Operation::DropAll => Ok(Some((d.primary, d.primary))),
            _ => Err(Error::Stale),
        }
    }

    pub fn can_hold(&self, b: &Backend, id: Id) -> bool {
        let Ok(o) = b.object(id) else { return false };
        if !self.visible(b, o.owner, id) || !self.available() || self.uncertain().is_some() {
            return false;
        }
        let Some(d) = &self.dialog else {
            return self.candidate.is_none()
                && !self.gate.ims_owns_voice
                && matches!(phase(b, id), Ok(Phase::Held | Phase::Active))
                && self.cs.can_hold();
        };
        let Ok(l) = self.lane(d.owner) else {
            return false;
        };
        if !self.multi
            || d.owner != o.owner
            || d.leg(id).is_none()
            || !l.multi
            || !l.ready
            || !l.registered
            || l.stopped
            || d.pending.is_some()
            || d.draining
            || d.group.iter().flatten().any(|leg| leg.closing)
        {
            return false;
        }
        let mut active = 0;
        let mut held = 0;
        for leg in d.group.iter().flatten() {
            match phase(b, leg.id) {
                Ok(Phase::Active) => active += 1,
                Ok(Phase::Held) => held += 1,
                _ => return false,
            }
        }
        active <= 1 && held <= 1
    }
    pub(super) fn check_multi(
        &self,
        b: &Backend,
        l: Lane,
        key: LegKey,
        action: MultiAction,
    ) -> Result<(), Error> {
        let d = self.dialog.as_ref().ok_or(Error::Stale)?;
        let leg = d.key(key).ok_or(Error::Stale)?;
        if !l.ready
            || !l.multi
            || l.stopped
            || leg.closing
            || d.draining
            || !self.visible(b, d.owner, leg.id)
        {
            return Err(Error::WrongState);
        }
        let state = phase(b, leg.id)?;
        match action {
            MultiAction::Hold if !self.can_hold(b, leg.id) || state != Phase::Active => {
                Err(Error::WrongState)
            }
            MultiAction::Accept | MultiAction::Replace
                if d.pending.is_some()
                    || !l.registered
                    || !matches!(state, Phase::Waiting | Phase::Held)
                    || !self.gate.local_audio_ready =>
            {
                Err(Error::WrongState)
            }
            _ => Ok(()),
        }
    }
    pub(super) fn multi_request<'a>(
        &mut self,
        b: &Backend,
        owner: Binding,
        serial: u64,
        req: cs::Request<'a>,
    ) -> Result<Update<'a>, Error> {
        use cs::Request::*;
        let d = self.dialog.as_ref().ok_or(Error::Stale)?;
        let get = |id| d.leg(id).copied().ok_or(Error::WrongState);
        let (leg, action) = match req {
            SetHeld(id, want) => {
                if !self.can_hold(b, id) {
                    return Err(Error::WrongState);
                }
                if want == (phase(b, id)? == Phase::Held) {
                    return Ok(Update::done(owner, serial));
                }
                if want {
                    if let Some(other) = d.target(b, &[Phase::Held]) {
                        (other, MultiAction::Accept)
                    } else {
                        (get(id)?, MultiAction::Hold)
                    }
                } else {
                    (get(id)?, MultiAction::Accept)
                }
            }
            Answer(id) if phase(b, id)? == Phase::Waiting => (get(id)?, MultiAction::Accept),
            HoldAndAccept | HangupAndAccept => {
                let other = d
                    .target(b, &[Phase::Waiting, Phase::Held])
                    .ok_or(Error::WrongState)?;
                let action = if matches!(req, HoldAndAccept) {
                    MultiAction::Accept
                } else {
                    MultiAction::Replace
                };
                (other, action)
            }
            Delete(id) | Hangup(id) => {
                let leg = get(id)?;
                if leg.closing {
                    let mut u = Update::done(owner, serial);
                    if matches!(req, Delete(_)) {
                        self.dialog
                            .as_mut()
                            .and_then(|d| d.key_mut(leg.key))
                            .ok_or(Error::Stale)?
                            .hidden = true;
                        u.hidden = Some(id);
                        u.audio_changed = true;
                    }
                    return Ok(u);
                }
                (leg, MultiAction::Drop)
            }
            HangupAll => {
                if d.draining {
                    return Ok(Update::done(owner, serial));
                }
                self.can_issue(b)?;
                let t = self.token(owner, serial, Operation::DropAll)?;
                return Ok(self.issue(t, false));
            }
            CallWaitingQuery => return Err(Error::Unsupported),
            _ => return Err(Error::WrongState),
        };
        self.can_issue(b)?;
        let key = leg.key;
        self.check_multi(b, self.lane(owner)?, key, action)?;
        let t = self.token(owner, serial, Operation::Multi { action, key })?;
        Ok(self.issue(t, matches!(req, Delete(_))))
    }
    pub(super) fn group_written(
        &mut self,
        b: &Backend,
        p: Pending,
        u: &mut Update<'_>,
    ) -> Result<(), Error> {
        // State can advance between the write and its receipt. A retired
        // leg cannot acquire a new key or close its replacement.
        let Some(d) = self
            .dialog
            .as_mut()
            .filter(|d| d.owner == p.token.binding && d.grouped())
        else {
            return Ok(());
        };
        let active = d
            .target(b, &[Phase::Active])
            .map(|l| l.id)
            .filter(|id| p.affected.contains(&Some(*id)));
        match p.token.operation {
            Operation::Multi { key, action } => {
                let Some(l) = d.key_mut(key).filter(|l| p.affected.contains(&Some(l.id))) else {
                    return Ok(());
                };
                if action == MultiAction::Drop {
                    l.control = Some(p.token.serial);
                    l.closing = true;
                    l.hidden = p.delete;
                    if l.hidden {
                        u.hidden = Some(l.id)
                    }
                    u.cancel_tones = Some(l.id);
                } else {
                    let complete = if action == MultiAction::Hold {
                        Phase::Held
                    } else {
                        Phase::Active
                    };
                    if phase(b, l.id)? != complete {
                        l.control = Some(p.token.serial);
                        d.pending = Some(key);
                        u.cancel_tones = active;
                    }
                }
            }
            Operation::DropAll => {
                // A late receipt never marks a replacement as a local drop.
                // Retain the drain barrier on this group until MultiDone.
                let mut addressed = false;
                for l in d.group.iter_mut().flatten() {
                    if p.affected.contains(&Some(l.id)) {
                        l.closing = true;
                        addressed = true;
                    }
                }
                if !addressed {
                    return Ok(());
                }
                d.draining = true;
                u.cancel_tones = active;
            }
            _ => return Err(Error::Protocol),
        }
        u.audio_changed = true;
        Ok(())
    }

    pub(super) fn leg_event(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        key: LegKey,
        state: LegState,
        detail: Option<&str>,
    ) -> Result<Update<'static>, Error> {
        let lane = &mut self.lanes[owner.slot as usize];
        let mut u = Update::default();
        if !lane.multi || !lane.ready || lane.stopped || lane.ending.is_some() {
            return Ok(u);
        }
        if !key.valid() {
            return Err(Error::Protocol);
        }
        let Some(d) = self.dialog.as_mut().filter(|d| d.owner == owner) else {
            return Ok(u);
        };
        let index = usize::from(key.position - 1);
        let Some(leg) = d.key(key).copied() else {
            if d.draining
                || !self.gate.present
                || key.serial <= lane.last_leg
                || d.group[index].is_some()
            {
                return Ok(u);
            }
            let id = match state {
                LegState::Active if !d.grouped() && phase(b, d.primary)? == Phase::Active => {
                    d.primary
                }
                LegState::Waiting
                    if lane.registered && d.target(b, &[Phase::Active, Phase::Held]).is_some() =>
                {
                    let id = b.incoming_waiting(owner, lane.next()?, incoming_number(detail))?;
                    u.announce[0] = Some(id);
                    id
                }
                _ => return Ok(u),
            };
            lane.last_leg = key.serial;
            d.group[index] = Some(Leg {
                key,
                id,
                control: None,
                manual: false,
                closing: false,
                hidden: false,
            });
            d.attempt = None;
            u.audio_changed = true;
            return Ok(u);
        };
        let current = phase(b, leg.id)?;
        match state {
            LegState::Ended => {
                b.reserve(2)?;
                let why = if detail.is_some_and(|s| s.starts_with("failed")) {
                    Reason::Failed
                } else {
                    Reason::Ended
                };
                b.call_observed(owner, leg.id, Phase::Ended, why)?;
                let cause = match detail {
                    Some("busy") => mm::Finish::Declined,
                    _ if why == Reason::Failed => mm::Finish::Failed,
                    _ => mm::Finish::Ended,
                };
                u.remote_finish = Some((leg.id, cause));
                if leg.hidden {
                    b.delete(owner, leg.id)?
                }
                d.group[index] = None;
                u.cancel_tones = Some(leg.id);
                if d.pending == Some(key) {
                    d.pending = None
                }
                if d.group.iter().all(Option::is_none) {
                    d.draining = true
                }
                d.volte_path = d.path(b);
                if let Some(left) = d
                    .target(b, &[Phase::Held])
                    .filter(|l| !l.manual && !d.draining)
                {
                    d.pending = Some(left.key)
                }
            }
            LegState::Failed if d.pending == Some(key) => {
                d.key_mut(key).ok_or(Error::Stale)?.control = None;
                d.pending = None;
            }
            LegState::Held if current == Phase::Active => {
                b.call_observed(owner, leg.id, Phase::Held, Reason::Accepted)?;
                d.volte_path = d.path(b);
                // An unsolicited Held may cross a local Drop. Its serial
                // still belongs to the later Ended, including on hidden calls.
                if !leg.closing {
                    d.key_mut(key).ok_or(Error::Stale)?.control = None;
                }
                u.cancel_tones = Some(leg.id);
                if detail == Some("manual") {
                    d.key_mut(key).ok_or(Error::Stale)?.manual = true;
                    if d.pending == Some(key) {
                        d.pending = None
                    }
                } else if d.group.iter().flatten().count() == 1 {
                    d.pending = Some(key)
                }
            }
            LegState::Active
                if matches!(current, Phase::Held | Phase::Waiting)
                    && !d.draining
                    && !leg.closing
                    && d.target(b, &[Phase::Active]).is_none() =>
            {
                b.call_observed(owner, leg.id, Phase::Active, Reason::Accepted)?;
                d.volte_path = Some(leg.id);
                d.key_mut(key).ok_or(Error::Stale)?.control = None;
                d.key_mut(key).ok_or(Error::Stale)?.manual = false;
                d.pending = None;
            }
            _ => return Ok(u),
        }
        u.audio_changed = true;
        Ok(u)
    }
    pub(super) fn finish_group(
        &mut self,
        b: &mut Backend,
        owner: Binding,
    ) -> Result<Update<'static>, Error> {
        let Some(d) = self
            .dialog
            .as_ref()
            .filter(|d| d.owner == owner && d.grouped())
        else {
            return Ok(Update::default());
        };
        b.reserve(
            d.group
                .iter()
                .flatten()
                .map(|l| 1 + usize::from(l.hidden))
                .sum(),
        )?;
        let mut u = Update::changed();
        u.cancel_tones = d.target(b, &[Phase::Active]).map(|l| l.id);
        // D18 walks multi_paths in insertion order. A recycled first
        // position can be younger than the surviving second leg.
        let mut retiring = d.group;
        retiring.sort_unstable_by_key(|l| l.map(|l| l.key.serial));
        for l in retiring.into_iter().flatten() {
            b.call_observed(owner, l.id, Phase::Ended, Reason::Failed)?;
            if l.hidden {
                b.delete(owner, l.id)?
            }
        }
        self.dialog = None;
        Ok(u)
    }
}
