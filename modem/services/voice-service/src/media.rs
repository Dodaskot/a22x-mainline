use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MediaBatch {
    #[default]
    Empty,
    One([audio::Call; 1]),
    Two([audio::Call; 2]),
}
impl MediaBatch {
    fn slice(&self) -> &[audio::Call] {
        match self {
            Self::Empty => &[],
            Self::One(items) => items,
            Self::Two(items) => items,
        }
    }
    fn push(&mut self, call: audio::Call) -> Result<(), Error> {
        *self = match self {
            Self::Empty => Self::One([call]),
            Self::One([first]) => Self::Two([*first, call]),
            Self::Two(_) => return Err(Error::Protocol),
        };
        Ok(())
    }
}

/// A full, ordered batch. Apply once after a group update to avoid toggling
/// the shared media lease halfway through an active/held swap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioSnapshot {
    pub owner: Option<Binding>,
    list: MediaBatch,
    volte_path: Option<Id>,
    cs_action: bool,
    cs_closing: bool,
    multi_pending: Option<Id>,
    multi_closing: bool,
    multi_draining: bool,
}
impl AudioSnapshot {
    /// Use from the ordered roster callback before any survivor release.
    /// A successful empty inventory clears this binding's previous audio.
    pub fn from_cs(batch: cs::CsAudio) -> Result<Self, Error> {
        let mut list = MediaBatch::Empty;
        for (id, phase) in batch.calls.into_iter().flatten() {
            list.push(audio::Call {
                id,
                phase: audio::Phase::try_from(phase.mm())?,
                bearer: audio::Bearer::Cs,
                closing: false,
            })?;
        }
        Ok(Self {
            owner: Some(batch.binding),
            list,
            volte_path: None,
            cs_action: batch.switching,
            cs_closing: batch.closing,
            multi_pending: None,
            multi_closing: false,
            multi_draining: false,
        })
    }

    pub fn calls(&self) -> audio::Calls<'_> {
        audio::Calls {
            list: self.list.slice(),
            volte_path: self.volte_path,
            cs_action: self.cs_action,
            cs_closing: self.cs_closing,
            multi_pending: self.multi_pending,
            multi_closing: self.multi_closing,
            multi_draining: self.multi_draining,
        }
    }

    pub fn event(&self) -> audio::Event<'_> {
        audio::Event::Calls(self.calls())
    }

    pub fn apply(
        &self,
        state: &mut audio::State,
        owner: Binding,
        now_ns: u64,
    ) -> Result<audio::Update, Error> {
        if self.owner.is_some_and(|o| o != owner) {
            return Err(Error::Stale);
        }
        state.observe(owner, now_ns, self.event())
    }
}

impl Service {
    /// Full MM media roster, including the handoff guard formerly added by
    /// the CS-only adapter. Compare the entire value between turns. Refresh
    /// after every handoff, even if the published call state did not change.
    pub fn audio_roster(&self, b: &Backend) -> Result<AudioSnapshot, Error> {
        let mut batch = self.audio_snapshot(b)?;
        let calls = batch.list.slice();
        if let Some(owner) = batch.owner {
            self.lane(owner)?;
            if b.line(owner.slot).owner != owner {
                return Err(Error::Stale);
            }
        }
        if let Some(ticket) = b.unresolved() {
            batch.cs_action |= calls.iter().any(|c| c.id == ticket.object());
        }
        if let Some(p) = self.flight {
            // The MM adapter uses cs_action as the unresolved-write guard.
            // Keep it for IMS controls with no backend ticket, too. Never
            // fabricate a closing leg or a confirmed waiting-call answer.
            // A Busy on the other line has no affected media object.
            batch.cs_action |= calls.iter().any(|call| p.affected.contains(&Some(call.id)));
            // A disputed IMS group write can already have switched media.
            // Stop the affected active leg's queue even if the consumer
            // coalesced the cancel_tones notification before this roster.
            // Never infer that a waiting participant has been accepted.
            if p.uncertain
                && matches!(
                    p.token.operation,
                    Operation::Multi { .. } | Operation::DropAll
                )
                && batch.multi_pending.is_none()
            {
                batch.multi_pending = calls
                    .iter()
                    .find(|call| {
                        call.bearer == audio::Bearer::MultiIms
                            && call.phase == audio::Phase::Active
                            && p.affected.contains(&Some(call.id))
                    })
                    .map(|call| call.id);
            }
        }
        Ok(batch)
    }

    pub fn audio_snapshot(&self, b: &Backend) -> Result<AudioSnapshot, Error> {
        let dialog = self.dialog.as_ref();
        let mut owner = dialog.map(|d| d.owner);
        let mut list = MediaBatch::Empty;
        for o in b.objects() {
            let Object::Call(s, _) = o.state else {
                continue;
            };
            if s == Phase::Ended || !self.visible(b, o.owner, o.id) {
                continue;
            }
            if owner.is_some_and(|line| line != o.owner) {
                return Err(Error::Protocol);
            }
            owner = Some(o.owner);
            let d = dialog.filter(|d| d.owns(o.id));
            let (bearer, closing) = if let Some(leg) = d.and_then(|d| d.leg(o.id)) {
                (audio::Bearer::MultiIms, leg.closing)
            } else if d.is_some() {
                (audio::Bearer::Ims, self.closing())
            } else {
                (audio::Bearer::Cs, false)
            };
            list.push(audio::Call {
                id: o.id,
                phase: audio::Phase::try_from(s.mm())?,
                bearer,
                closing,
            })?;
        }
        Ok(AudioSnapshot {
            owner,
            list,
            volte_path: dialog
                .and_then(|d| d.volte_path.filter(|&id| self.visible(b, d.owner, id))),
            cs_action: self.cs.switching(),
            cs_closing: self.cs.closing(),
            multi_pending: dialog.and_then(|d| d.key(d.pending?)).map(|l| l.id),
            multi_closing: dialog.is_some_and(|d| d.group.iter().flatten().any(|l| l.closing)),
            multi_draining: dialog.is_some_and(|d| d.draining),
        })
    }

    pub(super) fn tone_allowed(&self, b: &Backend, owner: Binding, call: Id) -> Result<(), Error> {
        if !self.available() || self.active(b) != Some((owner, call)) {
            return Err(Error::WrongState);
        }
        // A confirmed drop marks just its target. The surviving active
        // leg keeps its keypad only while it still owns the media path.
        let ims_blocked = self.dialog.as_ref().is_some_and(|d| {
            d.draining
                || (d.grouped()
                    && (d.owner != owner
                        || d.volte_path != Some(call)
                        || d.leg(call).is_none_or(|leg| leg.closing)))
        });
        if self.flight.is_some()
            || self.cs.uncertain().is_some()
            || self.switching()
            || self.cs.closing()
            || ims_blocked
        {
            return Err(Error::InProgress);
        }
        Ok(())
    }
    /// Audio owns tone validation, queueing, the on/gap timers and the reply.
    pub fn send_tone(
        &mut self,
        b: &Backend,
        state: &mut audio::State,
        now_ns: u64,
        intent: Intent<'_>,
    ) -> Result<audio::Update, Error> {
        let Intent::Tone {
            binding,
            serial,
            call,
            tones,
        } = intent
        else {
            return Err(Error::InvalidArgs);
        };
        self.check(b, binding, now_ns)?;
        if serial != self.last_serial {
            return Err(Error::Stale);
        }
        self.tone_allowed(b, binding, call)?;
        state.prepare(
            binding,
            serial,
            now_ns,
            audio::Request::SendDtmf { call, tones },
        )
    }
}
