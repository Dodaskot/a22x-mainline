//! Which voice device carries the call (AUDIO-05, 08, 20, 21, 22, DIAL-10).
//!
//! A device offers the call route only through a connected voice (hands-free)
//! profile with a working speaker/microphone pair. A music profile, a watch
//! without voice, a half pair and a node in error never do. With several valid
//! devices the caller must choose; an equal-looking name is not an identity.
//! The chosen identity is dropped when that device loses its voice profile, so
//! no stale "active" mark outlives the output.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Candidate<K> {
    /// Stable identity (never the display name).
    pub key: K,
    pub connected: bool,
    pub voice_profile: bool,
    pub has_speaker: bool,
    pub has_microphone: bool,
    pub node_error: bool,
    /// Voice codec in the pair is one the route can run (HD or narrow).
    pub codec_supported: bool,
    /// LE voice transport. Counted only where `le_voice_ready` says it works.
    pub le_audio: bool,
}

impl<K> Candidate<K> {
    pub fn usable(&self, le_voice_ready: bool) -> bool {
        self.connected
            && self.voice_profile
            && self.has_speaker
            && self.has_microphone
            && !self.node_error
            && self.codec_supported
            && (!self.le_audio || le_voice_ready)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Choice<K> {
    /// No usable device: nothing is activated.
    None,
    One(K),
    /// Several usable devices and no valid pick: ask, never guess.
    Ask,
}

#[derive(Clone, Copy, Debug)]
pub struct Selector<K> {
    pick: Option<K>,
}

impl<K> Default for Selector<K> {
    fn default() -> Self {
        Self { pick: None }
    }
}

impl<K: Copy + Eq> Selector<K> {
    pub fn pick(&mut self, key: K) {
        self.pick = Some(key);
    }
    pub fn picked(&self) -> Option<K> {
        self.pick
    }
    pub fn clear(&mut self) {
        self.pick = None;
    }

    /// Evaluate the present devices. A pick that is no longer usable is
    /// cleared, so it cannot come back on its own when the device returns.
    pub fn choose(&mut self, devices: &[Candidate<K>], le_voice_ready: bool) -> Choice<K> {
        let usable = |k: K| {
            devices
                .iter()
                .any(|d| d.key == k && d.usable(le_voice_ready))
        };
        if let Some(k) = self.pick {
            if usable(k) {
                return Choice::One(k);
            }
            self.pick = None;
        }
        let mut found = devices
            .iter()
            .filter(|d| d.usable(le_voice_ready))
            .map(|d| d.key);
        match (found.next(), found.next()) {
            (None, _) => Choice::None,
            (Some(k), None) => Choice::One(k),
            (Some(_), Some(_)) => Choice::Ask,
        }
    }
}

/// Audio-only profile settings never turn on the call button by themselves.
pub fn call_button_enabled(voice_profile: bool, busy: bool) -> bool {
    voice_profile && !busy
}

/// Bluetooth redial (DIAL-10). Use the line of the last call if it still
/// exists; if it vanished, or its identity moved, ask. Never substitute the
/// first candidate silently.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Redial<L> {
    Use(L),
    Ask,
    NothingToRedial,
}

pub fn redial<L: Copy + Eq>(last: Option<L>, present: &[L]) -> Redial<L> {
    match last {
        None => Redial::NothingToRedial,
        Some(l) if present.contains(&l) => Redial::Use(l),
        Some(_) => Redial::Ask,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(key: u8) -> Candidate<u8> {
        Candidate {
            key,
            connected: true,
            voice_profile: true,
            has_speaker: true,
            has_microphone: true,
            node_error: false,
            codec_supported: true,
            le_audio: false,
        }
    }

    #[test]
    fn only_a_complete_voice_pair_counts() {
        let mut s = Selector::default();
        for bad in [
            Candidate {
                voice_profile: false,
                ..dev(1)
            }, // music only
            Candidate {
                has_microphone: false,
                ..dev(1)
            }, // one side missing
            Candidate {
                has_speaker: false,
                ..dev(1)
            },
            Candidate {
                node_error: true,
                ..dev(1)
            },
            Candidate {
                codec_supported: false,
                ..dev(1)
            },
            Candidate {
                connected: false,
                ..dev(1)
            },
        ] {
            assert_eq!(s.choose(&[bad], true), Choice::None);
        }
        assert_eq!(s.choose(&[dev(1)], false), Choice::One(1));
    }

    #[test]
    fn a_watch_without_voice_is_never_activated() {
        let mut s = Selector::default();
        let watch = Candidate {
            voice_profile: false,
            ..dev(9)
        };
        assert_eq!(s.choose(&[watch], true), Choice::None);
        assert_eq!(s.choose(&[watch, dev(1)], true), Choice::One(1));
        assert_eq!(s.choose(&[watch], true), Choice::None, "headset left");
    }

    #[test]
    fn two_equal_devices_ask_then_follow_the_pick() {
        let mut s = Selector::default();
        let two = [dev(1), dev(2)];
        assert_eq!(s.choose(&two, true), Choice::Ask);
        s.pick(2);
        assert_eq!(s.choose(&two, true), Choice::One(2));
    }

    #[test]
    fn pick_that_disappears_is_forgotten_for_good() {
        let mut s = Selector::default();
        s.pick(2);
        assert_eq!(s.choose(&[dev(1)], true), Choice::One(1));
        assert_eq!(s.picked(), None);
        // device 2 comes back: not chosen on its own, two devices ask again
        assert_eq!(s.choose(&[dev(1), dev(2)], true), Choice::Ask);
        // lost between request and result
        s.pick(1);
        assert_eq!(
            s.choose(
                &[Candidate {
                    voice_profile: false,
                    ..dev(1)
                }],
                true
            ),
            Choice::None
        );
        assert_eq!(s.picked(), None);
    }

    #[test]
    fn le_audio_counts_only_when_voice_transport_is_ready() {
        let mut s = Selector::default();
        let le = Candidate {
            le_audio: true,
            ..dev(5)
        };
        assert_eq!(s.choose(&[le], false), Choice::None);
        assert_eq!(s.choose(&[le], true), Choice::One(5));
        assert_eq!(s.choose(&[le, dev(1)], false), Choice::One(1));
    }

    #[test]
    fn music_profile_does_not_enable_the_call_button() {
        assert!(!call_button_enabled(false, false), "music profile only");
        assert!(!call_button_enabled(true, true), "busy device");
        assert!(call_button_enabled(true, false));
    }

    #[test]
    fn redial_never_substitutes() {
        assert_eq!(redial(Some(2u8), &[1, 2]), Redial::Use(2));
        assert_eq!(redial(Some(2u8), &[1, 3]), Redial::Ask);
        assert_eq!(redial(None::<u8>, &[1]), Redial::NothingToRedial);
        assert_eq!(
            redial(Some(1u8), &[2, 1]),
            Redial::Use(1),
            "modem order irrelevant"
        );
    }
}
