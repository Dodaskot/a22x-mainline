//! A second outgoing call next to the one that is kept.
//!
//! The owner runs the INVITE transaction of the new call with its outgoing
//! engine. This state reserves the position, puts the current conversation on
//! hold first (3GPP TS 24.610 through a sendonly offer) and returns to it when
//! the new call does not connect. Nothing here sends the INVITE.
use super::{leg::Leg, timers::Offer, Action, Binding, Control, Error, Handoff, Key};
use super::{Phase, Result, State};

#[derive(Clone, Copy)]
pub(crate) struct Dialing {
    key: Key,
    /// The other call no longer has the audio.
    free: bool,
    placed: bool,
    cancelled: bool,
}

/// Progress of the reserved call, reported once each by its owner.
pub enum DialEvent {
    Alerting,
    /// The transaction is confirmed and its audio already runs.
    Connected(Handoff),
    /// Short cause without any network text.
    Ended(String),
}

impl State {
    pub(super) fn calling(&self, key: Key) -> bool {
        self.dialing.is_some_and(|d| d.key == key)
    }

    /// Reserve a position for a new outgoing call. A refusal has no call and
    /// is reported as "multi refused CAUSE". Otherwise "dialing" comes first.
    pub fn dial(&mut self, binding: Binding, now_ns: u64, io: &mut dyn Control) -> Result {
        self.input(binding, now_ns, io, Self::reserve_dial)
    }

    fn reserve_dial(&mut self, io: &mut dyn Control) -> Result {
        let refusal = if self.finished
            || self.dialing.is_some()
            || self.legs.len() != 1
            || self.conference.is_some()
        {
            Some("busy")
        } else if io.binding_loss() {
            Some("unavailable")
        } else if self.change.is_some() || self.retry.is_some() || self.choice.is_some() {
            Some("pending")
        } else {
            let leg = &self.legs[0];
            let settled = leg.awaiting_ack.is_none()
                && leg.refreshing.is_none()
                && !leg.pending_resume
                && !leg.local_stop
                && match leg.phase {
                    Phase::Active => self.playing == Some(leg.key),
                    Phase::Held => self.playing.is_none(),
                    _ => false,
                };
            (!settled).then_some("pending")
        };
        if let Some(cause) = refusal {
            io.line(&format!("multi refused {cause}"));
            return Ok(());
        }
        let key = self.key()?;
        let other = &self.legs[0];
        let current = (other.phase != Phase::Held).then_some(other.key);
        self.serial = key.serial;
        self.reserve(key, current, io)
    }

    /// Keep the place `key` for an outgoing call, after a hold of `current`.
    pub(super) fn reserve(
        &mut self,
        key: Key,
        current: Option<Key>,
        io: &mut dyn Control,
    ) -> Result {
        self.dialing = Some(Dialing {
            key,
            free: current.is_none(),
            placed: false,
            cancelled: false,
        });
        Self::event(io, key, "dialing", "");
        if let Some(current) = current {
            self.offer(current, Offer::Hold, Some(key), false, io)?;
        }
        Ok(())
    }

    /// True once, when the owner must place the reserved call.
    pub fn take_dial(&mut self) -> bool {
        match &mut self.dialing {
            Some(d) if d.free && !d.placed && !d.cancelled => {
                d.placed = true;
                true
            }
            _ => false,
        }
    }

    /// True once, when the owner must cancel or release the placed call.
    pub fn take_dial_cancel(&mut self) -> bool {
        match &mut self.dialing {
            Some(d) if d.cancelled && d.placed => {
                d.cancelled = false;
                true
            }
            _ => false,
        }
    }

    pub fn dial_event(
        &mut self,
        binding: Binding,
        now_ns: u64,
        event: DialEvent,
        io: &mut dyn Control,
    ) -> Result {
        let dial = self.dialing.filter(|d| d.placed).ok_or(Error::Stale)?;
        if self.starting.is_some() {
            return Err(Error::InProgress);
        }
        match event {
            DialEvent::Alerting => self.transition(binding, now_ns, io, |_, io| {
                Self::event(io, dial.key, "alerting", "");
                Ok(())
            }),
            DialEvent::Ended(cause) => self.transition(binding, now_ns, io, |state, io| {
                state.end_dial(&cause, io);
                state.recover(io)
            }),
            DialEvent::Connected(call) => {
                // Refuse before any change. The owner still has the call and
                // its audio, and has to release both.
                if self.playing.is_some() || self.fenced {
                    return Err(Error::WrongState);
                }
                let (leg, early) = Leg::primary(dial.key, call, now_ns, io)?;
                self.transition(binding, now_ns, io, |state, io| {
                    for (request, reply) in early {
                        state.remember(request.into(), reply.into());
                    }
                    state.dialing = None;
                    state.add(leg);
                    state.playing = Some(dial.key);
                    state.talking(dial.key, io)?;
                    state.conference_ready(dial.key, io)
                })
            }
        }
    }

    pub(super) fn end_dial(&mut self, cause: &str, io: &mut dyn Control) {
        if let Some(d) = self.dialing.take() {
            Self::event(io, d.key, "ended", cause);
            self.conference_refused(d.key);
        }
    }

    pub(super) fn dial_free(&mut self, key: Key) -> bool {
        let calling = self.calling(key);
        if let Some(d) = self.dialing.as_mut().filter(|_| calling) {
            d.free = true;
        }
        calling
    }

    pub(super) fn act_dial(&mut self, key: Key, action: Action, io: &mut dyn Control) -> Result {
        if action == Action::Drop {
            self.drop_dial(io);
            return self.recover(io);
        }
        Self::event(io, key, "failed", "state");
        Ok(())
    }

    /// Before the INVITE only the reservation goes away. A hold that is still
    /// being negotiated then ends with the return of that call.
    pub(super) fn drop_dial(&mut self, io: &mut dyn Control) {
        match &mut self.dialing {
            Some(d) if d.placed => d.cancelled = true,
            _ => self.end_dial("local", io),
        }
    }
}
