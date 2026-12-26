// SPDX-License-Identifier: GPL-2.0-or-later
//! Supplementary services of the two mobile lines, without any I/O.
//!
//! The state of a service is only what its own network answered for the
//! present card. An answer which never came, a refusal and a setting kept on
//! the phone do not become "off". The caller owns the modem port, the reply
//! ring, the clock, the authorization of the client and the bus.
//!
//! A change is a separate, disabled by default path. It needs a confirmed
//! reading of the same rule, an explicit intent and a second reading.
#![forbid(unsafe_code)]
pub mod notice;
mod session;
pub mod wire;

pub use a22x_telephony::subscription::{Binding, Slot};
pub use session::{
    Allowed, Entry, Finished, Gate, Link, Session, Shift, Turn, CHANGE_FRESH_NS, HOLD_NS, WAIT_NS,
};

/// Why the network forwards a call, with the modem's own numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Always = 1,
    Busy = 2,
    NoReply = 3,
    Unreachable = 4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    Waiting,
    Forward(Reason),
    /// The own number is hidden from the called party unless asked otherwise.
    HideNumber,
    /// The network presents the number of an incoming call.
    CallerId,
}

impl Service {
    pub const ALL: [Self; 7] = [
        Self::Waiting,
        Self::Forward(Reason::Always),
        Self::Forward(Reason::Busy),
        Self::Forward(Reason::NoReply),
        Self::Forward(Reason::Unreachable),
        Self::HideNumber,
        Self::CallerId,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Forward(Reason::Always) => "forward-always",
            Self::Forward(Reason::Busy) => "forward-busy",
            Self::Forward(Reason::NoReply) => "forward-no-reply",
            Self::Forward(Reason::Unreachable) => "forward-unreachable",
            Self::HideNumber => "hide-number",
            Self::CallerId => "caller-id",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name() == name)
    }

    pub(crate) fn index(self) -> usize {
        match self {
            Self::Waiting => 0,
            Self::Forward(reason) => reason as usize,
            Self::HideNumber => 5,
            Self::CallerId => 6,
        }
    }

    /// The two caller id services are read only: the network decides one,
    /// and the other is a choice for each call.
    pub const fn changeable(self) -> bool {
        matches!(self, Self::Waiting | Self::Forward(_))
    }
}

/// Only for an answer of the network. "Unknown" is a missing `Rule`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// The network answered and has no such rule for voice on this line.
    Absent,
    Off,
    On,
}

impl State {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Off => "off",
            Self::On => "on",
        }
    }
}

/// One confirmed answer. `number` and `seconds` stay empty when the network
/// did not send them, also for an active rule. Debug never shows the number.
#[derive(Clone, PartialEq, Eq)]
pub struct Rule {
    pub state: State,
    pub number: Option<String>,
    pub seconds: Option<u8>,
}

impl std::fmt::Debug for Rule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rule")
            .field("state", &self.state)
            .field("number", &self.number.is_some())
            .field("seconds", &self.seconds)
            .finish()
    }
}

impl Rule {
    pub(crate) const fn plain(state: State) -> Self {
        Self {
            state,
            number: None,
            seconds: None,
        }
    }
}

/// What the user asked for. The caller sets `cost_accepted` only from an
/// explicit answer to the question about a possible charge.
#[derive(Clone, PartialEq, Eq)]
pub struct Change {
    pub service: Service,
    pub on: bool,
    pub number: String,
    pub seconds: u8,
    pub cost_accepted: bool,
    /// `Entry::revision` of the reading which the user has seen.
    pub seen: u32,
}

/// Why the last attempt did not lead to a new confirmed state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// Reading or changing is not enabled in this installation.
    Disabled,
    /// A request which does not describe a possible rule.
    Invalid,
    /// Another request of either line waits for its network.
    Busy,
    /// A call on either line. The stock phone refuses here too.
    Call,
    NotRegistered,
    /// The card or its line went away during the request.
    Withdrawn,
    /// The modem or the network refused, with the modem's code.
    Refused(u16),
    /// The line lost LTE or IMS while the request was open, or has not
    /// got them back since.
    FellBack,
    NoAnswer,
    /// An answer which does not describe the asked rule.
    Unclear,
    /// No recent confirmed reading, or the user saw another one.
    Unseen,
    /// The charge question has no answer.
    Cost,
    /// The change went out. Whether the network took it is not known.
    Unconfirmed,
    /// The second reading shows something else than what was asked for.
    Different,
}

impl Trouble {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Invalid => "invalid",
            Self::Busy => "busy",
            Self::Call => "call",
            Self::NotRegistered => "not-registered",
            Self::Withdrawn => "withdrawn",
            Self::Refused(_) => "refused",
            Self::FellBack => "fell-back",
            Self::NoAnswer => "no-answer",
            Self::Unclear => "unclear",
            Self::Unseen => "unseen",
            Self::Cost => "cost",
            Self::Unconfirmed => "unconfirmed",
            Self::Different => "different",
        }
    }
}
