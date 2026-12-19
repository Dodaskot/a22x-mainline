//! Single-dialog MM publication for the already matched call object.
//! Object identity, generation, eligibility and dispatch belong to the owner.
use super::{CallEvent, EventKind, Fallback};
pub use a22x_telephony::backend::CallState;

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum Finish {
    Ended,
    Declined,
    Failed,
}
impl Finish {
    fn parse(value: &str) -> Self {
        match value {
            "busy" | "declined" => Self::Declined,
            _ if value.starts_with("failed") => Self::Failed,
            _ => Self::Ended,
        }
    }
    pub fn reason(self) -> u32 {
        match self {
            Self::Ended => 4,
            Self::Declined => 5,
            Self::Failed => 6,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum Transition {
    Ringing,
    Active,
    Terminated(Finish),
    /// The caller still needs a fresh matching route, ownership and consent.
    /// No CS operation, ticket creation or automatic fallback occurs here.
    Candidate(Fallback),
}
impl Transition {
    pub fn publication(self) -> Option<(CallState, u32)> {
        match self {
            Self::Ringing => Some((CallState::Alerting, 1)),
            Self::Active => Some((CallState::Active, 3)),
            Self::Terminated(cause) => Some((CallState::Ended, cause.reason())),
            Self::Candidate(_) => None,
        }
    }
}

/// Apply only to the same binding and dial serial after processing the pipe
/// through State. New incoming objects and multi-leg events have separate
/// lifecycles. A stopping or unselected owner must pass false for eligible.
pub fn transition(event: &EventKind, current: CallState, eligible: bool) -> Option<Transition> {
    if matches!(current, CallState::Ended | CallState::Draft) {
        return None;
    }
    Some(match event {
        EventKind::Outgoing { event: call, .. } => match call {
            CallEvent::Ringing if current == CallState::Dialing => Transition::Ringing,
            CallEvent::Active => Transition::Active,
            CallEvent::Ended(cause) => Transition::Terminated(Finish::parse(cause)),
            CallEvent::Fallback(reason) if eligible && current == CallState::Dialing => {
                Transition::Candidate(*reason)
            }
            CallEvent::Fallback(_) => Transition::Terminated(Finish::Failed),
            _ => return None,
        },
        EventKind::Active => Transition::Active,
        EventKind::Ended(cause) => Transition::Terminated(Finish::parse(cause)),
        EventKind::Fault(_) | EventKind::Exited { .. } => Transition::Terminated(Finish::Failed),
        _ => return None,
    })
}
