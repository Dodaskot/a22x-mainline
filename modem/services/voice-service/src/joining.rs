//! Two calls of a line as one conversation at the operator's conference server.
//!
//! The worker calls the server and asks it to take over each call. Until the
//! server has answered for both, they stay two calls. A call that became a
//! member keeps its object: hold and return change all members together, and a
//! hangup takes only this one out. The dialog with the server itself has the
//! position 3 and no object.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Joining {
    /// The held call on which the user asked for it, and the MM serial.
    id: Id,
    serial: u64,
    /// Whose answer is still missing.
    open: [Option<LegKey>; 2],
}

impl Service {
    /// Whether this held call and the conversation can become one now. The
    /// owner knows whether the operator has a conference server at all.
    pub fn can_join(&self, b: &Backend, id: Id) -> bool {
        let Some(d) = &self.dialog else { return false };
        let [Some(one), Some(two)] = d.group else {
            return false;
        };
        let plain = |leg: Leg| !leg.member && !leg.hidden && !leg.closing && !leg.calling;
        let phases = [one, two].map(|leg| phase(b, leg.id));
        let emergency = |leg: Leg| {
            b.object(leg.id)
                .is_ok_and(|o| super::emergency(b, o.owner, &o.number))
        };
        plain(one)
            && plain(two)
            && !emergency(one)
            && !emergency(two)
            && d.adding.is_none()
            && d.focus.is_none()
            && phase(b, id) == Ok(Phase::Held)
            && phases.contains(&Ok(Phase::Active))
            && self.can_hold(b, id)
            && self.can_issue(b).is_ok()
            && self.lane(d.owner).is_ok_and(|l| l.usable)
    }

    /// The network is joining this call with the other one.
    pub fn joining(&self, id: Id) -> bool {
        self.dialog
            .as_ref()
            .is_some_and(|d| d.joining.is_some() && d.leg(id).is_some())
    }

    /// This call is part of the conference of the user.
    pub fn conference_member(&self, id: Id) -> bool {
        self.dialog
            .as_ref()
            .and_then(|d| d.leg(id))
            .is_some_and(|leg| leg.member)
    }

    pub(super) fn request_join(
        &mut self,
        b: &Backend,
        owner: Binding,
        serial: u64,
        id: Id,
    ) -> Result<Update<'static>, Error> {
        if self.voice_lane(b, id)? != owner {
            return Err(Error::InvalidArgs);
        }
        self.can_issue(b)?;
        if !self.can_join(b, id) {
            return Err(Error::WrongState);
        }
        let token = self.token(owner, serial, Operation::Join { id })?;
        Ok(self.issue(token, false))
    }

    /// Just before the write. The two calls are as they were at the request.
    pub(super) fn check_join(
        &self,
        b: &Backend,
        lane: Lane,
        t: Token,
        id: Id,
    ) -> Result<(), Error> {
        self.check_group_flight(t)?;
        let active = self
            .dialog
            .as_ref()
            .and_then(|d| d.target(b, &[Phase::Active]));
        if phase(b, id) != Ok(Phase::Held) || active.is_none() || !lane.multi || !lane.registered {
            return Err(Error::WrongState);
        }
        Ok(())
    }

    /// The call which an answer to the written request belongs to.
    pub(super) fn join_target(&self, owner: Binding, serial: Option<u64>) -> Option<Id> {
        let d = self.dialog.as_ref().filter(|d| d.owner == owner)?;
        d.joining
            .filter(|j| d.focus.is_none() && Some(j.serial) == serial)
            .map(|j| j.id)
    }

    /// The worker began nothing. Both calls are as they were.
    pub(super) fn join_refused(&mut self, owner: Binding, serial: Option<u64>) -> bool {
        let refused = self.join_target(owner, serial).is_some();
        if let Some(d) = self.dialog.as_mut().filter(|_| refused) {
            d.joining = None;
        }
        refused
    }

    /// Whom a report about the dialog with the server concerns: the request,
    /// or nobody in particular.
    pub(super) fn focus_target(
        &self,
        owner: Binding,
        key: LegKey,
        state: LegState,
        serial: Option<u64>,
    ) -> Result<Option<Id>, Error> {
        let d = self
            .dialog
            .as_ref()
            .filter(|d| d.owner == owner)
            .ok_or(Error::Stale)?;
        if d.focus == Some(key) {
            return serial.is_none().then_some(None).ok_or(Error::Stale);
        }
        let new = key.serial > self.lanes[owner.slot as usize].last_leg;
        self.join_target(owner, serial)
            .filter(|_| state == LegState::Dialing && new)
            .map(Some)
            .ok_or(Error::Stale)
    }

    pub(super) fn focus_event(&mut self, owner: Binding, key: LegKey, state: LegState) -> bool {
        let lane = &mut self.lanes[owner.slot as usize];
        let Some(d) = self.dialog.as_mut().filter(|d| d.owner == owner) else {
            return false;
        };
        match state {
            LegState::Dialing if d.focus.is_none() && d.joining.is_some() && !d.draining => {
                if key.serial <= lane.last_leg {
                    return false;
                }
                lane.last_leg = key.serial;
                d.focus = Some(key);
                true
            }
            LegState::Ended if d.focus == Some(key) => {
                d.focus = None;
                d.joining = None;
                true
            }
            _ => d.focus == Some(key),
        }
    }
}

impl Dialog {
    /// The worker has the request.
    pub(super) fn begin_join(&mut self, serial: u64, id: Id) {
        if self.leg(id).is_some() {
            self.joining = Some(Joining {
                id,
                serial,
                open: self.group.map(|leg| leg.map(|l| l.key)),
            });
        }
    }

    /// The server has answered for this call, or the call is over.
    pub(super) fn settle(&mut self, key: LegKey) {
        let Some(joining) = &mut self.joining else {
            return;
        };
        for open in &mut joining.open {
            open.take_if(|k| *k == key);
        }
        if joining.open.iter().all(Option::is_none) {
            self.joining = None;
        }
    }

    /// The one member which stands for all of them towards the audio.
    pub(super) fn speaker(&self) -> Option<Id> {
        let member = |id: &Id| self.leg(*id).is_some_and(|leg| leg.member);
        self.volte_path.filter(member).or_else(|| {
            let mut members = self.group.iter().flatten().filter(|leg| leg.member);
            members.next().map(|leg| leg.id)
        })
    }

    pub(super) fn joining_call(&self) -> Option<Id> {
        self.joining.map(|j| j.id)
    }
}
