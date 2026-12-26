//! Input is one complete, ordered MM batch, including drafts and waiting calls.

use super::{Error, Id};
use a22x_telephony::backend::MAX_OBJECTS;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum Phase {
    Draft = 0,
    Dialing = 1,
    RingingOut = 2,
    RingingIn = 3,
    Active = 4,
    Held = 5,
    Waiting = 6,
    Terminated = 7,
}

impl TryFrom<i32> for Phase {
    type Error = Error;

    fn try_from(state: i32) -> Result<Self, Error> {
        Ok(match state {
            0 => Self::Draft,
            1 => Self::Dialing,
            2 => Self::RingingOut,
            3 => Self::RingingIn,
            4 => Self::Active,
            5 => Self::Held,
            6 => Self::Waiting,
            7 => Self::Terminated,
            _ => return Err(Error::InvalidArgs),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Bearer {
    Cs,
    Ims,
    MultiIms,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Call {
    pub id: Id,
    pub phase: Phase,
    pub bearer: Bearer,
    pub closing: bool,
}

#[derive(Clone, Copy, Default)]
pub struct Calls<'a> {
    pub list: &'a [Call],
    /// Current IMS media path, including pre-answer VoLTE.
    pub volte_path: Option<Id>,
    pub cs_action: bool,
    pub cs_closing: bool,
    pub multi_pending: Option<Id>,
    pub multi_closing: bool,
    pub multi_draining: bool,
    /// The other side holds the active call and must not hear the user.
    pub peer_hold: bool,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct View {
    pub active: Option<Call>,
    /// The only call, and a headset may have it: answered, or the other side
    /// is ringing. Its sound is there before the first word.
    pub lead: Option<Id>,
    /// Picked up, but awaiting a line-bound media receipt.
    pub receiving: Option<Id>,
    pub volte: bool,
    pub awake: bool,
    pub talk: bool,
    pub ringback: bool,
    pub solo: bool,
    pub busy: bool,
    pub switching: bool,
    pub peer_hold: bool,
}

impl Calls<'_> {
    pub(crate) fn view(self, has_voice: bool) -> Result<View, Error> {
        use Phase::*;
        if self.list.len() > MAX_OBJECTS {
            return Err(Error::TooMany);
        }
        let mut current = None;
        let mut count = 0;
        let mut priority = 0;
        let mut held = false;
        let mut active = None;
        let mut closing = false;
        for (i, &call) in self.list.iter().enumerate() {
            if self.list[..i].iter().any(|c| c.id == call.id)
                || (Some(call.id) == self.volte_path && call.bearer == Bearer::Cs)
            {
                return Err(Error::Protocol);
            }
            if call.phase == Terminated {
                continue;
            }
            count += 1;
            closing |= call.closing;
            let multi = call.bearer == Bearer::MultiIms;
            if call.phase == Active && active.replace(call).is_some() {
                return Err(Error::Protocol);
            }
            held |= multi && call.phase == Held;
            // audio() first prefers either audible state in insertion order,
            // then call_current() prefers multi-IMS waiting to held.
            let rank = match call.phase {
                Active | RingingOut => 4,
                Waiting if multi => 3,
                Held if multi => 2,
                _ => 1,
            };
            if rank > priority {
                priority = rank;
                current = Some(call);
            }
        }
        let volte = current.is_some_and(|c| Some(c.id) == self.volte_path);
        let ringback = volte && current.is_some_and(|c| c.phase == RingingOut);
        let talk = (held && has_voice)
            || current.is_some_and(|c| match c.phase {
                Active | RingingOut => true,
                Dialing => volte,
                Waiting => {
                    c.bearer == Bearer::MultiIms && self.multi_pending == Some(c.id) && !c.closing
                }
                _ => false,
            });
        let ringing = current.filter(|c| c.phase == RingingOut);
        let lead = active.or(ringing).filter(|_| count == 1).map(|c| c.id);
        let switching = active.is_some_and(|c| match c.bearer {
            Bearer::Cs => self.cs_action || self.cs_closing || c.closing,
            Bearer::Ims => self.cs_action || c.closing,
            Bearer::MultiIms => self.multi_pending.is_some() || c.closing,
        });
        Ok(View {
            active,
            lead,
            receiving: None,
            volte,
            awake: count != 0,
            talk,
            ringback,
            solo: lead.is_some(),
            busy: self.cs_action
                || self.cs_closing
                || self.multi_pending.is_some()
                || self.multi_closing
                || self.multi_draining
                || closing,
            switching,
            peer_hold: self.peer_hold && active.is_some(),
        })
    }
}
