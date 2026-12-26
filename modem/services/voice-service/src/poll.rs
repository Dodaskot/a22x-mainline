use super::*;
use cs::wire::Frame;

fn tone_refused(frame: Frame<'_>) -> bool {
    frame.command == 0x8001
        && matches!(frame.signal(), Ok(cs::wire::Signal::Tone(code)) if code != 0x8000)
}

/// One complete row already bounded and read by the radio owner.
#[derive(Clone, Copy)]
pub struct Row<'a> {
    pub sequence: u64,
    pub bytes: &'a [u8],
}
pub enum Poll<'a> {
    Rows(&'a [Row<'a>]),
    Missing,
    Transient,
}

/// Optional D18 adapter for a shared pair of *raw* CALLS sources. The owner
/// supplies independent SMS/USSD readers. Never dispatch the same rows here
/// and through a pre-routed Event::Cs.
pub trait PollSink {
    fn ussd_poll(&mut self) -> Result<(), Error>;
    fn radio_fault(&mut self);
    fn sms_reply(&mut self, owner: Binding, frame: Frame<'_>) -> bool;
    fn voice(&mut self, owner: Binding, result: Result<Update<'static>, Error>);
}

impl Lane {
    // A bare ring has no durable call identity. Merge repeated rings and
    // the first matching inventory in either order. Never request a read.
    fn blocked_ring(&mut self, other: (Binding, Id), f: Frame<'_>) -> Option<PeerCollision> {
        use a22x_telephony::backend::Direction;
        use cs::wire::Signal;
        let old = self.peer_ring.filter(|r| r.other == other);
        let (leg, note) = match f.signal().ok()? {
            Signal::Incoming if f.kind == 3 && old.is_none() => {
                (None, PeerCollision::CsRingBlocked)
            }
            Signal::List(rows) => {
                let mut ringing = rows.entries().iter().filter(|row| {
                    row.direction == Direction::Incoming && matches!(row.state, 5 | 6)
                });
                let Some(row) = ringing.next() else {
                    if rows.entries().is_empty() {
                        self.peer_ring = None;
                    }
                    return None;
                };
                if ringing.next().is_some() {
                    return None;
                }
                let leg = Some(row.ident);
                if old.is_some_and(|r| r.leg.is_none() || r.leg == leg) {
                    self.peer_ring = Some(PeerRing { other, leg });
                    return None;
                }
                (leg, PeerCollision::CsListBlocked)
            }
            Signal::Status { ident, code: 4 } if old.is_some_and(|r| r.leg == Some(ident)) => {
                self.peer_ring = None;
                return None;
            }
            _ => return None,
        };
        self.peer_ring = Some(PeerRing { other, leg });
        Some(note)
    }
}

impl Service {
    pub fn cursor(&self, owner: Binding) -> Result<Option<u64>, Error> {
        Ok(self.lane(owner)?.calls_floor)
    }
    /// Process complete rows once in file order. A malformed record cannot
    /// abandon later notifications. The owner separately fans out SMS/USSD.
    pub fn call_poll(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        now_ns: u64,
        poll: Poll<'_>,
        mut callback: impl FnMut(Result<Update<'static>, Error>),
    ) -> Result<usize, Error> {
        self.check(b, owner, now_ns)?;
        Ok(self.rows(owner, poll, |s, owner, frame| {
            callback(frame.and_then(|f| s.frame(b, owner, f, &mut |_| {})));
        }))
    }

    /// D18 polling order. A lost primary reader fences the first new batch.
    /// A secondary read error preserves its own sequence. A malformed record
    /// cannot suppress any later row. No I/O is performed by this adapter.
    pub fn poll_pair(
        &mut self,
        b: &mut Backend,
        now_ns: u64,
        primary: (Binding, Poll<'_>),
        secondary: (Binding, Poll<'_>),
        sink: &mut impl PollSink,
    ) -> Result<[usize; 2], Error> {
        let ((one, first), (two, second)) = (primary, secondary);
        if one.slot != Slot::One || two.slot != Slot::Two {
            return Err(Error::Stale);
        }
        let seed = self.check(b, one, now_ns)?.calls_floor.is_none();
        self.check(b, two, now_ns)?;
        if sink.ussd_poll().is_err() {
            sink.radio_fault();
        }
        let failed = !matches!(first, Poll::Rows(_));
        if failed {
            sink.radio_fault();
        }
        let mut route = |s: &mut Self, owner: Binding, frame: Result<Frame<'_>, Error>| {
            if let Ok(f) = frame {
                if owner.slot == Slot::Two {
                    if sink.sms_reply(owner, f) || f.command >> 8 != 2 {
                        return;
                    }
                } else if matches!(f.command, 0x0401 | 0x040a)
                    || (f.command == 0x8001 && matches!(f.data, [4, 1 | 10, _, _, _, ..]))
                {
                    sink.sms_reply(owner, f);
                    return;
                } else if tone_refused(f) && current(b).is_some_and(|(line, _)| line != owner) {
                    // D18 filters only class 02 on the primary reader while
                    // SIM2 owns the call. Keep the 8001 diagnostic on SIM1.
                    // It cannot complete an action or cancel SIM2's tone.
                    sink.voice(
                        owner,
                        Ok(Update {
                            tone_refused: true,
                            ..Update::default()
                        }),
                    );
                    return;
                }
            }
            sink.voice(owner, frame.and_then(|f| s.frame(b, owner, f, &mut |_| {})));
        };
        let first = self.rows(one, first, &mut route);
        if seed || failed {
            return Ok([first, 0]);
        }
        let second = match second {
            Poll::Missing | Poll::Transient => 0,
            rows => self.rows(two, rows, route),
        };
        Ok([first, second])
    }

    fn rows(
        &mut self,
        owner: Binding,
        poll: Poll<'_>,
        mut callback: impl FnMut(&mut Self, Binding, Result<Frame<'_>, Error>),
    ) -> usize {
        let floor = self.lanes[owner.slot as usize].calls_floor;
        let rows = match poll {
            Poll::Transient => return 0,
            Poll::Missing => {
                self.lanes[owner.slot as usize].calls_floor = None;
                return 0;
            }
            Poll::Rows(rows) => rows,
        };
        let Some(mut seq) = floor else {
            self.lanes[owner.slot as usize].calls_floor =
                Some(rows.iter().map(|r| r.sequence).max().unwrap_or(0));
            return 0;
        };
        let mut count = 0;
        for row in rows {
            if row.sequence <= seq {
                continue;
            }
            seq = row.sequence;
            self.lanes[owner.slot as usize].calls_floor = Some(seq);
            count += 1;
            callback(self, owner, Frame::new(seq, row.bytes));
        }
        count
    }

    /// Check the fresh owner gate and line immediately before handing the
    /// original CS decision to MM's journalled writer. The writer owns
    /// consumption of that decision and the exact callback, even on refusal.
    pub fn check_cs(&mut self, b: &Backend, now_ns: u64, intent: &cs::Intent) -> Result<(), Error> {
        let owner = match intent {
            cs::Intent::Read(read) => read.binding,
            cs::Intent::Manage(change) => change.binding,
            cs::Intent::Submit { binding, .. } => *binding,
            _ => return Err(Error::InvalidArgs),
        };
        self.check(b, owner, now_ns)?;
        if !self.available()
            || self.gate.ims_owns_voice
            || self.cs_busy(b, owner)
            || current(b).is_none()
        {
            return Err(Error::WrongState);
        }
        if let cs::Intent::Read(read) = intent {
            return self.cs.check_read(b, now_ns, read);
        }
        if let cs::Intent::Manage(cs::Change {
            operation: cs::Manage::Release(ident),
            ..
        }) = intent
        {
            if self.current_calls(b, owner)?.by_modem_id(*ident).is_none() {
                return Err(Error::Stale);
            }
        }
        self.cs.check_write(b, now_ns, intent)
    }

    pub(super) fn cs_busy(&self, b: &Backend, owner: Binding) -> bool {
        self.dialog.is_some()
            || self.candidate.is_some()
            || self
                .flight
                .is_some_and(|p| matches!(p.token.operation, Operation::Fallback(_)))
            || current(b).is_some_and(|(o, _)| o != owner)
    }

    /// A draft to an emergency number gives way to nobody, on either line.
    /// Its Start may be waiting right now, and must not be asked for twice.
    pub(super) fn emergency_draft(&self, b: &Backend) -> bool {
        current(b).is_some_and(|(_, id)| {
            b.object(id).is_ok_and(|o| {
                o.direction == a22x_telephony::backend::Direction::Outgoing
                    && matches!(o.state, Object::Call(Phase::Draft, _))
                    && emergency(b, o.owner, &o.number)
            })
        })
    }

    /// The only call that is not over, if it is a draft which no request,
    /// ticket or worker has touched. It has no leg on either line, so a
    /// caller on the other SIM must not be turned away because of it.
    pub(super) fn sole_draft(&self, b: &Backend) -> Option<(Binding, Id)> {
        let mut open = b
            .objects()
            .filter(|o| matches!(o.state, Object::Call(s, _) if s != Phase::Ended));
        let draft = open.next()?;
        let (line, id) = (draft.owner, draft.id);
        (open.next().is_none()
            && draft.direction == a22x_telephony::backend::Direction::Outgoing
            && matches!(draft.state, Object::Call(Phase::Draft, _))
            && b.line(line.slot).owner == line
            && b.unresolved().is_none()
            && self.dialog.is_none()
            && self.candidate.is_none()
            && self.flight.is_none()
            && self.fallback_live.is_none()
            && self.cs.uncertain().is_none()
            && !self.emergency_draft(b)
            && !self.pending(id)
            && !self.action_pending(id))
        .then_some((line, id))
    }

    /// The first ring on one line ends the untouched draft of the other.
    /// The checks are those of the ring itself, which presents the caller.
    fn yield_draft(
        &self,
        b: &mut Backend,
        owner: Binding,
        frame: Frame<'_>,
    ) -> Result<Option<Id>, Error> {
        if (frame.command, frame.kind) != (0x0202, 3)
            || !self.available()
            || self.gate.ims_owns_voice
            || !(b.line(owner.slot).state.registered()
                || owner.slot == Slot::Two
                    && b.line(owner.slot).state
                        == a22x_telephony::subscription::LineState::Searching)
        {
            return Ok(None);
        }
        let Some((line, id)) = self.sole_draft(b).filter(|(line, _)| *line != owner) else {
            return Ok(None);
        };
        // Without room for the caller the draft stays, as before.
        let next = self.lane(owner)?.inbound.checked_add(1);
        if next.is_none_or(|n| b.reserve_call_replacement(owner, n).is_err()) {
            return Ok(None);
        }
        b.refuse_draft(line, id)?;
        Ok(Some(id))
    }

    /// An unsent local draft has no physical leg to query for call waiting.
    /// Retire it only on a fresh indication from its own line. The narrow
    /// Searching exception in Backend::incoming_cs remains SIM2-only.
    fn retire_cs_mt_draft(
        &self,
        b: &mut Backend,
        owner: Binding,
        frame: Frame<'_>,
    ) -> Result<Option<Id>, Error> {
        if (frame.command, frame.kind) != (0x0202, 3)
            || owner.slot == Slot::One && !b.line(owner.slot).state.registered()
        {
            return Ok(None);
        }
        let Some((line, id)) = current(b) else {
            return Ok(None);
        };
        if line != owner || phase(b, id)? != Phase::Draft {
            return Ok(None);
        }
        if !self.available()
            || self.gate.ims_owns_voice
            || self.emergency_draft(b)
            || self.voice_lane(b, id)? != owner
            || self.current_calls(b, owner)?.multiple()
            || self.flight.is_some()
            || self.fallback_live.is_some()
            || self.cs.uncertain().is_some()
            || b.unresolved().is_some()
            || self.pending(id)
            || self.action_pending(id)
        {
            return Ok(None);
        }
        // Keep the terminated object for the ordinary MM state and removal
        // notifications. Reserve capacity for both events before changing it.
        b.reserve_call_replacement(owner, frame.sequence)?;
        b.refuse_draft(owner, id)?;
        Ok(Some(id))
    }

    pub(super) fn frame(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        f: Frame<'_>,
        on_roster: &mut dyn FnMut(cs::RosterEvent),
    ) -> Result<Update<'static>, Error> {
        let yielded = self.yield_draft(b, owner, f)?;
        let blocked = self.cs_busy(b, owner)
            || !matches!(f.command, 0x0200..=0x02ff | 0x8001)
            || owner.slot == Slot::Two && f.command != 0x0202 && current(b).is_none();
        // A 0208 verdict is informational only. D18 reports a refusal even
        // during IMS, without granting CS ownership or scheduling any write.
        if tone_refused(f)
            && (blocked || !self.available() || self.gate.ims_owns_voice)
            && current(b).is_none_or(|(line, _)| line == owner)
        {
            return Ok(Update {
                tone_refused: true,
                ..Update::default()
            });
        }
        if blocked {
            let mut u = Update::default();
            if self.available() {
                let hidden = current(b).is_some_and(|(line, _)| line.slot != owner.slot);
                u.missed = self.follow_circuit(owner, hidden, f);
                if let Some(other) = current(b).filter(|(line, _)| line.slot != owner.slot) {
                    u.peer_collision = self.lanes[owner.slot as usize].blocked_ring(other, f);
                    // The network repeats the ring and the list, so this line
                    // needs no copy of its caller to present it afterwards.
                    if u.peer_collision.is_some() && !self.withheld_blocked(b, owner) {
                        u.yielding = self.yielding_dial(b, owner);
                    }
                }
            }
            return Ok(u);
        }
        let sequence = self.lanes[owner.slot as usize].next()?;
        let frame = Frame { sequence, ..f };
        let retired = yielded.or(self.retire_cs_mt_draft(b, owner, frame)?);
        // The other conversation is over. This caller may have left before it.
        let missed = self.follow_circuit(owner, false, f);
        let mut update = self.cs_input_with_roster(b, owner, cs::Event::Frame(frame), on_roster)?;
        // Its own object exists from the first ring, before the announcement.
        let rings = matches!(f.signal(), Ok(cs::wire::Signal::Incoming))
            && current(b).is_some_and(|(line, id)| {
                line == owner
                    && b.object(id)
                        .is_ok_and(|o| matches!(o.state, Object::Call(Phase::Incoming, _)))
            });
        if rings || update.announce.iter().any(Option::is_some) {
            self.present_circuit(owner);
        }
        update.missed = missed;
        if let Some(id) = retired {
            // A single Incoming follows the local termination. Both recipients
            // see the same order as the backend's State and Added changes.
            update.cs_transitions[1] = update.cs_transitions[0];
            update.cs_transitions[0] = Some(cs::Transition {
                id,
                before: Some(Phase::Draft),
                after: Phase::Ended,
            });
        }
        Ok(update)
    }

    pub(super) fn cs_input(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        e: cs::Event<'_>,
    ) -> Result<Update<'static>, Error> {
        self.cs_input_with_roster(b, owner, e, &mut |_| {})
    }

    fn cs_input_with_roster(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        e: cs::Event<'_>,
        on_roster: &mut dyn FnMut(cs::RosterEvent),
    ) -> Result<Update<'static>, Error> {
        self.gate_cs();
        let before = (self.cs.closing(), self.cs.switching(), self.cs.can_hold());
        let active = self.cs.active();
        let expired = self.cs.expired_change();
        let update = self
            .cs
            .observe_with_roster(b, owner, self.now, e, on_roster)?;
        let mut u = Update::from_cs(update);
        u.audio_changed |= before != (self.cs.closing(), self.cs.switching(), self.cs.can_hold());
        // D18 cs_action_expired refreshes capabilities even when an earlier
        // inventory is outstanding. Keep the uncertain action's write fence.
        u.audio_changed |= expired != self.cs.expired_change();
        if active != self.cs.active() {
            u.cancel_tones = active.map(|p| p.1)
        }
        if self
            .fallback_live
            .is_some_and(|(_, id)| matches!(phase(b, id), Err(_) | Ok(Phase::Ended)))
        {
            self.fallback_live = None
        }
        Ok(u)
    }
}
