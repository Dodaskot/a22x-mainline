//! Start-of-call and end-of-call cues (AUDIO-24, AUDIO-25) and the
//! reassessment after a Wi-Fi handover (AUDIO-23).
//!
//! The connect cue belongs to the alerting stage of one call attempt: it plays
//! once, only while that call is still alerting, and a late request for an
//! earlier attempt is dropped. The end cue plays once per call, not for a
//! call that never connected, not when the setting is off, and not for the
//! voicemail/answering exception. "Connect" in the stock name does not mean the
//! other side answered; the cue marks the alerting stage.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stage {
    Alerting,
    Active,
    Ended,
}

#[derive(Clone, Copy, Debug)]
pub struct Cues<T> {
    connect: Option<T>,
    ended: Option<T>,
}

impl<T> Default for Cues<T> {
    fn default() -> Self {
        Self {
            connect: None,
            ended: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EndSettings {
    pub end_tone: bool,
    /// The call was handled by the answering machine / voicemail path.
    pub voicemail: bool,
    /// The call reached the active state at least once.
    pub was_active: bool,
}

impl<T: Copy + Eq> Cues<T> {
    /// `enabled`: the connect-cue setting. `now_stage`: the stage of `call` at
    /// the moment of playing, which may already be later than at request time.
    pub fn connect(&mut self, call: T, now_stage: Stage, enabled: bool) -> bool {
        if !enabled || now_stage != Stage::Alerting || self.connect == Some(call) {
            return false;
        }
        self.connect = Some(call);
        true
    }

    /// Two end events for one call play one cue.
    pub fn end(&mut self, call: T, s: EndSettings) -> bool {
        if self.ended == Some(call) {
            return false;
        }
        self.ended = Some(call);
        s.end_tone && s.was_active && !s.voicemail
    }

    /// A new attempt reusing an old identity starts clean.
    pub fn forget(&mut self, call: T) {
        if self.connect == Some(call) {
            self.connect = None;
        }
        if self.ended == Some(call) {
            self.ended = None;
        }
    }
}

/// After the transport changed (cellular to Wi-Fi and back) the voice path is
/// assessed again, but no cue and no ringtone is created for it: only a call
/// that is still live keeps its route; a finished call gets nothing new.
pub fn reassess_after_handover(live: bool, ringing: bool) -> Handover {
    match (live, ringing) {
        (false, _) => Handover::Nothing,
        (true, true) => Handover::KeepRing,
        (true, false) => Handover::RecheckRoute,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Handover {
    Nothing,
    /// Ring continues; do not start a second ringtone.
    KeepRing,
    RecheckRoute,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_cue_once_per_call_and_only_while_alerting() {
        let mut c = Cues::default();
        assert!(!c.connect(1u8, Stage::Alerting, false), "setting off");
        assert!(c.connect(1, Stage::Alerting, true));
        assert!(!c.connect(1, Stage::Alerting, true), "same stage twice");
        assert!(
            !c.connect(2, Stage::Active, true),
            "answered before the cue"
        );
        assert!(!c.connect(3, Stage::Ended, true), "ended before the cue");
        assert!(c.connect(2, Stage::Alerting, true), "next attempt plays");
    }

    #[test]
    fn end_cue_rules() {
        let s = EndSettings {
            end_tone: true,
            voicemail: false,
            was_active: true,
        };
        let mut c = Cues::default();
        assert!(c.end(1u8, s));
        assert!(!c.end(1, s), "second end event of one call");
        assert!(!c.end(
            2,
            EndSettings {
                end_tone: false,
                ..s
            }
        ));
        assert!(!c.end(
            3,
            EndSettings {
                voicemail: true,
                ..s
            }
        ));
        assert!(
            !c.end(
                4,
                EndSettings {
                    was_active: false,
                    ..s
                }
            ),
            "never connected"
        );
        assert!(c.end(5, s));
    }

    #[test]
    fn forget_allows_identity_reuse() {
        let s = EndSettings {
            end_tone: true,
            voicemail: false,
            was_active: true,
        };
        let mut c = Cues::default();
        assert!(c.connect(1u8, Stage::Alerting, true) && c.end(1, s));
        c.forget(1);
        assert!(c.connect(1, Stage::Alerting, true) && c.end(1, s));
    }

    #[test]
    fn handover_creates_nothing_new() {
        assert_eq!(reassess_after_handover(false, false), Handover::Nothing);
        assert_eq!(reassess_after_handover(false, true), Handover::Nothing);
        assert_eq!(reassess_after_handover(true, true), Handover::KeepRing);
        assert_eq!(reassess_after_handover(true, false), Handover::RecheckRoute);
    }
}
