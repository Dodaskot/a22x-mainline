//! Pure projections of Modemd.ims_lane, ims_enabled, ims_poll and ims_eof.
//! The MM owner supplies a coherent sample, selects the lane(s), performs
//! authorization and owns all restart decisions.
use crate::{Binding, Slot};
const SECOND: u64 = 1_000_000_000;

/// The stock single voice-lane selection. No files are opened here.
pub fn selected_lane(sim2_present: bool, voice_sim: Option<&str>) -> Slot {
    if sim2_present && voice_sim.map(str::trim) == Some("2") {
        Slot::Two
    } else {
        Slot::One
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Default)]
pub struct Demand {
    pub selected: bool,
    pub switch_on: bool,
    pub radio_blocked: bool,
    pub sim_ready: bool,
    pub standalone_call: bool,
    pub interface_helper: bool,
    pub interface_retry: bool,
    pub sim2_ready: bool,
}

impl Demand {
    pub(crate) fn live(self, old: Binding, closing: bool) -> Decision {
        if closing || !self.enabled() {
            Decision::Stop(old)
        } else {
            Decision::Running(old)
        }
    }
    pub fn enabled(self) -> bool {
        self.selected && self.switch_on && !self.radio_blocked && self.sim_ready
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Wait {
    Standalone,
    Helper,
    Cooldown { until_ns: u64 },
    Interface,
    Draining,
    Uncertain,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    Disabled,
    /// A planned shutdown of the same owner.
    Stop(Binding),
    /// The prior generation is no longer authorized, even for cleanup.
    Revoke(Binding),
    Running(Binding),
    Wait(Wait),
    /// A fresh admission and an explicit attach are still required.
    Start,
}

const SOON_NS: u64 = 2 * SECOND;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cooldown {
    pub(crate) started: Option<u64>,
    next: u64,
    until: u64,
    /// When the pause was cut short the last time.
    soon: Option<u64>,
}
impl Default for Cooldown {
    fn default() -> Self {
        Self {
            started: None,
            next: 30,
            until: 0,
            soon: None,
        }
    }
}
impl Cooldown {
    pub fn until_ns(self) -> Option<u64> {
        (self.until != 0).then_some(self.until)
    }
    pub fn next_seconds(self) -> u64 {
        self.next
    }
    pub(crate) fn started(&mut self, now: u64) {
        self.started = Some(now);
        self.until = 0;
    }
    pub(crate) fn failure(&mut self, now: u64) {
        self.until = now.saturating_add(self.next * SECOND);
        self.next = (2 * self.next).min(600);
    }
    /// The lost client has left a sound in the modem, and only the next one
    /// can end it. It comes at once, but a modem which stays silent does not
    /// get a client every few seconds for it.
    pub(crate) fn soon(&mut self, now: u64) {
        let again = |last: u64| now.saturating_sub(last) >= 600 * SECOND;
        if self.until > now && self.soon.is_none_or(again) {
            self.until = now.saturating_add(SOON_NS);
            self.soon = Some(now);
        }
    }
    pub(crate) fn exited(&mut self, now: u64, planned: bool) {
        if planned {
            *self = Self {
                soon: self.soon,
                ..Self::default()
            };
            return;
        }
        if self
            .started
            .take()
            .is_some_and(|start| now.saturating_sub(start) > 600 * SECOND)
        {
            self.next = 30;
        }
        self.failure(now);
    }
    pub(crate) fn candidate(self, slot: Slot, now: u64, d: Demand) -> Decision {
        if !d.enabled() {
            return Decision::Disabled;
        }
        if d.standalone_call {
            return Decision::Wait(Wait::Standalone);
        }
        if d.interface_helper || d.interface_retry {
            return Decision::Wait(Wait::Helper);
        }
        if let Some(until_ns) = self.until_ns().filter(|&t| t > now) {
            return Decision::Wait(Wait::Cooldown { until_ns });
        }
        if slot == Slot::Two && !d.sim2_ready {
            return Decision::Wait(Wait::Interface);
        }
        Decision::Start
    }
}

#[test]
fn unplanned_exit_does_not_replace_a_fresh_admission() {
    let demand = Demand {
        selected: true,
        switch_on: true,
        sim_ready: true,
        sim2_ready: true,
        ..Demand::default()
    };
    for slot in Slot::ALL {
        let mut cooldown = Cooldown::default();
        let mut now = 0;
        for delay in [30, 60, 120, 240, 480, 600, 600] {
            cooldown.started(now);
            now += SECOND;
            cooldown.exited(now, false);
            let until_ns = now + delay * SECOND;
            assert_eq!(
                cooldown.candidate(slot, until_ns - 1, demand),
                Decision::Wait(Wait::Cooldown { until_ns })
            );
            now = until_ns;
            assert_eq!(
                cooldown.candidate(
                    slot,
                    now,
                    Demand {
                        switch_on: false,
                        ..demand
                    }
                ),
                Decision::Disabled
            );
            assert_eq!(
                cooldown.candidate(
                    slot,
                    now,
                    Demand {
                        standalone_call: true,
                        ..demand
                    }
                ),
                Decision::Wait(Wait::Standalone)
            );
            if slot == Slot::Two {
                assert_eq!(
                    cooldown.candidate(
                        slot,
                        now,
                        Demand {
                            sim2_ready: false,
                            ..demand
                        }
                    ),
                    Decision::Wait(Wait::Interface)
                );
            }
            assert_eq!(cooldown.candidate(slot, now, demand), Decision::Start);
        }
        cooldown.started(now);
        now += 601 * SECOND;
        cooldown.exited(now, false);
        assert_eq!(cooldown.until_ns(), Some(now + 30 * SECOND));
        cooldown.exited(now, true);
        assert_eq!(cooldown, Cooldown::default());
    }
}
