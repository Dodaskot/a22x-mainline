use super::*;
use client::{Fallback, LegKey, LegState, Report};

/// Owned while the event loop hands a typed observation back to ims-client.
/// It deliberately has no Debug implementation.
pub enum Feedback {
    Complete {
        ticket: Ticket,
        result: ResultOf,
    },
    Removed {
        epoch: u64,
        event: Loss,
        matches: bool,
    },
    Incoming {
        epoch: u64,
    },
    Unannounced {
        dialog: u64,
    },
    Inviting {
        dialog: u64,
    },
    /// One definitive exception on the current single-call epoch. The worker
    /// owns the final public line and registration withdrawal.
    Failure {
        epoch: u64,
        dialog: u64,
        cause: client::Failure,
    },
    Voice {
        dialog: u64,
        report: VoiceReport,
    },
    Ussi {
        epoch: u64,
        event: client::WireUssi,
    },
    Error {
        epoch: u64,
    },
}

pub enum VoiceReport {
    Incoming(Option<String>),
    Progress,
    Ringing,
    Active,
    Ended(String),
    Fallback(Fallback),
    Leg {
        key: LegKey,
        state: LegState,
        detail: Option<String>,
    },
    MultiRefused(String),
    MultiDone,
}
impl VoiceReport {
    pub(crate) fn parse(line: &str) -> Result<Self, Error> {
        Ok(match line {
            "progress" => Self::Progress,
            "ringing" => Self::Ringing,
            "active" => Self::Active,
            "incoming" | "incoming " => Self::Incoming(None),
            "fallback not-a-full-number" => Self::Fallback(Fallback::NotFullNumber),
            "fallback not-registered" => Self::Fallback(Fallback::NotRegistered),
            "multi done" => Self::MultiDone,
            _ if line.starts_with("multi refused ") => Self::MultiRefused(line[14..].into()),
            _ if line.starts_with("ended ") => Self::Ended(line[6..].into()),
            _ if line.starts_with("incoming ") => Self::Incoming(Some(line[9..].into())),
            _ if line.starts_with("multi ") => {
                let (key, rest) = line[6..].split_once(' ').ok_or(Error::Protocol)?;
                if !worker::wire::leg_key(key) {
                    return Err(Error::Protocol);
                }
                let (position, serial) = key.split_once('-').ok_or(Error::Protocol)?;
                let key = LegKey {
                    position: position.parse().map_err(|_| Error::Protocol)?,
                    serial: serial.parse().map_err(|_| Error::Protocol)?,
                };
                let (state, detail) = rest
                    .split_once(' ')
                    .map_or((rest, None), |(s, d)| (s, Some(d.to_owned())));
                let state = match state {
                    "active" => LegState::Active,
                    "held" => LegState::Held,
                    "waiting" => LegState::Waiting,
                    "dialing" => LegState::Dialing,
                    "alerting" => LegState::Alerting,
                    "joined" => LegState::Joined,
                    "ended" => LegState::Ended,
                    "failed" => LegState::Failed,
                    _ => return Err(Error::Protocol),
                };
                Self::Leg { key, state, detail }
            }
            _ => return Err(Error::Protocol),
        })
    }
    fn borrow(&self) -> Report<'_> {
        match self {
            Self::Incoming(n) => Report::Incoming(n.as_deref()),
            Self::Progress => Report::Progress,
            Self::Ringing => Report::Ringing,
            Self::Active => Report::Active,
            Self::Ended(s) => Report::Ended(s),
            Self::Fallback(f) => Report::Fallback(*f),
            Self::Leg { key, state, detail } => Report::Leg {
                key: *key,
                state: *state,
                detail: detail.as_deref(),
            },
            Self::MultiRefused(cause) => Report::MultiRefused(cause),
            Self::MultiDone => Report::MultiDone,
        }
    }
}
impl Feedback {
    pub fn as_observation(&self) -> client::Observation<'_> {
        use client::Observation as O;
        match self {
            Self::Complete { ticket, result } => O::Complete {
                ticket: *ticket,
                result: *result,
            },
            Self::Removed {
                epoch,
                event,
                matches,
            } => O::Removed {
                epoch: *epoch,
                event: *event,
                matches: *matches,
            },
            Self::Incoming { epoch } => O::Incoming { epoch: *epoch },
            Self::Unannounced { dialog } => O::Unannounced { dialog: *dialog },
            Self::Inviting { dialog } => O::Inviting { dialog: *dialog },
            Self::Failure {
                epoch,
                dialog,
                cause,
            } => O::Failure {
                epoch: *epoch,
                dialog: Some(*dialog),
                cause: *cause,
            },
            Self::Voice { dialog, report } => O::Voice {
                dialog: *dialog,
                report: report.borrow(),
            },
            Self::Ussi { epoch, event } => O::Ussi {
                epoch: *epoch,
                event,
            },
            Self::Error { epoch } => O::Error { epoch: *epoch },
        }
    }
}
