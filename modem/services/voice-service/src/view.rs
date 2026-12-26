//! Read-only MM state. The worker identity is captured by the owner at spawn,
//! independently of registration refreshes. An epoch cannot be retrofitted to
//! an existing dialog or re-used after an interrupt.
use super::*;
use a22x_telephony::backend::Direction;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MmFinish {
    pub binding: Binding,
    pub id: Id,
    pub worker_epoch: u64,
    pub key: Option<LegKey>,
    pub serial: Option<u64>,
    pub finish: mm::Finish,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct View {
    pub binding: Binding,
    pub id: Id,
    pub state: Phase,
    pub reason: Reason,
    pub mm_finish: Option<MmFinish>,
}

impl Service {
    /// Bind an incoming worker callback before queueing it. Use this only
    /// for the worker's single incoming dialog, never for a grouped leg.
    /// Pass the returned value unchanged to observe_worker.
    pub fn incoming_target(
        &self,
        owner: Binding,
        worker_epoch: u64,
        n: &ims::Notice,
    ) -> Result<Option<Id>, Error> {
        let lane = self.lane(owner)?;
        if n.binding != owner || lane.stopped || lane.worker_epoch != Some(worker_epoch) {
            return Err(Error::Stale);
        }
        match n.kind {
            ims::NoticeKind::Voice(EventKind::Incoming(_)) => Ok(None),
            ims::NoticeKind::Voice(EventKind::Active | EventKind::Ended(_)) => {
                if let Some(end) = lane.ending.filter(|e| e.dial.is_none()) {
                    return Ok(end.id);
                }
                if (lane.busy_due || self.unrefused(owner))
                    && matches!(n.kind, ims::NoticeKind::Voice(EventKind::Ended(_)))
                {
                    return Ok(None);
                }
                self.dialog
                    .as_ref()
                    .filter(|d| d.owner == owner && d.dial.is_none() && !d.grouped())
                    .map(|d| Some(d.primary))
                    .ok_or(Error::Stale)
            }
            _ => Err(Error::InvalidArgs),
        }
    }

    /// Consume the incoming worker's CallAdded effect once, just before
    /// publication. Backend::Added already supplies the object and Calls list.
    /// A delayed effect cannot announce a removed, retired or ended call.
    pub fn take_worker_announcement(
        &self,
        b: &Backend,
        owner: Binding,
        worker_epoch: u64,
        update: &mut Update<'_>,
    ) -> Result<Option<Id>, Error> {
        let lane = self.lane(owner)?;
        if lane.stopped
            || lane.worker_epoch != Some(worker_epoch)
            || b.line(owner.slot).owner != owner
        {
            return Err(Error::Stale);
        }
        let Some(slot) = update.announce.iter_mut().find(|id| id.is_some()) else {
            return Ok(None);
        };
        let id = slot.ok_or(Error::Stale)?;
        if !self
            .dialog
            .as_ref()
            .is_some_and(|d| d.owner == owner && d.owns(id))
            || !self.visible(b, owner, id)
            || b.object(id)?.direction != Direction::Incoming
            || phase(b, id)? == Phase::Ended
        {
            return Err(Error::Stale);
        }
        Ok(slot.take())
    }

    /// Fetch current public state, including the original worker cause even
    /// after publishing other calls. Hidden and deleted paths never resolve.
    pub fn view(&self, b: &Backend, owner: Binding, id: Id) -> Result<View, Error> {
        let lane = self.lane(owner)?;
        if !self.visible(b, owner, id) {
            return Err(Error::NotFound);
        }
        let Object::Call(state, mut reason) = b.object(id)?.state else {
            return Err(Error::InvalidArgs);
        };
        let mm_finish = self.finishes.iter().copied().find(|f| {
            state == Phase::Ended
                && f.binding == owner
                && f.id == id
                && Some(f.worker_epoch) == lane.worker_epoch
        });
        if reason == Reason::Ended && mm_finish.is_some_and(|f| f.finish == mm::Finish::Declined) {
            reason = Reason::Declined;
        }
        Ok(View {
            binding: owner,
            id,
            state,
            reason,
            mm_finish,
        })
    }

    /// Nothing of this line waits for a worker any more. A call of the other
    /// line has a worker of its own and is no reason to refuse one here.
    fn worker_idle(&self, b: &Backend, owner: Binding) -> bool {
        self.dialog.as_ref().is_none_or(|d| d.owner != owner)
            && self.flight.is_none_or(|p| p.token.binding != owner)
            && self.candidate.is_none_or(|c| c.binding != owner)
            && self.fallback_live.is_none_or(|(line, _)| line != owner)
            && b.unresolved().is_none_or(|t| t.owner() != owner)
            && !b.objects().any(|o| {
                o.owner == owner
                    && matches!(o.state, Object::Call(state, _) if state != Phase::Ended)
            })
    }

    /// Use for every notice of one worker, starting at Publish(Ready).
    /// Capture target at attribution time, never by looking up the current
    /// call after dequeue. A terminal notice needs the exact original Id.
    /// An automatic rejection has no object. A local hangup can only clear
    /// its own latch, never revise a published reason.
    pub fn observe_worker(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        now_ns: u64,
        worker_epoch: u64,
        target: Option<Id>,
        n: &ims::Notice,
    ) -> Result<Update<'static>, Error> {
        let lane = self.lane(owner)?;
        if n.binding != owner || worker_epoch == 0 {
            return Err(Error::Stale);
        }
        let ready = matches!(n.kind, ims::NoticeKind::Publish(EventKind::Ready));
        let unkeyed = target.is_none() && n.serial.is_none() && n.operation.is_none();
        match lane.worker_epoch {
            None if !lane.stopped && ready && !lane.ready && target.is_none() => (),
            Some(epoch) if !lane.stopped && epoch == worker_epoch && !ready => (),
            Some(epoch)
                // Its process is gone, however it went and whatever call it
                // had. Refused here, a line stayed without IMS for good on
                // 25.12.2026, and each turn of both lines failed with it.
                if lane.reaped
                    && lane.stopped
                    && ready
                    && unkeyed
                    && worker_epoch > epoch
                    && self.worker_idle(b, owner) => {}
            _ => return Err(Error::Stale),
        }
        let reaped =
            unkeyed && matches!(n.kind, ims::NoticeKind::Withdraw(EventKind::Exited { .. }));
        let mut key = None;
        let mut correlated = None;
        if let ims::NoticeKind::Voice(e) = &n.kind {
            if n.operation.is_some() {
                return Err(Error::Stale);
            }
            match e {
                EventKind::Incoming(_) | EventKind::Active => {
                    if self.incoming_target(owner, worker_epoch, n)? != target {
                        return Err(Error::Stale);
                    }
                }
                EventKind::Leg { .. } | EventKind::MultiRefused(_) | EventKind::MultiDone
                    if target.is_some() =>
                {
                    if self.group_target(owner, worker_epoch, n)? != target {
                        return Err(Error::Stale);
                    }
                }
                EventKind::Outgoing { dial, .. } if target.is_some() => {
                    let id = target.ok_or(Error::Stale)?;
                    if !self.outgoing_matches(owner, id, *dial, lane) {
                        return Err(Error::Stale);
                    }
                }
                _ => (),
            }
            if matches!(
                e,
                EventKind::Ended(_)
                    | EventKind::Outgoing {
                        event: CallEvent::Ended(_),
                        ..
                    }
                    | EventKind::Leg {
                        state: LegState::Ended,
                        ..
                    }
            ) && !matches!(e, EventKind::Leg { key, .. } if key.position == group::FOCUS)
            {
                if let Some(end) = lane.ending {
                    if end.id != target {
                        return Err(Error::Stale);
                    }
                } else if (lane.busy_due || self.unrefused(owner))
                    && matches!(e, EventKind::Ended(_))
                {
                    if target.is_some() {
                        return Err(Error::Stale);
                    }
                } else {
                    let id = target.ok_or(Error::Stale)?;
                    key = self.terminal_key(b, owner, id, n.serial, e)?;
                    correlated = Some(id);
                }
            }
        }
        self.check(b, owner, now_ns)?;
        if ready {
            let current = &mut self.lanes[owner.slot as usize];
            if current.stopped {
                // A new worker has its own leg and group command sequences.
                // Keep the line's CS floor, incoming sequence and old objects.
                current.stopped = false;
                current.reaped = false;
                current.enable_issued = false;
                current.enable_serial = None;
                current.last_leg = 0;
            }
            current.worker_epoch = Some(worker_epoch);
        }
        let confirmed = self.flight.is_none_or(|p| {
            !p.affected.contains(&correlated)
                // A prepared group operation reserves both objects. Until
                // it is taken, an exact terminal report for either leg still
                // belongs to the worker, including a prior Drop's result.
                || (key.is_some()
                    && !p.taken
                    && !p.uncertain
                    && matches!(p.token.operation, Operation::Multi { .. } | Operation::Join { .. } | Operation::DropAll))
                || (p.answering && !p.uncertain && now_ns < p.token.deadline_ns)
        });
        let mut update = self.notice(b, n)?;
        if reaped {
            self.lanes[owner.slot as usize].reaped = true;
        }
        if let Some((id, finish)) = update.remote_finish {
            if confirmed
                && correlated == Some(id)
                && self.visible(b, owner, id)
                && phase(b, id)? == Phase::Ended
            {
                // Prune paths deleted by the backend owner too. Each remaining
                // entry has a distinct retained object, bounded by MAX_OBJECTS.
                self.finishes
                    .retain(|f| b.object(f.id).is_ok_and(|o| o.owner == f.binding));
                if !self.finishes.iter().any(|f| f.id == id) {
                    let cause = MmFinish {
                        binding: owner,
                        id,
                        worker_epoch,
                        key,
                        serial: n.serial,
                        finish,
                    };
                    // Pin the same cause to the terminal MM signal now.
                    // Delete may clear the retained view before publication.
                    if finish == mm::Finish::Declined {
                        b.record_ims_decline(owner, id);
                    }
                    self.finishes.push(cause);
                    update.mm_finish = Some(cause);
                }
            }
        }
        Ok(update)
    }

    // A queued pre-INVITE proposal can still receive progress for the
    // original dial. It must not be revoked by a different object's event.
    fn outgoing_matches(&self, owner: Binding, id: Id, dial: u64, lane: Lane) -> bool {
        if let Some(end) = lane.ending {
            return end.id == Some(id) && end.dial == Some(dial);
        }
        if let Some(d) = &self.dialog {
            return d.owner == owner && d.primary == id && d.dial == Some(dial);
        }
        self.candidate
            .or_else(|| {
                self.flight.and_then(|p| match p.token.operation {
                    Operation::Fallback(c) if !p.taken => Some(c),
                    _ => None,
                })
            })
            .is_some_and(|c| c.binding == owner && c.id == id && c.serial == dial)
    }

    fn terminal_key(
        &self,
        b: &Backend,
        owner: Binding,
        id: Id,
        serial: Option<u64>,
        event: &EventKind,
    ) -> Result<Option<LegKey>, Error> {
        let o = b.object(id)?;
        if o.owner != owner {
            return Err(Error::Stale);
        }
        let state = phase(b, id)?;
        let d = self
            .dialog
            .as_ref()
            .filter(|d| d.owner == owner && d.owns(id))
            .ok_or(Error::Stale)?;
        let (key, expected) = match event {
            EventKind::Leg { key, .. }
                if matches!(
                    state,
                    Phase::Active | Phase::Held | Phase::Waiting | Phase::Dialing | Phase::Alerting
                ) =>
            {
                let leg = d.key(*key).filter(|l| l.id == id).ok_or(Error::Stale)?;
                (Some(*key), leg.control)
            }
            EventKind::Outgoing { dial, .. }
                if !d.grouped()
                    && d.dial == Some(*dial)
                    && o.direction == Direction::Outgoing
                    && matches!(state, Phase::Dialing | Phase::Alerting | Phase::Active) =>
            {
                (None, d.dial)
            }
            EventKind::Ended(_)
                if !d.grouped()
                    && d.dial.is_none()
                    && o.direction == Direction::Incoming
                    && matches!(state, Phase::Incoming | Phase::Active) =>
            {
                let answer = self
                    .flight
                    .filter(|p| p.answering && p.affected.contains(&Some(id)));
                (None, answer.map(|p| p.token.serial))
            }
            _ => return Err(Error::Stale),
        };
        if serial.is_some() && serial != expected {
            return Err(Error::Stale);
        }
        Ok(key)
    }
}
