// SPDX-License-Identifier: GPL-2.0-or-later
//! Mobile data of the other SIM, only with the consent of the user.
//!
//! The user chooses the SIM for mobile data. With a separate consent the
//! other one may stand in for it for a while: during a call of the other
//! SIM, or while the chosen SIM has no network. The choice itself is never
//! touched, and data comes back to it. A SIM whose mobile data the user has
//! turned off neither lends nor borrows. The caller owns the clock, the
//! modem, the files and the bus.
#![forbid(unsafe_code)]
pub use a22x_telephony::subscription::{Binding, Slot};

const SEC: u64 = 1_000_000_000;
/// A call which is just being answered. A short one moves nothing.
const CALL_NS: u64 = 2 * SEC;
/// The end of a call is several reports of the modem.
const CALM_NS: u64 = 3 * SEC;
/// AOSP, `auto_data_switch_availability_stability_time_threshold_millis`.
pub const STEADY_NS: u64 = 10 * SEC;
/// The chosen SIM has to keep its network for this long before the data
/// returns. At the edge of a network the time doubles with each return
/// which did not last.
pub const HOME_NS: u64 = 20 * SEC;
pub const HOME_MOST_NS: u64 = 320 * SEC;
/// A return which held for this long has lasted.
pub const LASTED_NS: u64 = 600 * SEC;
/// From the start of a loan to data on the other SIM.
pub const MOVE_NS: u64 = 45 * SEC;
/// After a loan which led to no data.
pub const PAUSE_NS: u64 = 600 * SEC;
/// The offer during a call of the other SIM.
const OFFER_NS: u64 = 5 * SEC;

pub const fn peer(slot: Slot) -> Slot {
    match slot {
        Slot::One => Slot::Two,
        Slot::Two => Slot::One,
    }
}

/// What the user allowed. Everything is off until then.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rules {
    /// Data of the SIM which is in a call.
    pub during_call: bool,
    /// Data of the other SIM while the chosen one has no network.
    pub automatic: bool,
    /// Ask during a call instead.
    pub offer: bool,
    /// Also when the other SIM is roaming.
    pub roaming: bool,
}

impl Rules {
    pub fn text(self) -> String {
        let words = [
            (self.during_call, "call"),
            (self.automatic, "automatic"),
            (self.offer, "offer"),
            (self.roaming, "roaming"),
        ];
        let list: Vec<&str> = words.iter().filter(|w| w.0).map(|w| w.1).collect();
        format!("1 {}\n", list.join(" "))
    }

    /// Nothing of an unreadable file is a consent.
    pub fn parse(text: &str) -> Self {
        let mut rules = Self::default();
        let Some(list) = text.strip_suffix('\n').and_then(|t| t.strip_prefix("1 ")) else {
            return rules;
        };
        for word in list.split(' ').filter(|w| !w.is_empty()) {
            match word {
                "call" => rules.during_call = true,
                "automatic" => rules.automatic = true,
                "offer" => rules.offer = true,
                "roaming" => rules.roaming = true,
                _ => return Self::default(),
            }
        }
        rules
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Line {
    /// A mark of the present card which holds until the phone restarts.
    pub card: Option<u64>,
    pub registered: bool,
    pub roaming: bool,
    /// The network gives it mobile data.
    pub packet: bool,
    /// The switch for mobile data of this SIM. None: not read just now.
    pub allowed: Option<bool>,
    /// An answered call, also a held one.
    pub call: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub lines: [Line; 2],
    /// The SIM which the user chose for mobile data.
    pub chosen: Option<Slot>,
    /// The SIM which has a working mobile data connection.
    pub connected: Option<Slot>,
    /// Mobile data and the radio are on.
    pub data_on: bool,
    /// Any call, also one which is still ringing or dialed.
    pub any_call: bool,
    /// An emergency call, or work which must not be disturbed.
    pub hold: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    Call,
    Lost,
}

impl Why {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Call => "call",
            Self::Lost => "no-network",
        }
    }
}

/// The other SIM stands in for `home`, for these two cards only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Loan {
    pub home: Slot,
    pub cards: [u64; 2],
    pub why: Why,
}

impl Loan {
    /// The SIM which has the data for this time.
    pub const fn slot(self) -> Slot {
        peer(self.home)
    }
}

#[derive(Default)]
pub struct Share {
    loan: Option<Loan>,
    /// Data has worked on the other SIM since the loan began.
    worked: bool,
    began: u64,
    seen: Option<Slot>,
    good: [Option<u64>; 2],
    bad: [Option<u64>; 2],
    talk: [Option<u64>; 2],
    calm: Option<u64>,
    pause: u64,
    /// The end of the last loan for want of a network, and how long the
    /// network has to be back before the next return.
    returned: Option<u64>,
    patience: u64,
    /// The user chose this SIM while it had no network. It has to work once
    /// before the data leaves it again without being asked.
    veto: Option<Slot>,
    /// The answer of the user to the offer, for this call only.
    granted: Option<Slot>,
    declined: bool,
    wake: Option<u64>,
}

fn since(mark: &mut Option<u64>, holds: bool, now: u64) {
    if holds {
        mark.get_or_insert(now);
    } else {
        *mark = None;
    }
}

impl Share {
    pub fn loan(&self) -> Option<Loan> {
        self.loan
    }

    /// The user wants the SIM of this call for its duration.
    pub fn grant(&mut self, slot: Slot) -> bool {
        let talking = self.talk[slot as usize].is_some();
        if talking {
            self.granted = Some(slot);
        }
        talking
    }

    pub fn decline(&mut self) {
        self.declined = true;
    }

    fn held(&mut self, at: Option<u64>, long: u64, now: u64) -> bool {
        let Some(at) = at else {
            return false;
        };
        let due = at.saturating_add(long);
        if now < due {
            self.wake = Some(self.wake.map_or(due, |w| w.min(due)));
        }
        now >= due
    }

    fn follow(&mut self, now: u64, view: &View, rules: Rules) {
        for i in 0..2 {
            let line = &view.lines[i];
            let usable = line.card.is_some()
                && line.registered
                && line.packet
                && (rules.roaming || !line.roaming);
            since(&mut self.good[i], usable, now);
            since(
                &mut self.bad[i],
                line.card.is_some() && !line.registered,
                now,
            );
            since(&mut self.talk[i], line.call, now);
        }
        since(&mut self.calm, !view.any_call, now);
        if !view.any_call {
            (self.granted, self.declined) = (None, false);
        }
        // Only the user changes the choice. It ends every loan.
        if let Some(chosen) = view.chosen.filter(|c| self.seen != Some(*c)) {
            if self.seen.replace(chosen).is_some() {
                self.loan = None;
                self.granted = None;
                self.returned = None;
                self.veto = self.bad[chosen as usize].map(|_| chosen);
            }
        }
        if let Some(loan) = self.loan {
            self.worked |= view.connected == Some(loan.slot());
        }
        if let Some(slot) = self.veto {
            if self.good[slot as usize].is_some_and(|at| now.saturating_sub(at) >= STEADY_NS) {
                self.veto = None;
            }
        }
    }

    /// Once per turn of the caller, and at `deadline_ns` at the latest. The
    /// caller lets the SIM of `loan` stand in, or the chosen one again.
    pub fn turn(&mut self, now: u64, view: &View, rules: Rules) -> Option<Loan> {
        self.wake = None;
        self.follow(now, view, rules);
        match self.loan {
            Some(loan) => {
                if self.over(now, view, rules, loan) {
                    self.loan = None;
                }
            }
            None => self.loan = self.borrow(now, view, rules),
        }
        self.loan
    }

    fn borrow(&mut self, now: u64, view: &View, rules: Rules) -> Option<Loan> {
        let home = view.chosen?;
        let other = peer(home);
        let (from, to) = (view.lines[home as usize], view.lines[other as usize]);
        let cards = [view.lines[0].card?, view.lines[1].card?];
        if view.hold || !view.data_on || [from, to].iter().any(|l| l.allowed != Some(true)) {
            return None;
        }
        if now < self.pause {
            self.wake = Some(self.pause);
            return None;
        }
        self.good[other as usize]?;
        let asked = rules.during_call || self.granted == Some(other);
        let why = if asked && !from.call && self.held(self.talk[other as usize], CALL_NS, now) {
            Why::Call
        } else if rules.automatic
            && !view.any_call
            && self.veto.is_none()
            && self.held(self.bad[home as usize], STEADY_NS, now)
            && self.held(self.good[other as usize], STEADY_NS, now)
        {
            let lasted = self
                .returned
                .is_none_or(|at| now.saturating_sub(at) >= LASTED_NS);
            self.patience = if lasted {
                HOME_NS
            } else {
                self.patience.saturating_mul(2).min(HOME_MOST_NS)
            };
            Why::Lost
        } else {
            return None;
        };
        (self.worked, self.began) = (false, now);
        Some(Loan { home, cards, why })
    }

    /// Whether the data goes back to the chosen SIM now.
    fn over(&mut self, now: u64, view: &View, rules: Rules, loan: Loan) -> bool {
        let (home, other) = (loan.home as usize, loan.slot() as usize);
        // Another card, or no mobile data: there is nothing left to lend.
        if view
            .lines
            .iter()
            .zip(loan.cards)
            .any(|(l, c)| l.card != Some(c))
            || view.lines.iter().any(|l| l.allowed == Some(false))
            || !view.data_on
        {
            return true;
        }
        if view.hold {
            return false;
        }
        if !self.worked && self.held(Some(self.began), MOVE_NS, now) {
            self.pause = now.saturating_add(PAUSE_NS);
            return true;
        }
        match loan.why {
            // Hanging up is enough, whatever the rules say by now.
            Why::Call => !view.lines[other].call && self.held(self.calm, CALM_NS, now),
            Why::Lost if view.any_call => false,
            Why::Lost => {
                let refused = !rules.automatic || !rules.roaming && view.lines[other].roaming;
                let back = self.held(self.good[home], self.patience, now);
                if back {
                    self.returned = Some(now);
                }
                refused || back
            }
        }
    }

    /// The SIM which could carry the data during its call, if the user
    /// wants to be asked and has not answered yet.
    pub fn offer(&mut self, now: u64, view: &View, rules: Rules) -> Option<Slot> {
        let home = view.chosen?;
        let other = peer(home);
        let (from, line) = (view.lines[home as usize], view.lines[other as usize]);
        let fits = rules.offer
            && !rules.during_call
            && !self.declined
            && self.granted.is_none()
            && self.loan.is_none()
            && now >= self.pause
            && view.data_on
            && !view.hold
            && from.allowed == Some(true)
            && line.allowed == Some(true)
            && !from.call
            && self.good[other as usize].is_some();
        (fits && self.held(self.talk[other as usize], OFFER_NS, now)).then_some(other)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.wake
    }
}
