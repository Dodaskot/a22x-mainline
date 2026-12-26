//! A caller on one SIM while the other SIM is still calling somebody.
//! As on the phone's own Android with one radio for both SIMs: the attempt
//! nobody has answered gives way and the caller rings. A conversation, a held
//! call and an emergency call never give way. The caller stays with its worker
//! until the attempt is proven over, so there is never a second conversation.
use super::*;
use a22x_telephony::backend::Direction;

/// The unanswered call that has to be ended for a caller on the other line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Yielding {
    pub owner: Binding,
    pub id: Id,
}

#[derive(Clone, Copy)]
pub(super) struct Deferred {
    dial: Id,
    /// Forwarded, conference.
    marks: [bool; 2],
    refused: bool,
}

impl Service {
    fn open_gate(&self) -> bool {
        self.gate.present && self.gate.owns_bus_name && !self.gate.blocked
    }

    /// The only call that is not over, if it was sent on the other line, has
    /// no answer and nothing about it is being decided or is uncertain.
    pub(super) fn yielding_dial(&self, b: &Backend, caller: Binding) -> Option<Yielding> {
        let mut open = b
            .objects()
            .filter(|o| matches!(o.state, Object::Call(s, _) if s != Phase::Ended));
        let dial = open.next()?;
        let (owner, id) = (dial.owner, dial.id);
        (open.next().is_none()
            && owner.slot != caller.slot
            && dial.direction == Direction::Outgoing
            && matches!(
                dial.state,
                Object::Call(Phase::Dialing | Phase::Alerting, _)
            )
            && !emergency(b, owner, &dial.number)
            && self.open_gate()
            && self.lane(owner).is_ok_and(|l| !l.stopped)
            && b.line(owner.slot).owner == owner
            && b.unresolved().is_none()
            && self.flight.is_none()
            && self.candidate.is_none()
            && self.fallback_live.is_none()
            && self.cs.uncertain().is_none()
            && self
                .dialog
                .as_ref()
                .is_none_or(|d| d.owner == owner && d.primary == id && !d.grouped() && !d.active))
        .then_some(Yielding { owner, id })
    }

    pub(super) fn defer_worker(
        &mut self,
        owner: Binding,
        dial: Yielding,
        number: String,
        marks: [bool; 2],
    ) -> Update<'static> {
        self.withhold_worker(owner, number);
        self.lanes[owner.slot as usize].deferred = Some(Deferred {
            dial: dial.id,
            marks,
            refused: false,
        });
        Update {
            yielding: Some(dial),
            ..Update::default()
        }
    }

    /// True while this line's caller waits for the other line.
    pub fn defers(&self, owner: Binding) -> bool {
        self.lane(owner).is_ok_and(|l| l.deferred.is_some())
    }

    /// The attempt could not be ended. Its caller hears Busy at the next ask.
    pub fn refuse_deferred(&mut self, dial: Yielding) {
        for l in self.lanes.iter_mut() {
            if let Some(d) = l.deferred.as_mut().filter(|d| d.dial == dial.id) {
                d.refused = true;
            }
        }
    }

    /// Ask once per turn, after the ordered events of both lines. The caller
    /// rings as soon as nothing else is open. If the other side answered
    /// first, or the end of the attempt is uncertain, the caller gets the one
    /// Busy of a caller during a conversation.
    pub fn settle_deferred(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        now_ns: u64,
    ) -> Result<Update<'static>, Error> {
        let lane = self.check(b, owner, now_ns)?;
        let Some(waits) = lane.deferred else {
            return Ok(Update::default());
        };
        let uncertain = self.flight.is_some_and(|p| p.uncertain) || self.cs.uncertain().is_some();
        let leaving = current(b).is_some_and(|(_, id)| id == waits.dial)
            && matches!(phase(b, waits.dial), Ok(Phase::Dialing | Phase::Alerting));
        if leaving && !uncertain && !waits.refused {
            return Ok(Update::default());
        }
        let free = current(b).is_none()
            && !uncertain
            && self.dialog.is_none()
            && self.flight.is_none()
            && self.candidate.is_none()
            && b.unresolved().is_none()
            && self.open_gate()
            && lane.registered
            && b.line(owner.slot).state.registered();
        let l = &mut self.lanes[owner.slot as usize];
        l.deferred = None;
        if !free {
            l.busy_due = true;
            return Ok(Update {
                automatic: Some(Automatic::Busy),
                ..Update::default()
            });
        }
        let sequence = l.next()?;
        let number = self.withheld_number(owner);
        let id = b.incoming(owner, sequence, number, None)?;
        self.dialog = Some(Dialog::new(owner, id, None));
        self.present_worker(owner);
        Ok(Update {
            forwarded: waits.marks[0].then_some(id),
            conference: waits.marks[1].then_some(id),
            announce: [Some(id), None],
            audio_changed: true,
            ..Update::default()
        })
    }
}
