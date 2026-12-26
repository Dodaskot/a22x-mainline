// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_data_share::{
    peer, Line, Rules, Share, Slot, View, Why, HOME_MOST_NS, HOME_NS, LASTED_NS, MOVE_NS, PAUSE_NS,
};
use Slot::{One, Two};

const SEC: u64 = 1_000_000_000;
const CALL: Rules = Rules {
    during_call: true,
    automatic: false,
    offer: false,
    roaming: false,
};
const AUTO: Rules = Rules {
    during_call: false,
    automatic: true,
    ..CALL
};
const OFFER: Rules = Rules {
    during_call: false,
    offer: true,
    ..CALL
};

const HOME: u64 = HOME_NS / SEC;

/// The modem lets a SIM stand in one second after it was asked to.
struct Phone {
    s: Share,
    now: u64,
    v: View,
    rules: Rules,
    /// The SIM with the data after each change.
    moves: Vec<Slot>,
    uses: Slot,
    works: [bool; 2],
}

impl Phone {
    fn at(home: Slot, rules: Rules) -> Self {
        let line = |card| Line {
            card: Some(card),
            registered: true,
            packet: true,
            allowed: Some(true),
            ..Line::default()
        };
        let mut p = Self {
            s: Share::default(),
            now: SEC,
            v: View {
                lines: [line(11), line(22)],
                chosen: Some(home),
                connected: Some(home),
                data_on: true,
                ..View::default()
            },
            rules,
            moves: vec![],
            uses: home,
            works: [true; 2],
        };
        p.pass(15);
        p
    }

    fn new(rules: Rules) -> Self {
        Self::at(One, rules)
    }

    fn pass(&mut self, seconds: u64) {
        for _ in 0..seconds {
            self.now += SEC;
            let i = self.uses as usize;
            self.v.connected = (self.works[i] && self.v.lines[i].registered).then_some(self.uses);
            self.v.any_call = self.v.lines.iter().any(|l| l.call);
            let loan = self.s.turn(self.now, &self.v, self.rules);
            let uses = loan.map_or(self.v.chosen.unwrap(), |l| l.slot());
            if uses != self.uses {
                self.uses = uses;
                self.moves.push(uses);
            }
        }
    }

    fn line(&mut self, slot: Slot) -> &mut Line {
        &mut self.v.lines[slot as usize]
    }

    fn moves(&mut self) -> Vec<Slot> {
        std::mem::take(&mut self.moves)
    }
}

#[test]
fn nothing_moves_without_consent() {
    assert_eq!(Rules::default().text(), "1 \n");
    for home in Slot::ALL {
        let mut p = Phone::at(home, Rules::default());
        p.line(peer(home)).call = true;
        p.pass(60);
        p.line(peer(home)).call = false;
        p.line(home).registered = false;
        p.pass(600);
        p.line(home).registered = true;
        p.pass(60);
        assert!(p.moves().is_empty() && p.s.loan().is_none());
        assert_eq!(p.s.deadline_ns(), None);
    }
}

#[test]
fn a_call_borrows_the_data_and_gives_it_back() {
    for home in Slot::ALL {
        let mut p = Phone::at(home, CALL);
        let other = peer(home);
        // A call of the SIM with the data changes nothing.
        p.line(home).call = true;
        p.pass(30);
        p.line(home).call = false;
        p.pass(5);
        assert!(p.moves().is_empty());
        p.line(other).call = true;
        p.pass(1);
        assert!(p.moves().is_empty());
        p.pass(60);
        assert_eq!(p.moves(), [other]);
        assert_eq!(p.s.loan().map(|l| (l.home, l.why)), Some((home, Why::Call)));
        p.line(other).call = false;
        p.pass(2);
        assert!(p.moves().is_empty());
        p.pass(10);
        assert_eq!(p.moves(), [home]);
        assert!(p.s.loan().is_none());
        p.pass(700);
        assert!(p.moves().is_empty());
    }
}

#[test]
fn a_missing_permission_or_network_keeps_the_data() {
    type Change = fn(&mut Phone);
    let changes: [Change; 10] = [
        |p| p.line(Two).allowed = Some(false),
        |p| p.line(Two).allowed = None,
        // Mobile data is off. No other SIM brings it back.
        |p| p.line(One).allowed = Some(false),
        |p| p.line(One).allowed = None,
        |p| p.line(Two).registered = false,
        |p| p.line(Two).packet = false,
        |p| p.line(Two).roaming = true,
        |p| p.line(Two).card = None,
        |p| p.v.data_on = false,
        |p| p.v.hold = true,
    ];
    for (i, change) in changes.into_iter().enumerate() {
        for rules in [CALL, AUTO] {
            let mut p = Phone::new(rules);
            change(&mut p);
            if rules.during_call {
                p.line(Two).call = true;
            } else {
                p.line(One).registered = false;
            }
            p.pass(120);
            assert!(p.moves().is_empty(), "{i} {rules:?}");
        }
    }
    // Roaming needs its own consent, and then it is enough.
    for rules in [CALL, AUTO] {
        let mut p = Phone::new(Rules {
            roaming: true,
            ..rules
        });
        p.line(Two).roaming = true;
        p.line(Two).call = rules.during_call;
        p.line(One).registered = rules.during_call;
        p.pass(15);
        assert_eq!(p.moves(), [Two]);
    }
}

#[test]
fn what_the_user_turns_off_ends_a_loan() {
    type Change = fn(&mut Phone);
    let changes: [Change; 5] = [
        |p| p.line(One).allowed = Some(false),
        |p| p.line(Two).allowed = Some(false),
        |p| p.v.data_on = false,
        |p| p.rules = Rules::default(),
        |p| p.line(Two).roaming = true,
    ];
    for (i, change) in changes.into_iter().enumerate() {
        let mut p = Phone::new(AUTO);
        p.line(One).registered = false;
        p.pass(15);
        assert_eq!(p.moves(), [Two]);
        // A profile which is read again says nothing for a moment.
        p.line(One).allowed = None;
        p.pass(3);
        p.line(One).allowed = Some(true);
        p.pass(3);
        assert!(p.moves().is_empty());
        change(&mut p);
        p.pass(1);
        assert_eq!(p.moves(), [One], "{i}");
        p.pass(300);
        assert!(p.moves().is_empty(), "{i}");
    }
}

#[test]
fn a_lost_network_moves_the_data_after_a_while_and_back() {
    let mut p = Phone::new(AUTO);
    for _ in 0..5 {
        // Gaps shorter than the threshold.
        p.line(One).registered = false;
        p.pass(9);
        p.line(One).registered = true;
        p.pass(3);
    }
    assert!(p.moves().is_empty());
    p.line(One).registered = false;
    p.pass(12);
    assert_eq!(p.moves(), [Two]);
    p.line(One).registered = true;
    p.pass(HOME - 5);
    p.line(One).registered = false;
    p.pass(60);
    assert!(p.moves().is_empty());
    p.line(One).registered = true;
    p.pass(HOME + 2);
    assert_eq!(p.moves(), [One]);
    assert!(p.s.loan().is_none());
}

#[test]
fn at_the_edge_of_a_network_the_returns_get_rarer() {
    let mut p = Phone::new(AUTO);
    let mut stays = vec![];
    for _ in 0..7 {
        p.line(One).registered = false;
        p.pass(12);
        assert_eq!(p.moves(), [Two]);
        p.line(One).registered = true;
        let mut n = 0;
        while p.moves().is_empty() {
            p.pass(1);
            n += 1;
            assert!(n < 1000);
        }
        stays.push(n - 1);
    }
    let most = HOME_MOST_NS / SEC;
    assert_eq!(stays, [20, 40, 80, 160, 320, most, most]);
    // A long quiet time forgets it.
    p.pass(LASTED_NS / SEC);
    p.line(One).registered = false;
    p.pass(12);
    p.line(One).registered = true;
    p.pass(HOME + 2);
    assert_eq!(p.moves(), [Two, One]);
}

#[test]
fn a_call_is_not_disturbed_by_a_lost_or_a_returned_network() {
    let mut p = Phone::new(AUTO);
    p.line(One).registered = false;
    p.line(Two).call = true;
    p.pass(300);
    assert!(p.moves().is_empty());
    p.line(Two).call = false;
    p.pass(2);
    assert_eq!(p.moves(), [Two]);
    p.line(Two).call = true;
    p.line(One).registered = true;
    p.pass(300);
    assert!(p.moves().is_empty());
    p.line(Two).call = false;
    p.pass(2);
    assert_eq!(p.moves(), [One]);
}

#[test]
fn the_user_always_wins() {
    let mut p = Phone::new(AUTO);
    p.line(One).registered = false;
    p.pass(15);
    assert_eq!(p.moves(), [Two]);
    // The SIM of the loan becomes the chosen one: nothing moves, nothing returns.
    p.v.chosen = Some(Two);
    p.pass(1);
    assert!(p.moves().is_empty() && p.s.loan().is_none());
    p.line(One).registered = true;
    p.pass(300);
    assert!(p.moves().is_empty());
    // A SIM chosen without a network stays without one until it has worked.
    p.line(One).registered = false;
    p.pass(3);
    p.v.chosen = Some(One);
    p.pass(300);
    assert_eq!(p.moves(), [One]);
    p.line(One).registered = true;
    p.pass(15);
    p.line(One).registered = false;
    p.pass(15);
    assert_eq!(p.moves(), [Two]);
}

#[test]
fn data_which_does_not_come_up_goes_back_and_waits() {
    for rules in [AUTO, CALL] {
        let mut p = Phone::new(rules);
        p.works[1] = false;
        p.line(One).registered = rules.during_call;
        p.line(Two).call = rules.during_call;
        p.pass(12);
        assert_eq!(p.moves(), [Two]);
        p.pass(MOVE_NS / SEC + 2);
        assert_eq!(p.moves(), [One]);
        p.pass(PAUSE_NS / SEC - 20);
        assert!(p.moves().is_empty());
        assert!(p.s.deadline_ns().is_some());
        p.works[1] = true;
        p.pass(30);
        assert_eq!(p.moves(), [Two]);
    }
}

#[test]
fn the_loan_belongs_to_two_cards() {
    for card in [None, Some(99)] {
        for slot in Slot::ALL {
            let mut p = Phone::new(AUTO);
            p.line(One).registered = false;
            p.pass(15);
            p.moves();
            p.line(slot).card = card;
            p.pass(1);
            assert_eq!(p.moves(), [One], "{card:?} {slot:?}");
        }
    }
}

#[test]
fn an_emergency_call_is_left_alone() {
    let mut p = Phone::new(CALL);
    p.v.hold = true;
    p.line(Two).call = true;
    p.pass(600);
    assert!(p.moves().is_empty());
    // Also if it begins after the data has moved.
    let mut p = Phone::new(CALL);
    p.line(Two).call = true;
    p.pass(10);
    assert_eq!(p.moves(), [Two]);
    p.v.hold = true;
    p.line(Two).call = false;
    p.pass(60);
    assert!(p.moves().is_empty());
    p.v.hold = false;
    p.pass(2);
    assert_eq!(p.moves(), [One]);
}

#[test]
fn the_offer_comes_once_and_moves_only_with_an_answer() {
    let mut p = Phone::new(OFFER);
    let offer = |p: &mut Phone| {
        let (now, v, rules) = (p.now, p.v, p.rules);
        p.s.offer(now, &v, rules)
    };
    assert_eq!(offer(&mut p), None);
    p.line(Two).call = true;
    p.pass(3);
    assert_eq!(offer(&mut p), None);
    p.pass(5);
    assert_eq!(offer(&mut p), Some(Two));
    p.s.decline();
    p.pass(60);
    assert_eq!(offer(&mut p), None);
    assert!(p.moves().is_empty());
    p.line(Two).call = false;
    p.pass(5);
    // A new call, a new question.
    p.line(Two).call = true;
    p.pass(8);
    assert_eq!(offer(&mut p), Some(Two));
    assert!(!p.s.grant(One) && p.s.grant(Two));
    p.pass(3);
    assert_eq!(offer(&mut p), None);
    assert_eq!(p.moves(), [Two]);
    p.line(Two).call = false;
    p.pass(6);
    assert_eq!(p.moves(), [One]);
    // The permission ended with the call.
    p.line(Two).call = true;
    p.pass(4);
    assert!(p.moves().is_empty());
    // A call of the other line, which already has the data: no offer.
    p.line(Two).call = false;
    p.line(One).call = true;
    p.pass(20);
    assert_eq!(offer(&mut p), None);
}

#[test]
fn rules_survive_and_a_broken_file_allows_nothing() {
    for bits in 0..16u8 {
        let r = Rules {
            during_call: bits & 1 != 0,
            automatic: bits & 2 != 0,
            offer: bits & 4 != 0,
            roaming: bits & 8 != 0,
        };
        assert_eq!(Rules::parse(&r.text()), r);
    }
    for bad in ["", "call\n", "1 call", "1 call always\n", "2 call\n"] {
        assert_eq!(Rules::parse(bad), Rules::default(), "{bad:?}");
    }
}
