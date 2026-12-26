// SPDX-License-Identifier: GPL-2.0-or-later
//! The emergency services may call back from any number. After an emergency
//! call, or once the network marks a caller as such a callback (RFC 7090), the
//! rules for calls answer nothing for two days, as in Android. They stay
//! stored, and messages are filtered as before.
use super::*;
use a22x_telephony::backend::{CallState, Change, Direction, State};
use a22x_voice_service::emergency;

const CALLBACK_SECS: u64 = 48 * 3600;
/// Before this date the clock has not been set since the start.
const CLOCK_SET_SECS: u64 = 1_767_225_600;

#[derive(Default)]
pub(super) struct Callback(Option<u64>);

fn wall_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |t| t.as_secs())
}

/// A clock that is not set yet, or was set back, keeps the pause. Only a mark
/// from an impossible future is ignored.
fn possible(mark: Option<u64>, now: u64) -> bool {
    mark.is_some_and(|at| {
        now < CLOCK_SET_SECS || at <= now + CALLBACK_SECS && now < at.saturating_add(CALLBACK_SECS)
    })
}

impl Callback {
    pub(super) fn restore(&mut self, mark: Option<u64>) {
        self.0 = mark;
    }
}

impl Manager<'_> {
    fn emergency_seen(&mut self) {
        let now = wall_secs();
        self.callback.0 = Some(now);
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if self
            .policy
            .is_some_and(|p| p.profile.record_emergency_call(now).is_err())
        {
            crate::note("the pause of call blocking is not kept over a restart");
        }
        crate::note("call blocking paused after an emergency call");
    }

    pub(super) fn watch_emergency(&mut self, events: &[Change]) {
        let placed = events.iter().any(|e| {
            matches!(e, Change::State { id, new: State::Call(CallState::Dialing, _), .. }
            if self.backend.object(*id).is_ok_and(|o| {
                o.direction == Direction::Outgoing
                    && emergency(&self.backend, o.owner, &o.number)
            }))
        });
        if placed {
            self.emergency_seen();
        }
    }

    /// Once per turn, so the next caller already meets the right state.
    pub(super) fn pause_call_rules(&mut self) {
        if std::mem::take(&mut self.work.emergency_callback) {
            self.emergency_seen();
        }
        if self.callback.0.is_some() {
            self.backend
                .pause_call_rules(possible(self.callback.0, wall_secs()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_callback_stays_possible_for_two_days_and_with_an_unset_clock() {
        let at = CLOCK_SET_SECS + 1_000_000;
        assert!(!possible(None, at) && !possible(None, 0));
        for (now, open) in [
            (at, true),
            (at + CALLBACK_SECS - 1, true),
            (at + CALLBACK_SECS, false),
            // Set back by an hour, and not set at all after a start.
            (at - 3600, true),
            (0, true),
            // The mark came from a clock years ahead.
            (at - CALLBACK_SECS - 1, false),
        ] {
            assert_eq!(possible(Some(at), now), open, "{now}");
        }
    }
}
