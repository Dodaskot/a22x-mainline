// SPDX-License-Identifier: GPL-2.0-or-later
//! A modem with two cards in memory. It counts every code which reaches a
//! card, because that is what a real card does.
use super::*;

pub(crate) const RIGHT: &str = "24680";
pub(crate) const UNBLOCK: &str = "86427531";

#[derive(Clone, Debug)]
pub(crate) struct Card {
    pin: String,
    pub(crate) on: bool,
    pub(crate) open: bool,
    pub(crate) left: [u32; 2],
    /// The codes which this very card has seen.
    pub(crate) tried: u32,
}

impl Card {
    /// free, PIN, PUK or blocked, as after a start.
    pub(crate) fn new(state: State) -> Self {
        Self {
            pin: RIGHT.into(),
            on: state != State::Ready,
            open: state == State::Ready,
            left: match state {
                State::AsksPuk => [0, 10],
                State::Blocked => [0, 0],
                _ => [3, 10],
            },
            tried: 0,
        }
    }

    pub(crate) fn state(&self) -> State {
        match self {
            Self { left: [_, 0], .. } => State::Blocked,
            Self { left: [0, _], .. } => State::AsksPuk,
            Self { open: true, .. } => State::Ready,
            _ => State::AsksPin,
        }
    }

    fn enter(&mut self, op: u32, first: &str, second: &str) -> u32 {
        self.tried += 1;
        let (which, right) = if op == 4 {
            (1, first == UNBLOCK)
        } else if self.left[0] == 0 {
            return 12;
        } else {
            (0, first == self.pin)
        };
        if !right {
            self.left[which] = self.left[which].saturating_sub(1);
            return 16;
        }
        self.left[0] = 3;
        match op {
            3 => self.open = true,
            4 => (self.pin, self.on, self.open) = (second.into(), true, true),
            5 | 6 => self.on = op == 6,
            7 => self.pin = second.into(),
            _ => unreachable!(),
        }
        DONE
    }
}

pub(crate) struct Modem {
    pub(crate) cards: [Option<Card>; 2],
    pub(crate) rows: [Row; 2],
    /// It knows the question for the tries.
    pub(crate) tells: bool,
    /// The answers to a code get lost, before or after the card has seen it.
    pub(crate) loses: Option<bool>,
    /// So many answers to a reading get lost.
    pub(crate) deaf: u32,
    /// It says this instead of its answer to a code.
    pub(crate) odd: Option<u32>,
    pub(crate) way: Sent,
    /// Every frame which went out: slot and command.
    pub(crate) sent: Vec<(usize, u32)>,
    now: u64,
    pub(crate) delay: u64,
    later: Vec<(u64, usize, u32, Row)>,
}

impl Modem {
    pub(crate) fn new(states: [Option<State>; 2]) -> Self {
        let empty = Row {
            card: 1,
            state: State::NoReport,
            enabled: None,
            pin: None,
            puk: None,
            serial: 0,
            op: 0,
            phase: Phase::Idle,
            code: 0,
        };
        let mut modem = Self {
            cards: [None, None],
            rows: [empty; 2],
            tells: true,
            loses: None,
            deaf: 0,
            odd: None,
            way: Sent::Yes,
            sent: vec![],
            now: 0,
            delay: 0,
            later: vec![],
        };
        for (i, state) in states.into_iter().enumerate() {
            modem.put_card(i, state.map(Card::new));
        }
        modem
    }

    /// Another card, or none, as the module reports it.
    pub(crate) fn put_card(&mut self, i: usize, card: Option<Card>) {
        let old = self.rows[i];
        let state = card.as_ref().map_or(State::Absent, Card::state);
        self.rows[i] = Row {
            card: old.card + 1,
            state,
            enabled: None,
            pin: None,
            puk: None,
            phase: if old.phase == Phase::Sent {
                Phase::Lost
            } else {
                old.phase
            },
            ..old
        };
        self.cards[i] = card;
        self.report(i);
        self.later.retain(|(_, slot, ..)| *slot != i);
    }

    fn report(&mut self, i: usize) {
        let Some(card) = &self.cards[i] else { return };
        let row = &mut self.rows[i];
        row.state = card.state();
        if row.state != State::Ready {
            row.enabled = Some(true);
        }
        if matches!(row.state, State::AsksPuk | State::Blocked) {
            row.pin = Some(0);
        }
        if row.state == State::Blocked {
            row.puk = Some(0);
        }
    }

    pub(crate) fn codes(&self) -> usize {
        self.sent.iter().filter(|(_, op)| *op >= 3).count()
    }

    pub(crate) fn text(&self) -> String {
        let bit = |v: Option<u32>| v.map_or(-1, i64::from);
        self.rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                format!(
                    "version=1 slot={i} card={} state={} enabled={} pin={} puk={} serial={} op={} \
                     phase={} code={}\n",
                    r.card,
                    r.state as u8,
                    bit(r.enabled.map(u32::from)),
                    bit(r.pin),
                    bit(r.puk),
                    r.serial,
                    r.op,
                    r.phase as u8,
                    r.code
                )
            })
            .collect()
    }

    fn settle(&mut self) {
        while let Some(at) = self.later.iter().position(|(at, ..)| *at <= self.now) {
            let (_, i, op, row) = self.later.remove(at);
            self.rows[i] = row;
            if op >= 3 {
                self.report(i);
            }
        }
    }

    pub(crate) fn take(&mut self, raw: &[u8]) -> Sent {
        assert_eq!(raw.len(), 36);
        let word = |at: usize| u32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
        let text = |k: usize| {
            let code = &raw[20 + 8 * k..][..8];
            let (code, rest) = code.split_at(usize::from(raw[16 + k]));
            assert!(rest.iter().all(|&b| b == 0));
            String::from_utf8(code.to_vec()).unwrap()
        };
        let (i, op) = (word(4) as usize, word(12));
        assert_eq!((word(0), word(16) >> 16), (1, 0));
        if self.way != Sent::Yes && op >= 3 {
            return self.way;
        }
        let row = &mut self.rows[i];
        if row.card != word(8) {
            return Sent::Gone;
        }
        let fits = match op {
            1 | 5..=7 => row.state == State::Ready,
            2 => !matches!(row.state, State::NoReport | State::Absent | State::Other),
            3 => row.state == State::AsksPin,
            4 => row.state == State::AsksPuk,
            _ => false,
        };
        if !fits {
            return Sent::Gone;
        }
        assert_ne!(row.phase, Phase::Sent, "one command at a time");
        self.sent.push((i, op));
        row.serial += 1;
        (row.op, row.phase, row.code) = (op, Phase::Sent, 0);
        if op >= 3 {
            (row.pin, row.puk) = (None, None);
            if op >= 5 {
                row.enabled = None;
            }
        }
        let card = self.cards[i].as_mut().unwrap();
        let mut next = *row;
        (next.phase, next.code) = (Phase::Answered, DONE);
        if op >= 3 {
            if self.loses != Some(false) {
                next.code = card.enter(op, &text(0), &text(1));
            }
            if self.loses.is_some() {
                (next.phase, next.code) = (Phase::Lost, 0);
            } else if let Some(odd) = self.odd {
                next.code = odd;
            }
        } else if self.deaf > 0 {
            self.deaf -= 1;
            (next.phase, next.code) = (Phase::Lost, 0);
        } else if op == 1 {
            next.enabled = Some(card.on);
        } else if self.tells {
            (next.pin, next.puk) = (Some(card.left[0]), Some(card.left[1]));
        } else {
            next.code = 0x8001;
        }
        self.later.push((self.now + self.delay, i, op, next));
        self.settle();
        Sent::Yes
    }
}

impl Port for Modem {
    fn write(&mut self, frame: &[u8]) -> Sent {
        self.take(frame)
    }
}

const STEP: u64 = 50 * MS;

struct Bench {
    modem: Modem,
    locks: Locks,
    now: u64,
    said: Vec<(Slot, Option<Act>, Word)>,
}

impl Bench {
    fn new(states: [Option<State>; 2]) -> Self {
        Self {
            modem: Modem::new(states),
            locks: Locks::default(),
            now: SEC,
            said: vec![],
        }
    }

    fn turn(&mut self) -> [Option<(Act, End)>; 2] {
        self.now += STEP;
        self.modem.now = self.now;
        self.modem.settle();
        self.locks.observe(rows(&self.modem.text()));
        let open = Slot::ALL.map(|s| self.modem.rows[s as usize].state == State::Ready);
        let said = &mut self.said;
        self.locks
            .step(open, [true; 2], self.now, &mut self.modem, |s, a, w| {
                said.push((s, a, w))
            })
    }

    fn pass(&mut self, ns: u64) {
        for _ in 0..ns / STEP {
            assert_eq!(self.turn(), [None; 2]);
        }
    }

    fn begin(&mut self, slot: Slot, act: Act, first: &str, second: &str) -> Result<(), Refusal> {
        let code = |text: &str| Secret::digits(text, 4..=8);
        let codes = [code(first), code(second)];
        self.locks.observe(rows(&self.modem.text()));
        self.locks.begin(
            slot,
            act,
            [codes[0].as_ref(), codes[1].as_ref()],
            self.now,
            &mut self.modem,
        )
    }

    /// The end of an entry, and how long it took.
    fn end(&mut self, slot: Slot) -> (End, u64) {
        let start = self.now;
        loop {
            let ends = self.turn();
            assert_eq!(ends[1 - slot as usize], None);
            if let Some((_, end)) = ends[slot as usize] {
                return (end, self.now - start);
            }
            assert!(self.now - start < 60 * SEC, "never ends");
        }
    }

    fn enter(&mut self, slot: Slot, act: Act, first: &str, second: &str) -> End {
        let codes = self.modem.codes();
        self.begin(slot, act, first, second).unwrap();
        let (end, took) = self.end(slot);
        assert!(took <= 26 * SEC, "{act:?} {end:?} {took}");
        assert_eq!(self.modem.codes(), codes + 1, "one entry, one attempt");
        end
    }

    fn card(&mut self, slot: Slot) -> &mut Card {
        self.modem.cards[slot as usize].as_mut().unwrap()
    }
}

/// A line as the module of the phone writes it.
#[test]
fn only_whole_rows_of_the_module_count() {
    let good = "version=1 slot=0 card=1 state=3 enabled=1 pin=-1 puk=-1 serial=2 op=3 phase=2 code=16\n\
                version=1 slot=1 card=0 state=0 enabled=-1 pin=-1 puk=-1 serial=0 op=0 phase=0 code=0\n";
    let [one, two] = rows(good).unwrap();
    assert_eq!((one.card, one.state), (1, State::AsksPin));
    assert_eq!((one.enabled, one.answered(2)), (Some(true), Some(16)));
    assert_eq!(
        (two.state, two.enabled, two.pin),
        (State::NoReport, None, None)
    );
    for (old, new) in [
        ("version=1 slot=0", "version=2 slot=0"),
        ("slot=1", "slot=0"),
        ("state=3", "state=7"),
        ("enabled=1", "enabled=2"),
        ("pin=-1", "pin=16"),
        ("phase=2", "phase=4"),
        ("code=16", "code=+16"),
        ("code=16", "code=16 more=1"),
        ("code=0\n", "code=0"),
    ] {
        assert_eq!(rows(&good.replacen(old, new, 1)), None, "{new}");
    }
    assert_eq!(rows(""), None);
}

#[test]
fn a_frame_names_its_card_and_holds_both_codes() {
    let code = |text: &str| Secret::digits(text, 4..=8);
    let raw = frame(
        Slot::Two,
        0x0201,
        7,
        [code("1357").as_ref(), code("24680246").as_ref()],
    );
    let mut want = vec![1, 0, 0, 0, 1, 0, 0, 0, 1, 2, 0, 0, 7, 0, 0, 0, 4, 8, 0, 0];
    want.extend(b"1357\0\0\0\0");
    want.extend(b"24680246");
    assert_eq!(raw.bytes(), want);
}

#[test]
fn every_act_works_on_either_slot_whatever_the_other_one_holds() {
    use State::{AsksPin, AsksPuk, Blocked, Ready};
    for slot in Slot::ALL {
        for other in [
            None,
            Some(Ready),
            Some(AsksPin),
            Some(AsksPuk),
            Some(Blocked),
        ] {
            for delay in [0, 900 * MS] {
                let new = |state| {
                    let mut states = [other; 2];
                    states[slot as usize] = Some(state);
                    let mut b = Bench::new(states);
                    b.modem.delay = delay;
                    b
                };
                let mut b = new(AsksPin);
                assert_eq!(b.enter(slot, Act::Pin, RIGHT, ""), End::Done);
                let mut b = new(AsksPuk);
                assert_eq!(b.enter(slot, Act::Puk, UNBLOCK, "1357"), End::Done);
                assert_eq!(b.enter(slot, Act::Change, "1357", RIGHT), End::Done);
                assert_eq!(b.enter(slot, Act::Off, RIGHT, ""), End::Done);
                assert!(!b.card(slot).on);
                b.pass(SEC);
                assert_eq!(b.locks.row(slot).unwrap().enabled, Some(false));
                assert_eq!(b.enter(slot, Act::On, RIGHT, ""), End::Done);
                assert!(b.card(slot).on);
                assert_eq!(b.card(slot).tried, 4);
                // The neighbour was read at most, and never tried.
                let peer = b.modem.cards[1 - slot as usize].as_ref();
                assert_eq!(peer.map_or(0, |c| c.tried), 0);
                assert!(b.said.is_empty());
            }
        }
    }
}

#[test]
fn wrong_codes_count_down_to_the_puk_and_to_the_end_of_the_card() {
    for slot in Slot::ALL {
        for tells in [true, false] {
            for act in [Act::Pin, Act::Off, Act::On, Act::Change] {
                let mut b = Bench::new(
                    [Some(if act == Act::Pin {
                        State::AsksPin
                    } else {
                        State::Ready
                    }); 2],
                );
                b.modem.tells = tells;
                b.card(slot).on |= matches!(act, Act::Off | Act::Change);
                let second = if act == Act::Change { "1111" } else { "" };
                for left in [2, 1] {
                    assert_eq!(b.enter(slot, act, "0000", second), End::Wrong);
                    let shown = b.locks.row(slot).unwrap().pin;
                    assert_eq!(shown, tells.then_some(left));
                }
                assert_eq!(b.enter(slot, act, "0000", second), End::NeedsPuk);
                assert_eq!(b.card(slot).tried, 3);
                assert!(b.begin(slot, act, RIGHT, second).is_err());
                for _ in 0..9 {
                    assert_eq!(b.enter(slot, Act::Puk, "00000000", "1111"), End::Wrong);
                }
                assert_eq!(b.enter(slot, Act::Puk, "00000000", "1111"), End::Blocked);
                let sent = b.modem.sent.len();
                for act in [Act::Pin, Act::Puk, Act::Off, Act::On, Act::Change] {
                    let refused = b.begin(slot, act, UNBLOCK, RIGHT);
                    assert_eq!(refused, Err(Refusal::Blocked));
                }
                b.pass(400 * SEC);
                // Not one more word to a dead card, only to its neighbour.
                let more = &b.modem.sent[sent..];
                assert!(more.iter().all(|(i, op)| *i != slot as usize && *op < 3));
            }
        }
    }
}

/// A refusal without a name: a card which still asks for the same code has not
/// taken it, and the tries left are read before that is said. The same if its
/// setting has not moved.
#[test]
fn a_card_which_asks_again_has_not_accepted_the_code() {
    for slot in Slot::ALL {
        for tells in [true, false] {
            for (act, state) in [
                (Act::Pin, State::AsksPin),
                (Act::Puk, State::AsksPuk),
                (Act::On, State::Ready),
            ] {
                let mut b = Bench::new([Some(state); 2]);
                (b.modem.odd, b.modem.tells) = (Some(0x8010), tells);
                assert_eq!(b.enter(slot, act, "00000000", "1357"), End::Refused);
                if act != Act::On {
                    let left = b.card(slot).left[1];
                    assert_eq!(b.locks.row(slot).unwrap().puk, tells.then_some(left));
                }
                assert_eq!(b.card(slot).tried, 1);
            }
        }
        // No name for the answer, but the card has opened all the same.
        let mut b = Bench::new([Some(State::AsksPuk); 2]);
        b.modem.odd = Some(0x8010);
        assert_eq!(b.enter(slot, Act::Puk, UNBLOCK, "1357"), End::Done);
        // The last try: the card itself says the rest.
        for (state, act, left, end) in [
            (State::AsksPuk, Act::Puk, [0, 1], End::Blocked),
            (State::AsksPin, Act::Pin, [1, 10], End::NeedsPuk),
        ] {
            let mut b = Bench::new([Some(state); 2]);
            b.modem.odd = Some(0x8010);
            b.card(slot).left = left;
            assert_eq!(b.enter(slot, act, "00000000", "1357"), end);
        }
    }
}

/// Whatever is lost, a code goes to a card once for each entry of a person.
#[test]
fn no_answer_is_no_reason_to_send_a_code_again() {
    for slot in Slot::ALL {
        for seen in [false, true] {
            for (act, state, wanted) in [
                (Act::Pin, State::AsksPin, [End::Unknown, End::Done]),
                (Act::Puk, State::AsksPuk, [End::Unknown, End::Done]),
                (Act::On, State::Ready, [End::Unknown, End::Done]),
                (Act::Change, State::Ready, [End::Unknown, End::Unknown]),
            ] {
                let mut b = Bench::new([Some(state); 2]);
                b.modem.loses = Some(seen);
                let first = if act == Act::Puk { UNBLOCK } else { RIGHT };
                let end = b.enter(slot, act, first, "1357");
                assert_eq!(end, wanted[usize::from(seen)], "{act:?} {seen}");
                assert_eq!(b.card(slot).tried, u32::from(seen));
                b.pass(400 * SEC);
                assert_eq!(b.modem.codes(), 1);
            }
        }
        // Nobody can tell whether it went out.
        let mut b = Bench::new([Some(State::AsksPin); 2]);
        b.modem.way = Sent::Doubt;
        b.begin(slot, Act::Pin, RIGHT, "").unwrap();
        assert_eq!(b.end(slot).0, End::Unknown);
        assert_eq!(b.modem.codes(), 0);
        // Certainly not: said at once, and free for the next entry.
        for way in [Sent::Busy, Sent::Gone] {
            b.modem.way = way;
            assert!(b.begin(slot, Act::Pin, RIGHT, "").is_err());
        }
        b.modem.way = Sent::Yes;
        assert_eq!(b.enter(slot, Act::Pin, RIGHT, ""), End::Done);
    }
}

#[test]
fn an_answer_without_a_name_is_told_and_the_card_is_read() {
    for (act, code, end) in [
        (Act::On, 0x8010, End::Done),
        (Act::Change, 3, End::Unknown),
        (Act::On, 13, End::Failure),
        (Act::On, 10, End::NoCard),
    ] {
        let mut b = Bench::new([Some(State::Ready); 2]);
        b.modem.odd = Some(code);
        assert_eq!(b.enter(Slot::One, act, RIGHT, "1357"), end);
        let named = matches!(code, 10 | 13);
        let said = (!named).then_some((Slot::One, Some(act), Word::Code(code)));
        assert_eq!(b.said, Vec::from_iter(said));
    }
    // It says yes, and the card has not done it.
    let mut b = Bench::new([Some(State::Ready); 2]);
    b.modem.odd = Some(DONE);
    assert_eq!(b.enter(Slot::Two, Act::On, "0000", ""), End::Kept);
}

#[test]
fn a_card_pulled_with_its_code_on_the_way_leaves_the_next_one_alone() {
    for slot in Slot::ALL {
        for next in [None, Some(State::AsksPin), Some(State::Ready)] {
            let mut b = Bench::new([Some(State::AsksPin); 2]);
            b.modem.delay = 2 * SEC;
            b.begin(slot, Act::Pin, RIGHT, "").unwrap();
            b.pass(SEC);
            b.modem.put_card(slot as usize, next.map(Card::new));
            assert_eq!(b.end(slot).0, End::Unknown);
            b.pass(30 * SEC);
            assert_eq!(b.modem.codes(), 1);
            let tried = b.modem.cards[slot as usize].as_ref().map_or(0, |c| c.tried);
            assert_eq!(tried, 0);
        }
    }
}

/// The question which this modem may not know is put once in a start.
#[test]
fn a_modem_which_does_not_tell_the_tries_is_not_asked_again() {
    let asked = |b: &Bench| b.modem.sent.iter().filter(|(_, op)| *op == 2).count();
    for lost in [false, true] {
        let mut b = Bench::new([Some(State::AsksPin); 2]);
        b.modem.tells = false;
        b.modem.deaf = if lost { 9 } else { 0 };
        b.pass(4 * SEC);
        // Both slots begin at the same time, each by itself.
        let first = asked(&b);
        assert!(matches!(first, 1 | 2));
        assert_eq!(b.said.len(), first);
        b.modem.deaf = 0;
        for slot in Slot::ALL {
            b.begin(slot, Act::Pin, "0000", "").unwrap();
            let (end, took) = b.end(slot);
            assert!(end == End::Wrong && took <= SEC, "{took}");
            b.modem
                .put_card(slot as usize, Some(Card::new(State::Ready)));
        }
        b.pass(400 * SEC);
        assert_eq!(asked(&b), first);
    }
    let mut b = Bench::new([Some(State::AsksPin), Some(State::Ready)]);
    b.pass(10 * SEC);
    for row in b.modem.rows {
        assert_eq!((row.pin, row.puk), (Some(3), Some(10)));
    }
    // Nothing is left to be asked of either card.
    let sent = b.modem.sent.len();
    b.pass(400 * SEC);
    assert_eq!(b.modem.sent.len(), sent);
}

#[test]
fn a_lost_reading_of_the_lock_is_repeated_and_a_start_is_left_alone() {
    for slot in Slot::ALL {
        let mut states = [None; 2];
        states[slot as usize] = Some(State::Ready);
        let mut b = Bench::new(states);
        b.modem.tells = false;
        b.pass(QUIET_NS - 2 * STEP);
        assert!(b.modem.sent.is_empty(), "the line itself starts now");
        b.pass(4 * STEP);
        b.modem.deaf = 2;
        b.pass(3 * SEC);
        assert_eq!(b.locks.row(slot).unwrap().enabled, None);
        b.pass(60 * SEC);
        assert_eq!(b.locks.row(slot).unwrap().enabled, Some(false));
        let reads = b.modem.sent.iter().filter(|(_, op)| *op == 1).count();
        assert!((2..=3).contains(&reads), "{reads}");
        // The unknown setting is no reason to refuse a person.
        b.modem.rows[slot as usize].enabled = None;
        assert_eq!(b.enter(slot, Act::On, RIGHT, ""), End::Done);
        // Another card is read anew.
        b.modem
            .put_card(slot as usize, Some(Card::new(State::Ready)));
        b.pass(12 * SEC);
        assert_eq!(b.locks.row(slot).unwrap().enabled, Some(false));
    }
}

#[test]
fn two_entries_do_not_wait_for_each_other() {
    let mut b = Bench::new([Some(State::AsksPin); 2]);
    b.modem.delay = SEC;
    b.begin(Slot::One, Act::Pin, RIGHT, "").unwrap();
    b.begin(Slot::Two, Act::Pin, "0000", "").unwrap();
    let again = b.begin(Slot::One, Act::Pin, RIGHT, "");
    assert_eq!(again, Err(Refusal::Busy("another entry is under way")));
    let mut ends = [None; 2];
    while ends.contains(&None) {
        for (end, new) in ends.iter_mut().zip(b.turn()) {
            *end = end.or(new.map(|(_, end)| end));
        }
        assert!(b.now < 30 * SEC);
    }
    assert_eq!(ends, [Some(End::Done), Some(End::Wrong)]);
    assert_eq!(b.modem.codes(), 2);
}

#[test]
fn an_empty_phone_asks_nothing_at_all() {
    let mut b = Bench::new([None, None]);
    b.pass(400 * SEC);
    assert!(b.modem.sent.is_empty() && b.said.is_empty() && !b.locks.listening());
    for slot in Slot::ALL {
        for act in [Act::Pin, Act::Puk, Act::On] {
            assert!(b.begin(slot, act, UNBLOCK, RIGHT).is_err());
        }
    }
    assert!(b.modem.sent.is_empty());
}
