//! Shared synthetic inputs for the unchanged D18 owner and the Rust queue.
//! Begin after one registration and one Send. No action reissues a Send.
#[derive(Clone, Copy, Debug)]
pub enum Action {
    Reply(Option<u32>),
    NoReply(u64, u32),
    Signal(u32, u32), // signal, authoritative readback (Rust only)
    Invalidate,
    Next,
    Delete(usize),
    Idle,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    Absent,
    Pending,
    Sending,
    Sent,
    Failed,
}

use Action::*;
use State::*;

impl State {
    pub fn from_public(value: &str, sending: bool) -> Self {
        match value {
            "pending" if sending => Sending,
            "pending" => Pending,
            "sent" => Sent,
            "failed" => Failed,
            _ => panic!("invalid public SMS state"),
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum Event {
    Added(usize),
    Changed(usize, State),
    Removed(usize),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct View(pub [State; 2], pub usize); // messages in registration order, acknowledgement Gets

pub const INITIAL: View = View([Pending, Absent], 0);

#[derive(Clone, Copy)]
pub struct Step {
    pub action: Action,
    pub d18: View,
    pub rust: View,
}

impl Step {
    pub fn row(self, before: View, after: View, events: Vec<Event>) -> String {
        // Divergence is allowed only on a contradictory read or on expiry.
        // The extra D18 Get at the deadline remains counted through idle.
        match self.action {
            Signal(signal, read) if signal != read => (),
            NoReply(ms, _) if ms == 120_000 => (),
            Idle => assert_eq!(self.d18.0, self.rust.0),
            _ => assert_eq!(self.d18, self.rust),
        }
        let mut expected = Vec::new();
        for i in 0..2 {
            match (before.0[i], after.0[i]) {
                (a, b) if a == b => (),
                (Absent, Pending) => expected.push(Event::Added(i)),
                (_, Absent) => expected.push(Event::Removed(i)),
                (Pending, Sending) => (),
                (Pending | Sending, end @ (Sent | Failed)) => expected.push(Event::Changed(i, end)),
                _ => panic!("invalid SMS transition"),
            }
        }
        assert_eq!(events, expected);
        format!("{:?}\t{:?}\t{}\t{events:?}", self.action, after.0, after.1)
    }
}

const fn both(action: Action, first: State, second: State, gets: usize) -> Step {
    let view = View([first, second], gets);
    Step {
        action,
        d18: view,
        rust: view,
    }
}

// D18 trusts a cached signal without a Get. The owner requires current
// readback and expires a pending action before dispatch at its deadline.
const fn difference(
    action: Action,
    d18: State,
    rust: State,
    gets: usize,
    rust_gets: usize,
) -> Step {
    Step {
        action,
        d18: View([d18, Absent], gets),
        rust: View([rust, Absent], rust_gets),
    }
}

const END: Step = both(Idle, Absent, Absent, 1);
pub const CASES: &[(&str, &[Step])] = &[
    (
        "next_pending",
        &[
            both(Reply(Some(5)), Sent, Absent, 1),
            both(Next, Sent, Pending, 1),
            both(Idle, Absent, Pending, 1),
            both(Signal(4, 4), Absent, Sending, 1),
            both(Reply(None), Absent, Sending, 1),
            both(Signal(0, 0), Absent, Failed, 1),
            END,
        ],
    ),
    (
        "both_terminal",
        &[
            both(Reply(Some(4)), Sending, Absent, 1),
            both(Signal(0, 0), Failed, Absent, 1),
            both(Next, Failed, Pending, 1),
            both(Reply(Some(5)), Failed, Sent, 2),
            both(Idle, Absent, Absent, 2),
            both(Idle, Absent, Absent, 2),
        ],
    ),
    (
        "delete_older",
        &[
            both(Reply(Some(5)), Sent, Absent, 1),
            both(Next, Sent, Pending, 1),
            both(Delete(0), Absent, Pending, 1),
            both(Idle, Absent, Pending, 1),
            both(Signal(5, 5), Absent, Sent, 1),
            END,
        ],
    ),
    (
        "delete_newer",
        &[
            both(Reply(Some(5)), Sent, Absent, 1),
            both(Next, Sent, Pending, 1),
            both(Signal(4, 4), Sent, Sending, 1),
            both(Signal(0, 0), Sent, Failed, 1),
            both(Delete(1), Sent, Absent, 1),
            END,
        ],
    ),
    (
        "missing_state",
        &[
            both(Invalidate, Pending, Absent, 0),
            both(Reply(None), Pending, Absent, 1),
            both(Signal(4, 4), Sending, Absent, 1),
            both(Invalidate, Sending, Absent, 1),
            both(Signal(0, 0), Failed, Absent, 1),
            END,
        ],
    ),
    (
        "signal_first",
        &[
            both(Signal(4, 4), Sending, Absent, 0),
            both(Reply(Some(0)), Sending, Absent, 0),
            both(Signal(5, 5), Sent, Absent, 0),
            both(Idle, Absent, Absent, 0),
        ],
    ),
    (
        "read_still_sending",
        &[
            both(Reply(Some(4)), Sending, Absent, 1),
            difference(Signal(5, 4), Sent, Sending, 1, 1),
            both(Signal(5, 5), Sent, Absent, 1),
            END,
        ],
    ),
    (
        "read_cleared",
        &[
            both(Reply(Some(0)), Pending, Absent, 1),
            difference(Signal(4, 0), Sending, Failed, 1, 1),
            both(Signal(0, 0), Failed, Absent, 1),
            END,
        ],
    ),
    (
        "read_already_sent",
        &[
            both(Reply(Some(0)), Pending, Absent, 1),
            difference(Signal(4, 5), Sending, Sent, 1, 1),
            both(Signal(5, 5), Sent, Absent, 1),
            END,
        ],
    ),
    (
        "cleared_after_sending",
        &[
            both(Reply(Some(4)), Sending, Absent, 1),
            both(Signal(0, 5), Failed, Absent, 1),
            END,
        ],
    ),
    (
        "before_limit",
        &[both(NoReply(119_999, 5), Sent, Absent, 1), END],
    ),
    (
        "at_limit",
        &[
            difference(NoReply(120_000, 5), Sent, Failed, 1, 0),
            difference(Idle, Absent, Absent, 1, 0),
        ],
    ),
];
