//! A second outgoing call of the same line, inside its IMS group.
//!
//! The draft is a local object. Start hands the number to the worker, which
//! puts the current conversation on hold before the INVITE leaves. The worker
//! reports every later step under the key of the new leg. Until that key is
//! known the draft is held here, and only one can exist.
use super::*;
use a22x_telephony::backend::Direction;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Adding {
    pub id: Id,
    /// MM serial of the written dial.
    pub serial: Option<u64>,
}

impl Service {
    /// Whether this line can take one more outgoing call right now: exactly
    /// one settled conversation, a confirmed group worker and no other action.
    pub fn can_add_call(&self, b: &Backend, owner: Binding) -> bool {
        let Some(d) = self.dialog.as_ref().filter(|d| d.owner == owner) else {
            return false;
        };
        let mut legs = d.group.iter().flatten();
        let (Some(leg), None) = (legs.next(), legs.next()) else {
            return false;
        };
        d.adding.is_none()
            && !leg.member
            && self.can_hold(b, leg.id)
            && self.can_issue(b).is_ok()
            && self.lane(owner).is_ok_and(|l| l.usable && !l.busy_due)
            && b.line(owner.slot).state.registered()
    }

    /// The unstarted draft of a second call. It is not the current call.
    pub fn is_added_draft(&self, owner: Binding, id: Id) -> bool {
        self.dialog
            .as_ref()
            .is_some_and(|d| d.owner == owner && d.adding == Some(Adding { id, serial: None }))
    }

    pub fn is_group_leg(&self, owner: Binding, id: Id) -> bool {
        self.dialog
            .as_ref()
            .is_some_and(|d| d.owner == owner && d.leg(id).is_some())
    }

    pub(super) fn create_added(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        serial: u64,
        raw: &str,
    ) -> Result<Update<'static>, Error> {
        let number = cs::wire::normalize(raw)?;
        // Emergency numbers need their own bearer and never share a group.
        // Not the longer list of the line: those are dialed like any other
        // number, and a refusal here would leave no way to call them.
        if !self.can_add_call(b, owner) || cs::wire::emergency(&number, card(b, owner)) {
            return Err(Error::WrongState);
        }
        let id = b.second_draft(owner, number)?;
        self.dialog.as_mut().ok_or(Error::Stale)?.adding = Some(Adding { id, serial: None });
        Ok(Update {
            created: Some(id),
            announce: [Some(id), None],
            audio_changed: true,
            ..Update::done(owner, serial)
        })
    }

    /// Requests for the draft or for a dial without a reported leg.
    pub(super) fn request_added<'a>(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        serial: u64,
        req: cs::Request<'a>,
    ) -> Result<Option<Update<'a>>, Error> {
        use cs::Request::*;
        let Some(add) = self.dialog.as_ref().and_then(|d| d.adding) else {
            return Ok(None);
        };
        let draft = add.serial.is_none();
        match req {
            Start(id) if id == add.id && draft => {
                self.can_issue(b)?;
                if !self.addition_ready(b, owner, id) {
                    // Nothing was written. The conversation is untouched.
                    self.drop_draft(b, owner, Reason::Failed)?;
                    return Err(Error::WrongState);
                }
                let token = self.token(owner, serial, Operation::Add { id })?;
                Ok(Some(self.issue(token, false)))
            }
            Hangup(id) | Delete(id) if id == add.id && draft => {
                self.can_issue(b)?;
                b.reserve(1 + usize::from(matches!(req, Delete(_))))?;
                self.drop_draft(b, owner, Reason::Ended)?;
                if matches!(req, Delete(_)) {
                    b.delete(owner, id)?;
                }
                Ok(Some(Update {
                    audio_changed: true,
                    ..Update::done(owner, serial)
                }))
            }
            // The worker has not named the leg yet. It does so at once.
            Hangup(id) | Delete(id) if id == add.id => Err(Error::InProgress),
            HangupAll if draft => {
                self.drop_draft(b, owner, Reason::Ended)?;
                Ok(None)
            }
            HangupAll => Err(Error::InProgress),
            _ => Ok(None),
        }
    }

    pub(super) fn addition_ready(&self, b: &Backend, owner: Binding, id: Id) -> bool {
        self.dialog.as_ref().is_some_and(|d| {
            let mut legs = d.group.iter().flatten();
            let one = legs.next().filter(|_| legs.next().is_none());
            d.owner == owner
                && d.adding == Some(Adding { id, serial: None })
                && one.is_some_and(|leg| self.can_hold(b, leg.id))
        }) && self.lane(owner).is_ok_and(|l| l.usable)
            && phase(b, id) == Ok(Phase::Draft)
            && self.visible(b, owner, id)
    }

    /// The unwritten dial of exactly this token and draft.
    pub(super) fn addition_reserved(&self, token: Token) -> bool {
        let Operation::Add { id } = token.operation else {
            return false;
        };
        self.flight
            .is_some_and(|p| p.token == token && !p.taken && !p.uncertain)
            && self.dialog.as_ref().is_some_and(|d| {
                d.owner == token.binding && d.adding == Some(Adding { id, serial: None })
            })
    }

    /// Release a draft that never left this process.
    pub(super) fn drop_draft(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        reason: Reason,
    ) -> Result<bool, Error> {
        let Some(d) = self.dialog.as_mut().filter(|d| d.owner == owner) else {
            return Ok(false);
        };
        let Some(add) = d.adding.filter(|a| a.serial.is_none()) else {
            return Ok(false);
        };
        b.call_observed(owner, add.id, Phase::Ended, reason)?;
        d.adding = None;
        Ok(true)
    }

    /// The dial was written, or definitely was not.
    pub(super) fn added_written(
        &mut self,
        b: &mut Backend,
        token: Token,
        accepted: bool,
        u: &mut Update<'_>,
    ) -> Result<(), Error> {
        let Operation::Add { id } = token.operation else {
            return Err(Error::Protocol);
        };
        if !accepted {
            self.drop_draft(b, token.binding, Reason::Failed)?;
            u.audio_changed = true;
            return Ok(());
        }
        let Some(d) = self
            .dialog
            .as_mut()
            .filter(|d| d.owner == token.binding && d.adding == Some(Adding { id, serial: None }))
        else {
            return Ok(());
        };
        b.second_started(token.binding, id)?;
        d.adding = Some(Adding {
            id,
            serial: Some(token.serial),
        });
        // Digits of the old conversation must not reach the new one.
        u.cancel_tones = d.target(b, &[Phase::Active]).map(|l| l.id);
        u.audio_changed = true;
        Ok(())
    }

    /// The object of a worker report that answers the written dial.
    pub(super) fn added_target(&self, owner: Binding, serial: Option<u64>) -> Option<Id> {
        let d = self.dialog.as_ref().filter(|d| d.owner == owner)?;
        d.adding
            .filter(|a| a.serial.is_some() && a.serial == serial)
            .map(|a| a.id)
    }

    /// The worker reserved no leg. The conversation never changed.
    pub(super) fn added_refused(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        serial: Option<u64>,
    ) -> Result<Update<'static>, Error> {
        if self.join_refused(owner, serial) {
            return Ok(Update::changed());
        }
        let Some(id) = self.added_target(owner, serial) else {
            return Ok(Update::default());
        };
        b.call_observed(owner, id, Phase::Ended, Reason::Failed)?;
        self.dialog.as_mut().ok_or(Error::Stale)?.adding = None;
        Ok(Update {
            remote_finish: Some((id, mm::Finish::Failed)),
            ..Update::changed()
        })
    }

    /// Every end of the group also ends a call it never reported.
    pub(super) fn end_added(&mut self, b: &mut Backend, owner: Binding) -> Result<(), Error> {
        if let Some(add) = self
            .dialog
            .as_mut()
            .filter(|d| d.owner == owner)
            .and_then(|d| d.adding.take())
        {
            b.call_observed(owner, add.id, Phase::Ended, Reason::Failed)?;
        }
        Ok(())
    }
}

/// How the network ended a call that this side placed and nobody answered.
pub(super) fn unanswered(
    b: &Backend,
    id: Id,
    current: Phase,
    detail: Option<&str>,
) -> Result<Option<Reason>, Error> {
    let placed = b.object(id)?.direction == Direction::Outgoing
        && matches!(current, Phase::Dialing | Phase::Alerting);
    Ok((placed && matches!(detail, Some("busy" | "declined"))).then_some(Reason::Declined))
}
