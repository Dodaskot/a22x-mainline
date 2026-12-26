//! One SMS part, one path. The state only moves forward; "unknown" never
//! turns into another attempt.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Path {
    Ims,
    Nas,
}

/// The carrier switch (off by default) and what the registration proved.
#[derive(Clone, Copy, Default)]
pub struct Line {
    pub profile_enabled: bool,
    /// The registrar echoed +g.3gpp.smsip on the current registration.
    pub registered_smsip: bool,
}

pub fn path(line: Line) -> Path {
    if line.profile_enabled && line.registered_smsip {
        Path::Ims
    } else {
        Path::Nas
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    /// Not yet written to the SIP transport.
    Planned,
    /// Written; waiting for the SIP final response.
    Sent,
    /// 2xx received; waiting for RP-ACK or RP-ERROR.
    Accepted,
    /// RP-ACK: the SC took it. Not yet delivered.
    Submitted,
    /// Proven not sent, or definitively refused.
    Refused,
    /// May have left the device. Never resent on any path.
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    /// The local write failed before a single byte left.
    NotWritten,
    Written,
    /// Final SIP status of the MESSAGE.
    Response(u16),
    RpAck,
    RpError,
    /// Timer expiry, registration loss, restart or an unreadable answer.
    Lost,
}

/// What the owner may do after an event.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    Wait,
    /// Report success for this part.
    Done,
    /// Safe to send the same TPDU once over NAS.
    FallbackNas,
    /// Report failure; no automatic resend.
    Fail,
    /// Report unknown; no automatic resend.
    Unknown,
}

/// Final responses which prove the request was not forwarded. 408, 500, 503,
/// 504 and every unlisted code leave the fate of the message open.
fn refused(status: u16) -> bool {
    matches!(
        status,
        403 | 404 | 405 | 406 | 413 | 415 | 488 | 501 | 505 | 603
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Submission {
    state: State,
    fallback_used: bool,
}

impl Default for Submission {
    fn default() -> Self {
        Self {
            state: State::Planned,
            fallback_used: false,
        }
    }
}

impl Submission {
    pub fn state(&self) -> State {
        self.state
    }

    fn refuse(&mut self) -> Act {
        self.state = State::Refused;
        if std::mem::replace(&mut self.fallback_used, true) {
            Act::Fail
        } else {
            Act::FallbackNas
        }
    }

    pub fn event(&mut self, event: Event) -> Act {
        use Event as E;
        use State as S;
        match (self.state, event) {
            (S::Planned, E::NotWritten) => self.refuse(),
            (S::Planned, E::Written) => {
                self.state = S::Sent;
                Act::Wait
            }
            (S::Sent, E::Response(100..=199)) => Act::Wait,
            (S::Sent, E::Response(200..=299)) => {
                self.state = S::Accepted;
                Act::Wait
            }
            (S::Sent, E::Response(code)) if refused(code) => self.refuse(),
            // RP-ACK/ERROR may overtake the SIP response.
            (S::Sent | S::Accepted | S::Unknown, E::RpAck) => {
                self.state = S::Submitted;
                Act::Done
            }
            (S::Sent | S::Accepted, E::RpError) => self.refuse(),
            (S::Sent | S::Accepted, E::Response(_) | E::Lost) => {
                self.state = S::Unknown;
                Act::Unknown
            }
            // Planned loses nothing: nothing has left yet.
            (S::Planned, E::Lost) => self.refuse(),
            _ => Act::Wait,
        }
    }
}
