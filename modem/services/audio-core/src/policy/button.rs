//! Headset hook key (AUDIO-15, AUDIO-16, AUDIO-17).
//!
//! Short and long decisions follow SamsungMediaButtonEventManager (short:
//! ringing with active and held hangs up the active call, otherwise answers;
//! no ringing with active and held holds the active call, one foreground call
//! is ended; a lone held call resumes. Long: ringing is rejected, a lone active
//! call toggles mute, otherwise the active call ends). A lone held call is only
//! resumed, never hung up. The gate turns raw key events into at most one
//! decision per press, as HeadsetMediaButton.handleCallMediaButton does.
use super::Queue;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Press {
    Short,
    Long,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action<T> {
    Answer(T),
    Reject(T),
    Hangup(T),
    Hold(T),
    Unhold(T),
    ToggleMute,
}

impl<T: Copy + Eq> Action<T> {
    /// The call the action was decided for. None for a mute toggle.
    pub fn target(self) -> Option<T> {
        match self {
            Self::Answer(t)
            | Self::Reject(t)
            | Self::Hangup(t)
            | Self::Hold(t)
            | Self::Unhold(t) => Some(t),
            Self::ToggleMute => None,
        }
    }

    /// Re-decide against the queue at execution time. A call that went away,
    /// or changed role, ends the sequence: the stale action is not carried out.
    pub fn still_valid(self, q: &Queue<T>) -> bool {
        decide_for(self, q)
    }
}

fn decide_for<T: Copy + Eq>(a: Action<T>, q: &Queue<T>) -> bool {
    match a {
        Action::Answer(t) | Action::Reject(t) => q.ringing == Some(t),
        Action::Hangup(t) => q.active == Some(t) || q.held == Some(t) || q.ringing == Some(t),
        Action::Hold(t) => q.active == Some(t) && q.held.is_some(),
        Action::Unhold(t) => q.held == Some(t) && q.active.is_none(),
        Action::ToggleMute => q.active.is_some() && q.ringing.is_none() && q.held.is_none(),
    }
}

/// None means "not handled": the key goes on to the media player.
pub fn decide<T: Copy + Eq>(press: Press, q: &Queue<T>) -> Option<Action<T>> {
    match press {
        Press::Short => match (q.ringing, q.active, q.held) {
            (Some(_), Some(a), Some(_)) => Some(Action::Hangup(a)),
            (Some(r), _, _) => Some(Action::Answer(r)),
            (None, Some(a), Some(_)) => Some(Action::Hold(a)),
            (None, Some(a), None) => Some(Action::Hangup(a)),
            (None, None, Some(h)) => Some(Action::Unhold(h)),
            (None, None, None) => None,
        },
        Press::Long => match (q.ringing, q.active, q.held) {
            (Some(r), _, _) => Some(Action::Reject(r)),
            (None, Some(_), None) => Some(Action::ToggleMute),
            (None, Some(a), Some(_)) => Some(Action::Hangup(a)),
            // Nothing is ended or muted for a lone held call.
            (None, None, _) => None,
        },
    }
}

/// Raw key edges of one hook button. `Down.repeat` is the auto-repeat count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    Down {
        repeat: u32,
    },
    /// The platform's long-press detection fired for the held key.
    LongPress,
    Up,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Gate {
    down: bool,
    first: bool,
    consumed: bool,
}

impl Gate {
    /// Feed one edge. Returns the press to decide, at most once per physical
    /// press: a short press on key-up of a press that never became long, a long
    /// press when detected. A late or duplicate key-up never yields a second one.
    pub fn feed(&mut self, key: Key) -> Option<Press> {
        match key {
            Key::Down { repeat } => {
                if !self.down {
                    *self = Self {
                        down: true,
                        first: repeat == 0,
                        consumed: false,
                    };
                } else if repeat > 0 {
                    self.first = false;
                }
                None
            }
            Key::LongPress if self.down && !self.consumed => {
                self.consumed = true;
                Some(Press::Long)
            }
            Key::LongPress => None,
            Key::Up => {
                let short = self.down && self.first && !self.consumed;
                *self = Self::default();
                short.then_some(Press::Short)
            }
        }
    }

    /// Owner or audio-owner change, link loss or call end: drop the press.
    pub fn cancel(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;

    fn q(r: Option<u8>, a: Option<u8>, h: Option<u8>) -> Queue<u8> {
        Queue {
            ringing: r,
            active: a,
            held: h,
        }
    }

    #[test]
    fn short_press_table() {
        assert_eq!(
            decide(Press::Short, &q(Some(1), None, None)),
            Some(Answer(1))
        );
        assert_eq!(
            decide(Press::Short, &q(Some(1), None, Some(3))),
            Some(Answer(1))
        );
        assert_eq!(
            decide(Press::Short, &q(Some(1), Some(2), Some(3))),
            Some(Hangup(2))
        );
        assert_eq!(
            decide(Press::Short, &q(Some(1), Some(2), None)),
            Some(Answer(1))
        );
        assert_eq!(
            decide(Press::Short, &q(None, Some(2), Some(3))),
            Some(Hold(2))
        );
        assert_eq!(
            decide(Press::Short, &q(None, Some(2), None)),
            Some(Hangup(2))
        );
        assert_eq!(
            decide(Press::Short, &q(None, None, Some(3))),
            Some(Unhold(3))
        );
        assert_eq!(decide(Press::Short, &q(None, None, None)), None);
    }

    #[test]
    fn lone_held_call_is_never_hung_up() {
        for p in [Press::Short, Press::Long] {
            assert!(!matches!(
                decide(p, &q(None, None, Some(3))),
                Some(Hangup(_))
            ));
        }
        assert_eq!(decide(Press::Long, &q(None, None, Some(3))), None);
    }

    #[test]
    fn long_press_table() {
        assert_eq!(
            decide(Press::Long, &q(Some(1), None, None)),
            Some(Reject(1))
        );
        assert_eq!(
            decide(Press::Long, &q(Some(1), Some(2), Some(3))),
            Some(Reject(1))
        );
        assert_eq!(
            decide(Press::Long, &q(None, Some(2), None)),
            Some(ToggleMute)
        );
        assert_eq!(
            decide(Press::Long, &q(None, Some(2), Some(3))),
            Some(Hangup(2))
        );
        assert_eq!(decide(Press::Long, &q(None, None, None)), None);
    }

    #[test]
    fn gate_one_decision_per_press() {
        let mut g = Gate::default();
        assert_eq!(g.feed(Key::Down { repeat: 0 }), None);
        assert_eq!(g.feed(Key::Up), Some(Press::Short));
        assert_eq!(g.feed(Key::Up), None, "duplicate key-up");
        assert_eq!(
            g.feed(Key::LongPress),
            None,
            "long press without a key-down"
        );
    }

    #[test]
    fn long_press_swallows_the_late_key_up() {
        let mut g = Gate::default();
        g.feed(Key::Down { repeat: 0 });
        g.feed(Key::Down { repeat: 1 });
        assert_eq!(g.feed(Key::LongPress), Some(Press::Long));
        assert_eq!(g.feed(Key::LongPress), None);
        assert_eq!(
            g.feed(Key::Up),
            None,
            "late key-up must not run a second action"
        );
        assert_eq!(g.feed(Key::Down { repeat: 0 }), None);
        assert_eq!(g.feed(Key::Up), Some(Press::Short), "next press works");
    }

    #[test]
    fn repeat_without_long_press_is_not_short() {
        let mut g = Gate::default();
        g.feed(Key::Down { repeat: 0 });
        g.feed(Key::Down { repeat: 2 });
        assert_eq!(g.feed(Key::Up), None);
        let mut g = Gate::default();
        g.feed(Key::Down { repeat: 3 });
        assert_eq!(g.feed(Key::Up), None, "press that began mid-repeat");
    }

    #[test]
    fn cancel_drops_the_press() {
        let mut g = Gate::default();
        g.feed(Key::Down { repeat: 0 });
        g.cancel();
        assert_eq!(g.feed(Key::Up), None);
    }

    #[test]
    fn stale_target_is_rejected_at_execution() {
        let before = q(Some(1), None, None);
        let a = decide(Press::Short, &before).unwrap();
        assert!(a.still_valid(&before));
        assert!(!a.still_valid(&q(None, None, None)), "caller hung up");
        assert!(
            !a.still_valid(&q(Some(2), None, None)),
            "a different call rings"
        );
        assert!(
            !a.still_valid(&q(None, Some(1), None)),
            "already answered: no second answer"
        );
        let hold = Hold(2);
        assert!(hold.still_valid(&q(None, Some(2), Some(3))));
        assert!(
            !hold.still_valid(&q(None, Some(2), None)),
            "held call vanished"
        );
        assert!(
            !Unhold(3).still_valid(&q(None, Some(2), Some(3))),
            "another call is active"
        );
        assert!(!ToggleMute.still_valid(&q(None, Some(2), Some(3))));
    }
}
