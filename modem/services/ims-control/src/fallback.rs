//! Candidate is supplied by the voice object owner after matching Outgoing.dial.
//! A permit authorizes exactly that call object. No dial string enters this API.
use super::{client, Binding, Error};
pub use a22x_telephony::backend::{CallState, Id};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Candidate {
    pub binding: Binding,
    pub id: Id,
    pub serial: u64,
    pub reason: client::Fallback,
}

/// Fresh owner observations, sampled immediately before the fallback decision.
/// before_invite includes the worker permit, progress and current hangup state.
/// authorized includes voice ownership and policy for the object's own line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Route {
    pub binding: Binding,
    pub id: Id,
    pub serial: u64,
    pub state: CallState,
    pub present: bool,
    pub ims_enabled: bool,
    pub stopping: bool,
    pub pending_end: bool,
    pub before_invite: bool,
    pub authorized: bool,
    pub uncertain: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    Changed,
    NotDialing,
    AlreadyAttempted,
    Stopping,
    Ending,
    Offline,
    Unauthorized,
    Uncertain,
}

/// Move-only authorization. The owner journals the operation before acting.
#[must_use]
pub struct Permit(Candidate);

impl Permit {
    pub fn into_candidate(self) -> Candidate {
        self.0
    }
}

#[must_use]
pub enum Decision {
    Allow(Permit),
    Deny(Refusal),
}

/// The CP preparation may precede the public incoming event. A cancelled
/// preparation can also finish without any public call ever being created.
#[derive(Default, PartialEq)]
enum Incoming {
    #[default]
    Idle,
    Preparing,
    Announced,
}

#[derive(Default)]
pub(crate) struct Gate {
    last: u64,
    offered: Option<(u64, client::Fallback)>,
    incoming: Incoming,
    released_dialog: u64,
}

impl Gate {
    pub fn close(&mut self) {
        self.offered = None;
    }

    pub fn preparing(&mut self) {
        self.close();
        if self.incoming == Incoming::Idle {
            self.incoming = Incoming::Preparing;
        }
    }

    pub fn announced(&mut self) {
        self.close();
        self.incoming = Incoming::Announced;
    }

    pub fn released_sdp(&mut self, dialog: u64) {
        if dialog <= self.released_dialog {
            return;
        }
        self.released_dialog = dialog;
        if self.incoming == Incoming::Preparing {
            self.incoming = Incoming::Idle;
        }
    }

    pub fn ended(&mut self) {
        // An unannounced call has no public Ended event. A delayed Ended
        // from the preceding call cannot release its replacement.
        if self.incoming == Incoming::Announced {
            self.incoming = Incoming::Idle;
        }
    }

    pub fn observe(&mut self, serial: u64, event: &client::CallEvent) {
        if serial < self.last || serial == 0 {
            return;
        }
        // Progress, ringing, active and ended invalidate even a later forged
        // fallback with the same dial. A duplicate cannot replenish a permit.
        if serial == self.last {
            if !matches!(event, client::CallEvent::Fallback(_)) {
                self.offered = None;
            }
            return;
        }
        self.last = serial;
        self.offered = match event {
            // Still consume the dial serial while occupied. A replay after
            // the incoming dialog ends must not resurrect the old offer.
            client::CallEvent::Fallback(reason) if self.incoming == Incoming::Idle => {
                Some((serial, *reason))
            }
            _ => None,
        };
    }

    pub fn decide(&mut self, candidate: Candidate, route: Route) -> Result<Decision, Error> {
        if self.offered != Some((candidate.serial, candidate.reason)) {
            return Err(Error::Stale);
        }
        self.offered = None;
        let refusal = if candidate.binding != route.binding
            || candidate.id != route.id
            || candidate.serial != route.serial
        {
            Refusal::Changed
        } else if route.state != CallState::Dialing {
            Refusal::NotDialing
        } else if route.uncertain {
            Refusal::Uncertain
        } else if !route.before_invite {
            Refusal::AlreadyAttempted
        } else if route.pending_end {
            Refusal::Ending
        } else if route.stopping {
            Refusal::Stopping
        } else if !route.present || !route.ims_enabled {
            Refusal::Offline
        } else if !route.authorized {
            Refusal::Unauthorized
        } else {
            return Ok(Decision::Allow(Permit(candidate)));
        };
        Ok(Decision::Deny(refusal))
    }
}
