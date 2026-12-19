//! Preferred-mode part of an explicit DDS handover, after the old data
//! session is confirmed down. No lane selection or radio commands here.
//! An allowed NR mode is not evidence of registration or active NSA.
use crate::{Binding, Outcome, Slot};
pub mod executor;
pub mod reconnect;

/// MM (allowed, preferred). None in a reading means no independent proof.
pub type Mode = (u32, u32);
pub type Pair = [Option<Mode>; 2];
pub const LTE: Mode = (14, 0);
pub const NR: Mode = (30, 0);
const BOTH_LTE: Pair = [Some(LTE); 2];

/// Stable for one serialized request. Arrays are in physical SIM1/SIM2 order.
/// None in a preference means confirmed absence of a user restriction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Request {
    pub boot: u64,
    pub owner: u64,
    pub serial: u64,
    pub cards: [Binding; 2],
    pub target: Slot,
    pub preference: Pair,
    pub allow_nr: [bool; 2],
    pub deadline_ns: u64,
}

/// A complete observation from the same ordered producer. The owner checks
/// freshness and supplies the actual old session's confirmed release.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cut {
    pub request: Request,
    pub previous_down: Option<Binding>,
    pub foreign_pending: bool,
    pub sequence: u64,
    pub now_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    LowerPrevious,
    RaiseTarget,
    RestorePrevious,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Change {
    pub step: Step,
    pub binding: Binding,
    pub from: Mode,
    pub to: Mode,
    id: [u64; 3],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stop {
    AlreadyCorrect,
    BothLte,
    OtherModes,
    Unconfirmed,
    Conflict,
    Policy,
    Rejected,
    /// Only an explicit Restore with a new independent pair can proceed.
    TargetRejected,
    Uncertain,
    Complete,
    Restored,
}

#[must_use]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    Change(Change),
    Readback(Change),
    Stop(Stop),
}

pub enum Event {
    Completed(Change, Outcome),
    /// Both readings must postdate the matching positive acknowledgement.
    Readback(Change, Pair),
    /// Separate authorization after a definite target rejection only.
    Restore(Pair),
}

impl Request {
    fn old(self) -> usize {
        1 - self.target as usize
    }

    fn permits(self, nr: usize) -> bool {
        self.allow_nr[nr]
            && self.preference[nr].is_none_or(|m| m == NR)
            && self.preference[1 - nr].is_none_or(|m| m == LTE)
    }

    fn change(self, step: Step) -> Change {
        let i = if step == Step::RaiseTarget {
            self.target as usize
        } else {
            self.old()
        };
        let (from, to) = if step == Step::LowerPrevious {
            (NR, LTE)
        } else {
            (LTE, NR)
        };
        Change {
            step,
            binding: self.cards[i],
            from,
            to,
            id: [self.boot, self.owner, self.serial],
        }
    }
}

impl Cut {
    fn valid(self) -> bool {
        let r = self.request;
        !self.foreign_pending
            && self.sequence > 0
            && self.now_ns < r.deadline_ns
            && r.boot != 0
            && r.owner != 0
            && r.serial != 0
            && Slot::ALL
                .into_iter()
                .zip(r.cards)
                .all(|(s, b)| b.slot == s && b.generation != 0)
            && self.previous_down == Some(r.cards[r.old()])
    }
}

/// One instance per unique request. Keep it through errors. A stopped
/// attempt cannot be restarted by replaying its final callback.
pub struct Transfer {
    cut: Cut,
    original: Pair,
    phase: Decision,
}

impl Transfer {
    pub fn begin(cut: Cut, original: Pair) -> (Self, Decision) {
        let r = cut.request;
        let target = r.target as usize;
        let phase = if !cut.valid() {
            Decision::Stop(Stop::Conflict)
        } else {
            match (original[r.old()], original[target]) {
                (None, _) | (_, None) => Decision::Stop(Stop::Unconfirmed),
                (Some(LTE), Some(NR)) => Decision::Stop(Stop::AlreadyCorrect),
                (Some(LTE), Some(LTE)) => Decision::Stop(Stop::BothLte),
                (Some(NR), Some(LTE)) if r.permits(target) => {
                    Decision::Change(r.change(Step::LowerPrevious))
                }
                (Some(NR), Some(LTE)) => Decision::Stop(Stop::Policy),
                _ => Decision::Stop(Stop::OtherModes),
            }
        };
        (
            Self {
                cut,
                original,
                phase,
            },
            phase,
        )
    }

    pub fn original(&self) -> Pair {
        self.original
    }

    fn finished(&self) -> bool {
        matches!(self.phase, Decision::Stop(reason) if reason != Stop::TargetRejected)
    }

    /// Cancel on proof loss, deadline, owner withdrawal or a foreign request.
    pub fn interrupt(&mut self) -> Decision {
        if !self.finished() {
            self.phase = Decision::Stop(Stop::Uncertain);
        }
        self.phase
    }

    pub fn observe(&mut self, cut: Cut, event: Event) -> Decision {
        let r = self.cut.request;
        if !cut.valid()
            || cut.request != r
            || cut.now_ns < self.cut.now_ns
            || self.cut.sequence.checked_add(1) != Some(cut.sequence)
        {
            return self.interrupt();
        }
        self.cut = cut;
        self.phase = match (self.phase, event) {
            (Decision::Change(c), Event::Completed(sent, outcome)) if c == sent => match outcome {
                Outcome::Unknown => Decision::Stop(Stop::Uncertain),
                Outcome::Rejected if c.step == Step::RaiseTarget => {
                    Decision::Stop(Stop::TargetRejected)
                }
                Outcome::Rejected => Decision::Stop(Stop::Rejected),
                Outcome::Confirmed => Decision::Readback(c),
            },
            (Decision::Readback(c), Event::Readback(sent, observed)) if c == sent => {
                let mut expected = BOTH_LTE;
                expected[c.binding.slot as usize] = Some(c.to);
                if observed != expected {
                    return self.interrupt();
                }
                match c.step {
                    Step::LowerPrevious => Decision::Change(r.change(Step::RaiseTarget)),
                    Step::RaiseTarget => Decision::Stop(Stop::Complete),
                    Step::RestorePrevious => Decision::Stop(Stop::Restored),
                }
            }
            (Decision::Stop(Stop::TargetRejected), Event::Restore(BOTH_LTE)) => {
                if r.permits(r.old()) {
                    Decision::Change(r.change(Step::RestorePrevious))
                } else {
                    Decision::Stop(Stop::Policy)
                }
            }
            _ => return self.interrupt(),
        };
        self.phase
    }
}
