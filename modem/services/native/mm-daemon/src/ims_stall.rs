// SPDX-License-Identifier: GPL-2.0-or-later
//! No line stays without IMS for good because of something in this service.
//!
//! Three times in two days SIM2 had LTE, VoLTE was on, and an inner check
//! said "stale" from some moment on, each time for another reason. Only a
//! start of the phone ended it. The reasons are corrected where they were.
//! This is for the next one: after a while without IMS, and without anything
//! that explains it, the line begins again by itself.
//!
//! A pause with an end, a refusal of the network, a call, Wi-Fi calling and
//! a missing LTE explain it. The time counts only while there is none.

const S: u64 = 1_000_000_000;
/// Between the steps. The first one costs nobody anything. The second one
/// interrupts the internet of this SIM for a moment, so it comes seldom.
const PAUSES: [u64; 4] = [90 * S, 90 * S, 600 * S, 3600 * S];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Step {
    /// Close the session in the modem and forget what is known of it.
    Session,
    /// Read the card from the module again, as if it was put in now.
    Line,
}

#[derive(Default)]
pub(super) struct Stall {
    since: Option<u64>,
    steps: usize,
}

impl Stall {
    /// Once per turn. `stuck`: this line could have IMS, has none, and
    /// nothing outside explains it.
    pub(super) fn look(&mut self, stuck: bool, at: u64) -> Option<Step> {
        if !stuck {
            self.since = None;
            return None;
        }
        let since = *self.since.get_or_insert(at);
        let pause = PAUSES[self.steps.min(PAUSES.len() - 1)];
        if at.saturating_sub(since) < pause {
            return None;
        }
        self.since = Some(at);
        self.steps += 1;
        Some(if self.steps % 2 == 1 {
            Step::Session
        } else {
            Step::Line
        })
    }

    /// The line has its registration.
    pub(super) fn over(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_which_is_stuck_begins_again_and_seldom_costs_anything() {
        let mut stall = Stall::default();
        let mut steps = Vec::new();
        for second in 0..12_000 {
            if let Some(step) = stall.look(true, second * S) {
                steps.push((second, step));
            }
        }
        assert_eq!(
            steps,
            [
                (90, Step::Session),
                (180, Step::Line),
                (780, Step::Session),
                (4380, Step::Line),
                (7980, Step::Session),
                (11_580, Step::Line),
            ]
        );
        stall.over();
        assert_eq!(stall.look(true, 12_000 * S), None);
        assert_eq!(stall.look(true, 12_090 * S), Some(Step::Session));
    }

    #[test]
    fn a_line_with_an_explanation_is_left_alone() {
        let mut stall = Stall::default();
        for second in 0..100_000 {
            // One turn in a minute has a reason.
            assert_eq!(stall.look(second % 60 != 0, second * S), None);
        }
    }
}
