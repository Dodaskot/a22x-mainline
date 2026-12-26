//! Ringtone, vibration and ring output (A11Y-08/09/10/24/27/28, AUDIO-26..29).
//!
//! Settings are keyed by an opaque line value `L`; nothing here knows slot
//! numbers or operators. A line without its own setting uses the general one,
//! and a missing sound resource falls back to the general tone, then to the
//! built-in default, never to silence by accident.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tone {
    /// Built-in default melody.
    Default,
    /// Explicit user choice of "no sound" (visual alert only).
    Silent,
    /// Index into the caller's sound catalogue.
    Sound(u32),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Setting {
    pub tone: Option<Tone>,
    pub vibrate: Option<bool>,
    /// Vibration pattern id; 0 is the intensity-zero "no pulse" pattern.
    pub pattern: Option<u8>,
    pub ramp: Option<bool>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Resolved {
    pub tone: Tone,
    pub vibrate: bool,
    pub pattern: u8,
    pub ramp: bool,
}

/// The ramp switch is unavailable while vibration is off or the pattern has no
/// pulse, and a stored "on" does not act then.
pub fn ramp_available(vibrate: bool, pattern: u8) -> bool {
    vibrate && pattern != 0
}

pub fn resolve(
    line: Option<&Setting>,
    general: &Setting,
    exists: impl Fn(u32) -> bool,
) -> Resolved {
    let pick = |f: fn(&Setting) -> Option<Tone>| {
        for s in [line, Some(general)].into_iter().flatten() {
            match f(s) {
                Some(Tone::Sound(i)) if !exists(i) => continue,
                Some(t) => return t,
                None => {}
            }
        }
        Tone::Default
    };
    let tone = pick(|s| s.tone);
    let get = |f: fn(&Setting) -> Option<bool>| line.and_then(f).or_else(|| f(general));
    let vibrate = get(|s| s.vibrate).unwrap_or(true);
    let pattern = line
        .and_then(|s| s.pattern)
        .or(general.pattern)
        .unwrap_or(1);
    let ramp = get(|s| s.ramp).unwrap_or(false) && ramp_available(vibrate, pattern);
    Resolved {
        tone,
        vibrate,
        pattern,
        ramp,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Profile {
    Sound,
    Vibrate,
    Silent,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Headset {
    None,
    Wired,
    HandsFree,
    HearingAid,
    /// Present but the output cannot be used now (link lost, recording).
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Inputs {
    pub profile: Profile,
    pub headset: Headset,
    /// "Ring on the headset even when the phone is silent."
    pub headset_when_silent: bool,
    /// The user silenced this ring with a key.
    pub silenced: bool,
    /// The call still rings now (not answered, ended or replaced).
    pub ringing: bool,
    /// Another call is active or held: only the short waiting alert.
    pub other_live: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Plan {
    pub phone_tone: bool,
    pub vibrate: bool,
    pub headset_tone: bool,
    pub waiting_beep: bool,
}

/// Recomputed on every change (plug, unplug, silence key, call end): a plug
/// event in the middle of a ring only changes the plan; a ring that ended gets
/// an empty plan, so nothing restarts afterwards.
pub fn plan(i: &Inputs) -> Plan {
    if !i.ringing || i.silenced {
        return Plan::default();
    }
    let usable = matches!(
        i.headset,
        Headset::Wired | Headset::HandsFree | Headset::HearingAid
    );
    if i.other_live {
        return Plan {
            waiting_beep: i.profile != Profile::Silent,
            vibrate: i.profile == Profile::Vibrate,
            ..Plan::default()
        };
    }
    Plan {
        phone_tone: i.profile == Profile::Sound,
        vibrate: i.profile != Profile::Silent,
        headset_tone: usable && (i.profile == Profile::Sound || i.headset_when_silent),
        waiting_beep: false,
    }
}

/// Only one player may own the background sound of an incoming call
/// (AUDIO-28) and only one party may hold the voice focus of the call screen
/// (AUDIO-29). The first claim wins, the same owner may claim again, and the
/// claim ends with the call.
#[derive(Clone, Copy, Debug)]
pub struct Owner<T, W> {
    held: Option<(T, W)>,
}

impl<T, W> Default for Owner<T, W> {
    fn default() -> Self {
        Self { held: None }
    }
}

impl<T: Copy + Eq, W: Copy + Eq> Owner<T, W> {
    pub fn claim(&mut self, call: T, who: W) -> bool {
        match self.held {
            Some((c, w)) if c == call => w == who,
            _ => {
                self.held = Some((call, who));
                true
            }
        }
    }
    pub fn holder(&self) -> Option<(T, W)> {
        self.held
    }
    pub fn release(&mut self, call: T, who: W) -> bool {
        if self.held == Some((call, who)) {
            self.held = None;
            true
        } else {
            false
        }
    }
    /// The call ended: whoever held it, the claim goes away.
    pub fn call_ended(&mut self, call: T) {
        if self.held.is_some_and(|h| h.0 == call) {
            self.held = None;
        }
    }
}

/// One tactile pulse per accepted key press (A11Y-10). A held key's repeats
/// and the up edge give nothing; the setting is read on each press.
#[derive(Clone, Copy, Debug, Default)]
pub struct Keypad {
    down: bool,
}

impl Keypad {
    pub fn down(&mut self, enabled: bool) -> bool {
        let first = !self.down;
        self.down = true;
        first && enabled
    }
    pub fn up(&mut self) {
        self.down = false;
    }
}

/// Result of the sound picker for one line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Picked {
    /// The editor gave no answer or was cancelled: nothing changes.
    Cancelled,
    /// The user deliberately chose "no sound".
    NoSound,
    Chosen(u32),
}

/// New tone for the edited line only. Other lines are never touched here.
pub fn apply_pick(previous: Option<Tone>, picked: Picked) -> Option<Tone> {
    match picked {
        Picked::Cancelled => previous,
        Picked::NoSound => Some(Tone::Silent),
        Picked::Chosen(i) => Some(Tone::Sound(i)),
    }
}

/// Call-sound personalisation is offered only while no line is busy and
/// nothing rings (A11Y-28). A call that arrives while editing closes it.
pub fn personalise_allowed(any_call: bool, ringing: bool) -> bool {
    !any_call && !ringing
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(tone: Option<Tone>) -> Setting {
        Setting {
            tone,
            ..Setting::default()
        }
    }

    #[test]
    fn each_line_has_its_own_tone() {
        let general = s(Some(Tone::Sound(1)));
        let line_a = s(Some(Tone::Sound(7)));
        let line_b = s(Some(Tone::Silent));
        let all = |_: u32| true;
        assert_eq!(resolve(Some(&line_a), &general, all).tone, Tone::Sound(7));
        assert_eq!(resolve(Some(&line_b), &general, all).tone, Tone::Silent);
        assert_eq!(
            resolve(None, &general, all).tone,
            Tone::Sound(1),
            "unknown line"
        );
        assert_eq!(
            resolve(Some(&Setting::default()), &general, all).tone,
            Tone::Sound(1)
        );
    }

    #[test]
    fn missing_resource_falls_back_not_to_silence() {
        let general = s(Some(Tone::Sound(1)));
        let line = s(Some(Tone::Sound(7)));
        assert_eq!(
            resolve(Some(&line), &general, |i| i == 1).tone,
            Tone::Sound(1)
        );
        assert_eq!(
            resolve(Some(&line), &general, |_| false).tone,
            Tone::Default
        );
    }

    #[test]
    fn vibration_and_ramp_follow_the_pattern() {
        let on = Setting {
            vibrate: Some(true),
            pattern: Some(2),
            ramp: Some(true),
            ..Setting::default()
        };
        assert!(resolve(None, &on, |_| true).ramp);
        let off = Setting {
            vibrate: Some(false),
            ..on
        };
        assert!(
            !resolve(None, &off, |_| true).ramp,
            "ramp unavailable without vibration"
        );
        let zero = Setting {
            pattern: Some(0),
            ..on
        };
        assert!(!resolve(None, &zero, |_| true).ramp, "zero intensity");
        let line = Setting {
            vibrate: Some(false),
            ..Setting::default()
        };
        let r = resolve(Some(&line), &on, |_| true);
        assert!(
            !r.vibrate && !r.ramp && r.pattern == 2,
            "line overrides vibration only"
        );
        assert!(!ramp_available(false, 3) && !ramp_available(true, 0) && ramp_available(true, 3));
    }

    fn base() -> Inputs {
        Inputs {
            profile: Profile::Sound,
            headset: Headset::None,
            headset_when_silent: false,
            silenced: false,
            ringing: true,
            other_live: false,
        }
    }

    #[test]
    fn silent_profile_rings_only_on_an_allowed_usable_headset() {
        let silent = Inputs {
            profile: Profile::Silent,
            ..base()
        };
        assert_eq!(plan(&silent), Plan::default());
        let wired = Inputs {
            headset: Headset::Wired,
            headset_when_silent: true,
            ..silent
        };
        assert_eq!(
            plan(&wired),
            Plan {
                headset_tone: true,
                ..Plan::default()
            }
        );
        assert!(
            !plan(&Inputs {
                headset_when_silent: false,
                ..wired
            })
            .headset_tone
        );
        for h in [Headset::Unavailable, Headset::None] {
            assert!(
                !plan(&Inputs {
                    headset: h,
                    ..wired
                })
                .headset_tone,
                "{h:?}"
            );
        }
        for h in [Headset::HandsFree, Headset::HearingAid] {
            assert!(
                plan(&Inputs {
                    headset: h,
                    ..wired
                })
                .headset_tone,
                "{h:?}"
            );
        }
    }

    #[test]
    fn plug_in_mid_ring_changes_plan_and_end_stops_everything() {
        let ring = base();
        assert!(plan(&ring).phone_tone && !plan(&ring).headset_tone);
        let plugged = Inputs {
            headset: Headset::Wired,
            ..ring
        };
        assert!(plan(&plugged).phone_tone && plan(&plugged).headset_tone);
        let unplugged = Inputs {
            headset: Headset::None,
            ..plugged
        };
        assert!(!plan(&unplugged).headset_tone);
        assert_eq!(
            plan(&Inputs {
                ringing: false,
                ..plugged
            }),
            Plan::default(),
            "no restart after answer or end"
        );
        assert_eq!(
            plan(&Inputs {
                silenced: true,
                ..plugged
            }),
            Plan::default()
        );
    }

    #[test]
    fn profiles_and_waiting_alert() {
        let v = Inputs {
            profile: Profile::Vibrate,
            ..base()
        };
        assert_eq!(
            plan(&v),
            Plan {
                vibrate: true,
                ..Plan::default()
            }
        );
        let waiting = Inputs {
            other_live: true,
            ..base()
        };
        assert_eq!(
            plan(&waiting),
            Plan {
                waiting_beep: true,
                ..Plan::default()
            }
        );
        let wv = Inputs {
            other_live: true,
            profile: Profile::Vibrate,
            ..base()
        };
        assert_eq!(
            plan(&wv),
            Plan {
                waiting_beep: true,
                vibrate: true,
                ..Plan::default()
            }
        );
        assert_eq!(
            plan(&Inputs {
                other_live: true,
                profile: Profile::Silent,
                ..base()
            }),
            Plan::default()
        );
    }

    #[test]
    fn one_owner_per_call() {
        let mut o: Owner<u8, char> = Owner::default();
        assert!(o.claim(1, 'u'));
        assert!(o.claim(1, 'u'), "same owner again");
        assert!(!o.claim(1, 's'), "second player refused");
        assert!(!o.release(1, 's'));
        o.call_ended(1);
        assert!(o.claim(1, 's'));
        assert!(o.claim(2, 'u'), "a new call replaces a stale claim");
        assert!(o.release(2, 'u') && o.holder().is_none());
    }

    #[test]
    fn keypad_pulse_once_per_press() {
        let mut k = Keypad::default();
        assert!(k.down(true));
        assert!(!k.down(true), "auto-repeat");
        k.up();
        assert!(!k.down(false), "setting off");
        k.up();
        assert!(k.down(true), "setting change applies on the next press");
    }

    #[test]
    fn picker_results() {
        let prev = Some(Tone::Sound(4));
        assert_eq!(
            apply_pick(prev, Picked::Cancelled),
            prev,
            "cancel keeps the old sound"
        );
        assert_eq!(apply_pick(None, Picked::Cancelled), None);
        assert_eq!(
            apply_pick(prev, Picked::NoSound),
            Some(Tone::Silent),
            "silence is a choice"
        );
        assert_eq!(apply_pick(prev, Picked::Chosen(8)), Some(Tone::Sound(8)));
    }

    #[test]
    fn personalise_only_when_free() {
        assert!(personalise_allowed(false, false));
        assert!(!personalise_allowed(true, false));
        assert!(!personalise_allowed(false, true));
    }
}
