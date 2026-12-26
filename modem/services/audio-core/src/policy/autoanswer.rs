//! Auto-answer with a headset (A11Y-03, A11Y-04).
//!
//! Conditions follow SamsungAutoAnswer: enabled, a wired headset or a
//! hands-free Bluetooth device present (a music-only profile does not count),
//! no ringer volume of zero where that product rule applies, and the call that
//! rings is the only one: an active or held call means no auto-answer. The
//! timer belongs to one call. It fires only for that call, only while it still
//! rings, and a cancelled or replaced call never lets a stale timer answer the
//! next one.
use super::Queue;

pub const MAX_DELAY_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Conditions {
    pub enabled: bool,
    pub wired_headset: bool,
    /// Hands-free (call) profile connected. Not an audio-only profile.
    pub hands_free: bool,
    /// Product rule: no auto-answer when the ringer is silent and wired.
    pub silent_with_wire: bool,
}

impl Conditions {
    pub fn met<T>(&self, q: &Queue<T>) -> bool {
        self.enabled
            && (self.wired_headset || self.hands_free)
            && !(self.wired_headset && self.silent_with_wire)
            && q.ringing.is_some()
            && q.active.is_none()
            && q.held.is_none()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct AutoAnswer<T> {
    armed: Option<(T, u64)>,
}

impl<T> Default for AutoAnswer<T> {
    fn default() -> Self {
        Self { armed: None }
    }
}

impl<T: Copy + Eq> AutoAnswer<T> {
    pub fn armed(&self) -> Option<(T, u64)> {
        self.armed
    }

    /// Call on every new ringing call. Delay is clamped to MAX_DELAY_MS; a
    /// delay of zero answers at the next poll, never inside this call. Arming
    /// the same call again keeps its original deadline.
    pub fn arm(&mut self, now: u64, delay_ms: u64, cond: &Conditions, q: &Queue<T>) {
        let Some(call) = q.ringing else {
            self.armed = None;
            return;
        };
        if !cond.met(q) {
            self.armed = None;
        } else if self.armed.map(|a| a.0) != Some(call) {
            self.armed = Some((
                call,
                now.saturating_add(delay_ms.min(MAX_DELAY_MS) * 1_000_000),
            ));
        }
    }

    /// User answered, rejected or ignored it; the line lost the call.
    pub fn cancel(&mut self) {
        self.armed = None;
    }

    /// The call to answer now, if the deadline passed and nothing changed.
    /// Conditions are checked again here, not only when arming.
    pub fn due(&mut self, now: u64, cond: &Conditions, q: &Queue<T>) -> Option<T> {
        let (call, at) = self.armed?;
        if q.ringing != Some(call) || !cond.met(q) {
            self.armed = None;
            return None;
        }
        if now < at {
            return None;
        }
        self.armed = None;
        Some(call)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.armed.map(|a| a.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const S: u64 = 1_000_000_000;

    fn cond() -> Conditions {
        Conditions {
            enabled: true,
            wired_headset: true,
            hands_free: false,
            silent_with_wire: false,
        }
    }
    fn ring(c: u8) -> Queue<u8> {
        Queue {
            ringing: Some(c),
            ..Queue::default()
        }
    }

    #[test]
    fn answers_after_the_delay() {
        let mut a = AutoAnswer::default();
        a.arm(10 * S, 3_000, &cond(), &ring(1));
        assert_eq!(a.due(12 * S, &cond(), &ring(1)), None);
        assert_eq!(a.due(13 * S, &cond(), &ring(1)), Some(1));
        assert_eq!(a.due(14 * S, &cond(), &ring(1)), None, "one answer only");
    }

    #[test]
    fn needs_a_headset_that_can_carry_a_call() {
        for c in [
            Conditions {
                wired_headset: false,
                hands_free: false,
                ..cond()
            },
            Conditions {
                enabled: false,
                ..cond()
            },
            Conditions {
                silent_with_wire: true,
                ..cond()
            },
        ] {
            let mut a = AutoAnswer::default();
            a.arm(0, 0, &c, &ring(1));
            assert_eq!(a.armed(), None);
            assert_eq!(a.due(99 * S, &c, &ring(1)), None);
        }
        let mut a = AutoAnswer::default();
        let bt = Conditions {
            wired_headset: false,
            hands_free: true,
            ..cond()
        };
        a.arm(0, 0, &bt, &ring(1));
        assert_eq!(a.due(0, &bt, &ring(1)), Some(1));
    }

    #[test]
    fn a_second_call_never_auto_answers() {
        let mut a = AutoAnswer::default();
        let waiting = Queue {
            ringing: Some(2),
            active: Some(1),
            held: None,
        };
        a.arm(0, 0, &cond(), &waiting);
        assert_eq!(a.armed(), None);
        let held = Queue {
            ringing: Some(2),
            active: None,
            held: Some(1),
        };
        a.arm(0, 0, &cond(), &held);
        assert_eq!(a.armed(), None);
    }

    #[test]
    fn timer_of_a_cancelled_call_does_not_answer_the_next() {
        let mut a = AutoAnswer::default();
        a.arm(0, 5_000, &cond(), &ring(1));
        a.cancel();
        a.arm(4 * S, 5_000, &cond(), &ring(2));
        assert_eq!(
            a.due(5 * S, &cond(), &ring(2)),
            None,
            "second call has its own deadline"
        );
        assert_eq!(a.due(9 * S, &cond(), &ring(2)), Some(2));

        // Without an explicit cancel the replaced call also loses the timer.
        let mut a = AutoAnswer::default();
        a.arm(0, 5_000, &cond(), &ring(1));
        assert_eq!(a.due(6 * S, &cond(), &ring(2)), None);
        assert_eq!(a.armed(), None);
    }

    #[test]
    fn losing_the_headset_before_the_timer_cancels() {
        let mut a = AutoAnswer::default();
        a.arm(0, 3_000, &cond(), &ring(1));
        let gone = Conditions {
            wired_headset: false,
            ..cond()
        };
        assert_eq!(a.due(5 * S, &gone, &ring(1)), None);
        assert_eq!(a.armed(), None);
    }

    #[test]
    fn rearming_keeps_the_deadline_and_the_delay_is_clamped() {
        let mut a = AutoAnswer::default();
        a.arm(0, 3_000, &cond(), &ring(1));
        a.arm(2 * S, 3_000, &cond(), &ring(1));
        assert_eq!(a.deadline_ns(), Some(3 * S));
        let mut b = AutoAnswer::default();
        b.arm(0, u64::MAX, &cond(), &ring(1));
        assert_eq!(b.deadline_ns(), Some(MAX_DELAY_MS * 1_000_000));
    }
}
