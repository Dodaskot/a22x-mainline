//! Single-owner ModemManager side of the private a22x-ims pipes.
//! The caller owns authorization, the durable operation journal, all actual
//! transport work and the event loop. This library never resends a write.
#![deny(unsafe_op_in_unsafe_fn)]
pub use a22x_ims_ussi::wire::Event as WireUssi;
pub use a22x_ims_worker::{
    registration::{Action, Grant, Kind, Lease, Loss, Reason, ResultOf, Ticket},
    service::{Failure, Voice},
    session::{Network, Session},
    Binding, Error, Slot, SECOND,
};
pub use a22x_ussd_core::{Outcome, Reason as UssiReason, UssiCommand, UssiEvent};
pub mod mm;
mod process;
mod protocol;
mod state;
pub use process::{Client, Config, Phase};
pub use state::State;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Delivery {
    /// The private pipe accepted the whole line, not a network confirmation.
    Written,
    /// The write was entered. Reconciliation requires independent evidence.
    Unknown,
}
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum Fallback {
    NotRegistered,
    NotFullNumber,
    IncomingCollision,
}
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum LegState {
    Active,
    Waiting,
    Held,
    Ended,
    Failed,
}
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum MultiAction {
    Hold,
    Accept,
    Replace,
    Drop,
}

/// Position 1 or 2 is a dialog position within one worker, never a SIM slot.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub struct LegKey {
    pub position: u8,
    pub serial: u64,
}

pub enum Command<'a> {
    Dial(&'a str),
    Answer,
    Busy,
    Hangup,
    EnableMulti,
    Multi { action: MultiAction, key: LegKey },
    DropAll,
    Ussi(UssiCommand<'a>),
}

pub enum Report<'a> {
    Incoming(Option<&'a str>),
    Progress,
    Ringing,
    Active,
    Ended(&'a str),
    Fallback(Fallback),
    Leg {
        key: LegKey,
        state: LegState,
        detail: Option<&'a str>,
    },
    MultiDone,
}

/// A response supplied by the owning, separately authorized runtime.
/// There is no variant accepting an arbitrary line or a hardware command.
pub enum Observation<'a> {
    Network(Network),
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
    Voice {
        dialog: u64,
        report: Report<'a>,
    },
    Ussi {
        epoch: u64,
        event: &'a WireUssi,
    },
    Error {
        epoch: u64,
    },
    /// A definitive local failure, never an unknown delivery. None refers
    /// to the idle reader, Some to the current single-call dialog serial.
    Failure {
        epoch: u64,
        dialog: Option<u64>,
        cause: Failure,
    },
}

pub enum CallEvent {
    Progress,
    Ringing,
    Active,
    Ended(String),
    Fallback(Fallback),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fault {
    StartupTimeout,
    WorkerCrash,
    ChannelClosed,
    Truncated,
    InvalidMessage,
    ReadFailure,
    TerminationTimeout,
}

/// The original MM pipe serial is present when the protocol attributes a
/// response to a command. Unsolicited events have no invented MM identity.
pub struct Event {
    pub binding: Binding,
    pub serial: Option<u64>,
    pub kind: EventKind,
}
pub enum EventKind {
    Ready,
    AlarmUnavailable,
    Registered,
    Unregistered(Reason),
    Incoming(Option<String>),
    Active,
    Ended(String),
    Outgoing {
        dial: u64,
        event: CallEvent,
    },
    MultiReady,
    Leg {
        key: LegKey,
        state: LegState,
        detail: Option<String>,
    },
    MultiDone,
    Ussi(UssiEvent),
    /// Hand off each typed transport action once to the owner.
    Registration(Action),
    Voice {
        dialog: u64,
        action: Voice,
    },
    UssiBatch {
        epoch: u64,
        usable: bool,
        voice: bool,
        /// Correlated pipe writes in the same order as commands.
        serials: Vec<u64>,
        commands: Vec<String>,
    },
    ResetUssi {
        epoch: u64,
        withdraw: bool,
    },
    Permit {
        dialog: u64,
    },
    Deny {
        dialog: u64,
    },
    Decline {
        epoch: u64,
        code: u16,
    },
    Fault(Fault),
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
        planned: bool,
    },
}

impl EventKind {
    /// Actions that remain meaningful after revocation. Each transport
    /// action still needs separate authorization by the owner.
    pub fn cleanup(&self) -> bool {
        matches!(
            self,
            EventKind::Registration(
                Action::Close { .. }
                    | Action::Unregistered { .. }
                    | Action::CancelExchange { .. }
                    | Action::Exchange {
                        ticket: Ticket {
                            kind: Kind::Withdraw,
                            ..
                        },
                        ..
                    }
                    | Action::Lease(Lease::Release)
                    | Action::MarkerFault
            ) | EventKind::ResetUssi { .. }
                | EventKind::Voice {
                    action: Voice::Quit | Voice::SessionLost,
                    ..
                }
                | EventKind::Unregistered(_)
                | EventKind::Fault(_)
                | EventKind::Exited { .. }
        )
    }
}
