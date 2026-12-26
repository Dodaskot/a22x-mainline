// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_line_services::{
    Allowed, Binding, Change, Finished, Gate, Link, Reason, Service, Session, Shift, Slot, State,
    Trouble, Turn, CHANGE_FRESH_NS, HOLD_NS, WAIT_NS,
};

const S: u64 = 1_000_000_000;
const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 4,
};
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 9,
};
const GOOD: Link = Link {
    packet: true,
    ims: true,
};
const FREE: Gate = Gate {
    allowed: Allowed::Change,
    registered: true,
    call: false,
    link: GOOD,
};
const ALWAYS: Service = Service::Forward(Reason::Always);

fn session() -> Session {
    let mut s = Session::default();
    assert!(s.follow(Slot::One, Some(ONE)).is_none());
    assert!(s.follow(Slot::Two, Some(TWO)).is_none());
    s
}

fn state(s: &Session, owner: Binding, service: Service) -> (Option<State>, Option<Trouble>) {
    let e = s.entry(owner, service).unwrap();
    (e.rule.as_ref().map(|r| r.state), e.trouble)
}

fn read(s: &mut Session, owner: Binding, service: Service, at: u64, sub: u8, data: &[u8]) {
    s.read(owner, service, at, FREE).ok().unwrap();
    s.sent();
    let done = s.answer(owner, sub, data, at + S);
    assert!(matches!(done, Turn::Done(Finished { result: Ok(()), .. })));
}

fn forward(reason: u8, status: u8, number: &str) -> Vec<u8> {
    let mut out = vec![reason, 1, 0x11, status, 0, number.len() as u8, 0x81];
    out.extend(number.bytes());
    out.resize(89, 0);
    out
}

fn wish(s: &Session, owner: Binding, service: Service, on: bool, number: &str) -> Change {
    Change {
        service,
        on,
        number: number.into(),
        seconds: 0,
        cost_accepted: true,
        seen: s.entry(owner, service).unwrap().revision,
    }
}

#[test]
fn unknown_absent_and_off_are_three_states_of_one_line() {
    let mut s = session();
    assert_eq!(state(&s, ONE, Service::Waiting), (None, None));
    read(&mut s, ONE, Service::Waiting, S, 1, &[1, 0x11, 1]);
    read(&mut s, TWO, Service::Waiting, 9 * S, 1, &[1, 0x12, 2]);
    assert_eq!(state(&s, ONE, Service::Waiting), (Some(State::Off), None));
    assert_eq!(
        state(&s, TWO, Service::Waiting),
        (Some(State::Absent), None)
    );
    assert_eq!(state(&s, ONE, ALWAYS), (None, None));
}

#[test]
fn a_refusal_is_unknown_but_silence_and_a_strange_answer_keep_the_state() {
    let mut s = session();
    read(&mut s, ONE, ALWAYS, S, 5, &forward(1, 2, "000123"));
    let seen = s.entry(ONE, ALWAYS).unwrap().seen_ns;

    s.read(ONE, ALWAYS, 10 * S, FREE).ok().unwrap();
    s.sent();
    let refused = s.verdict(ONE, &[0x0c, 5, 2, 0x24, 0x81], 11 * S);
    assert!(matches!(
        refused,
        Turn::Done(Finished {
            result: Err(Trouble::Refused(0x8124)),
            ..
        })
    ));
    assert_eq!(
        state(&s, ONE, ALWAYS),
        (None, Some(Trouble::Refused(0x8124)))
    );
    // One attempt: nothing is open and nothing falls due by itself.
    assert!(!s.busy() && s.deadline_ns().is_none() && s.tick(u64::MAX).is_none());

    read(&mut s, ONE, ALWAYS, 14 * S, 5, &forward(1, 2, "000123"));
    let seen = s.entry(ONE, ALWAYS).unwrap().seen_ns.max(seen);
    s.read(ONE, ALWAYS, 20 * S, FREE).ok().unwrap();
    s.sent();
    assert!(matches!(s.answer(ONE, 5, &[1, 9], 21 * S), Turn::Done(_)));
    assert_eq!(
        state(&s, ONE, ALWAYS),
        (Some(State::On), Some(Trouble::Unclear))
    );

    s.read(ONE, ALWAYS, 30 * S, FREE).ok().unwrap();
    s.sent();
    // Accepted by the modem is not an answer of the network.
    assert!(matches!(
        s.verdict(ONE, &[0x0c, 5, 2, 0, 0x80], 31 * S),
        Turn::Wait
    ));
    assert!(s.tick(30 * S + WAIT_NS - 1).is_none());
    assert_eq!(
        s.tick(30 * S + WAIT_NS).unwrap().result,
        Err(Trouble::NoAnswer)
    );
    assert_eq!(
        state(&s, ONE, ALWAYS),
        (Some(State::On), Some(Trouble::NoAnswer))
    );
    // The late answer changes nothing, and does not meet a new question.
    let late = 31 * S + WAIT_NS;
    assert!(matches!(
        s.answer(ONE, 5, &forward(1, 1, ""), late),
        Turn::Wait
    ));
    assert!(matches!(
        s.read(ONE, ALWAYS, late, FREE),
        Err(Trouble::Busy)
    ));
    assert_eq!(s.entry(ONE, ALWAYS).unwrap().seen_ns, seen);
    assert!(s.read(ONE, ALWAYS, late + 10 * S, FREE).is_ok());
}

#[test]
fn answers_of_another_line_command_or_reason_are_not_taken() {
    let mut s = session();
    s.read(ONE, ALWAYS, S, FREE).ok().unwrap();
    // Not before the bytes went out.
    assert!(matches!(
        s.answer(ONE, 5, &forward(1, 2, "000"), S),
        Turn::Wait
    ));
    s.sent();
    assert!(matches!(
        s.answer(TWO, 5, &forward(1, 2, "000"), S),
        Turn::Wait
    ));
    assert!(matches!(s.answer(ONE, 1, &[1, 0x11, 2], S), Turn::Wait));
    assert!(matches!(
        s.answer(ONE, 5, &forward(2, 2, "000"), S),
        Turn::Wait
    ));
    assert!(matches!(
        s.verdict(TWO, &[0x0c, 5, 2, 1, 0x80], S),
        Turn::Wait
    ));
    assert!(matches!(
        s.verdict(ONE, &[0x0c, 8, 1, 1, 0x80], S),
        Turn::Wait
    ));
    assert_eq!(state(&s, ONE, ALWAYS), (None, None));
    assert!(matches!(
        s.answer(ONE, 5, &forward(1, 2, "000"), S),
        Turn::Done(_)
    ));
    assert_eq!(state(&s, ONE, ALWAYS).0, Some(State::On));
    assert_eq!(state(&s, TWO, ALWAYS).0, None);
}

#[test]
fn a_replaced_card_starts_unknown_and_ends_its_own_request_once() {
    let mut s = session();
    read(&mut s, ONE, Service::Waiting, S, 1, &[1, 0x11, 2]);
    read(&mut s, TWO, Service::Waiting, 5 * S, 1, &[1, 0x11, 2]);
    s.read(ONE, ALWAYS, 9 * S, FREE).ok().unwrap();
    s.sent();
    let next = Binding {
        generation: 5,
        ..ONE
    };
    let gone = s.follow(Slot::One, Some(next)).unwrap();
    assert_eq!((gone.owner, gone.result), (ONE, Err(Trouble::Withdrawn)));
    assert!(s.follow(Slot::One, Some(next)).is_none() && !s.busy());
    assert!(s.entry(ONE, Service::Waiting).is_none());
    assert_eq!(state(&s, next, Service::Waiting), (None, None));
    // The late answer of the old card reaches neither line.
    assert!(matches!(
        s.answer(ONE, 5, &forward(1, 2, "000"), 10 * S),
        Turn::Wait
    ));
    assert!(matches!(
        s.answer(next, 5, &forward(1, 2, "000"), 10 * S),
        Turn::Wait
    ));
    assert_eq!(state(&s, TWO, Service::Waiting), (Some(State::On), None));
    assert!(matches!(
        s.read(ONE, ALWAYS, 11 * S, FREE),
        Err(Trouble::Withdrawn)
    ));
    s.follow(Slot::One, None);
    assert!(matches!(
        s.read(next, ALWAYS, 11 * S, FREE),
        Err(Trouble::Withdrawn)
    ));
}

#[test]
fn nothing_is_sent_without_permission_during_a_call_or_without_service() {
    let mut s = session();
    let gate = |allowed, registered, call| Gate {
        allowed,
        registered,
        call,
        link: GOOD,
    };
    for (g, why) in [
        (Gate::default(), Trouble::Disabled),
        (gate(Allowed::Nothing, true, false), Trouble::Disabled),
        (gate(Allowed::Read, true, true), Trouble::Call),
        (gate(Allowed::Read, false, false), Trouble::NotRegistered),
    ] {
        assert!(matches!(s.read(ONE, ALWAYS, S, g), Err(e) if e == why));
        // A refusal on the phone says nothing about the service.
        assert_eq!(state(&s, ONE, ALWAYS), (None, None));
    }
    read(&mut s, ONE, ALWAYS, S, 5, &forward(1, 1, ""));
    let w = wish(&s, ONE, ALWAYS, true, "000123");
    let r = s.change(ONE, w.clone(), 3 * S, gate(Allowed::Read, true, false));
    assert!(matches!(r, Err(Trouble::Disabled)));
    assert!(matches!(
        s.change(ONE, w, 3 * S, gate(Allowed::Change, true, true)),
        Err(Trouble::Call)
    ));
    assert!(!s.busy());
}

#[test]
fn a_change_needs_the_seen_fresh_reading_and_the_charge_answer() {
    let mut s = session();
    let blind = wish(&s, ONE, ALWAYS, true, "000123");
    assert!(matches!(
        s.change(ONE, blind, S, FREE),
        Err(Trouble::Unseen)
    ));
    read(&mut s, ONE, ALWAYS, S, 5, &forward(1, 1, ""));
    let good = wish(&s, ONE, ALWAYS, true, "000123");
    let free = Change {
        cost_accepted: false,
        ..good.clone()
    };
    assert!(matches!(
        s.change(ONE, free, 3 * S, FREE),
        Err(Trouble::Cost)
    ));
    let old = Change {
        seen: good.seen.wrapping_sub(1),
        ..good.clone()
    };
    assert!(matches!(
        s.change(ONE, old, 3 * S, FREE),
        Err(Trouble::Unseen)
    ));
    // The number of one line's revision is not valid for the other line.
    assert!(matches!(
        s.change(TWO, good.clone(), 3 * S, FREE),
        Err(Trouble::Unseen)
    ));
    let stale = 2 * S + CHANGE_FRESH_NS;
    assert!(matches!(
        s.change(ONE, good.clone(), stale, FREE),
        Err(Trouble::Unseen)
    ));
    let bad = Change {
        number: "12a".into(),
        ..good.clone()
    };
    assert!(matches!(
        s.change(ONE, bad, 3 * S, FREE),
        Err(Trouble::Invalid)
    ));
    let fixed = Change {
        service: Service::HideNumber,
        number: String::new(),
        ..good.clone()
    };
    assert!(matches!(
        s.change(ONE, fixed, 3 * S, FREE),
        Err(Trouble::Invalid)
    ));
    assert_eq!(state(&s, ONE, ALWAYS), (Some(State::Off), None));
    assert!(s.change(ONE, good, 3 * S, FREE).is_ok());
}

#[test]
fn a_change_counts_only_after_the_network_shows_it() {
    let mut s = session();
    read(&mut s, ONE, ALWAYS, S, 5, &forward(1, 1, ""));
    let w = wish(&s, ONE, ALWAYS, true, "000123456");
    let set = s.change(ONE, w, 3 * S, FREE).ok().unwrap();
    assert!(set.set);
    s.sent();
    // A stray reading cannot confirm a change which was not accepted yet.
    assert!(matches!(
        s.answer(ONE, 5, &forward(1, 2, "000123456"), 4 * S),
        Turn::Wait
    ));
    assert_eq!(state(&s, ONE, ALWAYS).0, Some(State::Off));
    let Turn::Send(check) = s.verdict(ONE, &[0x0c, 5, 3, 0, 0x80], 4 * S) else {
        panic!("a second reading");
    };
    assert!(!check.set);
    assert_eq!(state(&s, ONE, ALWAYS).0, Some(State::Off));
    s.sent();
    // The network returns the international form of the same number.
    let mut shown = forward(1, 2, "49123456");
    shown[6] = 0x11;
    let w_international = s.answer(ONE, 5, &shown, 5 * S);
    assert!(matches!(
        w_international,
        Turn::Done(Finished {
            result: Err(Trouble::Different),
            ..
        })
    ));
    // What the network shows is the state, also when it is not the wish.
    assert_eq!(
        state(&s, ONE, ALWAYS),
        (Some(State::On), Some(Trouble::Different))
    );
}

#[test]
fn the_same_number_in_its_international_form_confirms() {
    let mut s = session();
    read(&mut s, TWO, ALWAYS, S, 5, &forward(1, 1, ""));
    let w = wish(&s, TWO, ALWAYS, true, "0123456789");
    s.change(TWO, w, 3 * S, FREE).ok().unwrap();
    s.sent();
    assert!(matches!(
        s.verdict(TWO, &[0x0c, 5, 3, 0, 0x80], 4 * S),
        Turn::Send(_)
    ));
    s.sent();
    let mut shown = forward(1, 2, "99123456789");
    shown[6] = 0x11;
    assert!(matches!(
        s.answer(TWO, 5, &shown, 5 * S),
        Turn::Done(Finished { result: Ok(()), .. })
    ));
    assert_eq!(state(&s, TWO, ALWAYS), (Some(State::On), None));
    assert_eq!(state(&s, ONE, ALWAYS), (None, None));
}

#[test]
fn an_unanswered_or_unread_change_is_unconfirmed_and_never_repeated() {
    for step in 0..4 {
        let mut s = session();
        read(&mut s, ONE, Service::Waiting, S, 1, &[1, 0x11, 2]);
        let w = wish(&s, ONE, Service::Waiting, false, "");
        s.change(ONE, w.clone(), 3 * S, FREE).ok().unwrap();
        s.sent();
        let accepted = [0x0c, 1, 3, 0, 0x80];
        let done = match step {
            // No verdict at all.
            0 => s.tick(3 * S + WAIT_NS).unwrap(),
            // Accepted, but the second reading is refused, unanswered, or
            // cannot be sent.
            1 => {
                assert!(matches!(s.verdict(ONE, &accepted, 4 * S), Turn::Send(_)));
                s.sent();
                match s.verdict(ONE, &[0x0c, 1, 2, 7, 0x80], 5 * S) {
                    Turn::Done(done) => done,
                    _ => panic!("refused reading"),
                }
            }
            2 => {
                assert!(matches!(s.verdict(ONE, &accepted, 4 * S), Turn::Send(_)));
                s.sent();
                s.tick(4 * S + WAIT_NS).unwrap()
            }
            _ => {
                assert!(matches!(s.verdict(ONE, &accepted, 4 * S), Turn::Send(_)));
                s.unsent().unwrap()
            }
        };
        assert_eq!(done.result, Err(Trouble::Unconfirmed), "{step}");
        // Neither the old state nor the wish is known to hold.
        let shown = (None, Some(Trouble::Unconfirmed));
        assert_eq!(state(&s, ONE, Service::Waiting), shown);
        // Only a new reading opens the next change.
        let later = 100 * S;
        let again = wish(&s, ONE, Service::Waiting, false, "");
        assert!(matches!(
            s.change(ONE, again, later, FREE),
            Err(Trouble::Unseen)
        ));
        read(&mut s, ONE, Service::Waiting, later, 1, &[1, 0x11, 4]);
        assert_eq!(state(&s, ONE, Service::Waiting), (Some(State::Off), None));
    }
}

#[test]
fn a_refused_change_is_unknown_and_one_request_blocks_the_other_line() {
    let mut s = session();
    read(&mut s, ONE, Service::Waiting, S, 1, &[1, 0x11, 1]);
    let w = wish(&s, ONE, Service::Waiting, true, "");
    s.change(ONE, w, 3 * S, FREE).ok().unwrap();
    assert!(matches!(
        s.read(TWO, Service::Waiting, 3 * S, FREE),
        Err(Trouble::Busy)
    ));
    s.sent();
    let refused = s.verdict(ONE, &[0x0c, 1, 3, 0x24, 0x81], 4 * S);
    assert!(matches!(
        refused,
        Turn::Done(Finished {
            result: Err(Trouble::Refused(0x8124)),
            ..
        })
    ));
    let shown = (None, Some(Trouble::Refused(0x8124)));
    assert_eq!(state(&s, ONE, Service::Waiting), shown);
    // A request which never left the phone leaves the line free at once.
    s.read(TWO, Service::Waiting, 5 * S, FREE).ok().unwrap();
    assert_eq!(s.unsent().unwrap().result, Err(Trouble::Busy));
    assert!(s.read(TWO, Service::Waiting, 5 * S, FREE).is_ok());
}

#[test]
fn a_lost_lte_or_ims_ends_the_reading_as_unknown_without_a_repetition() {
    let no_ims = Link { ims: false, ..GOOD };
    for bad in [no_ims, Link::default()] {
        let mut s = session();
        read(&mut s, ONE, ALWAYS, S, 5, &forward(1, 2, "000123"));
        s.read(ONE, ALWAYS, 5 * S, FREE).ok().unwrap();
        s.sent();
        assert_eq!(s.observe(ONE, GOOD, 6 * S), None);
        // The other line has its own reasons.
        assert_eq!(s.observe(TWO, bad, 6 * S), None);
        let Some(Shift::Lost(Some(done))) = s.observe(ONE, bad, 7 * S) else {
            panic!("a loss");
        };
        assert_eq!((done.owner, done.result), (ONE, Err(Trouble::FellBack)));
        assert_eq!(state(&s, ONE, ALWAYS), (None, Some(Trouble::FellBack)));
        assert!(!s.busy() && s.deadline_ns().is_none());
        // Told once. The late answer does not make the state known again.
        assert_eq!(s.observe(ONE, bad, 8 * S), None);
        assert!(matches!(
            s.answer(ONE, 5, &forward(1, 1, ""), 9 * S),
            Turn::Wait
        ));
        assert_eq!(state(&s, ONE, ALWAYS).0, None);
        // Neither line asks before LTE and IMS are back.
        for owner in [ONE, TWO] {
            assert!(matches!(
                s.read(owner, ALWAYS, 60 * S, FREE),
                Err(Trouble::FellBack)
            ));
        }
        assert_eq!(s.observe(ONE, GOOD, 61 * S), Some(Shift::Back));
        assert!(s.read(ONE, ALWAYS, 62 * S, FREE).is_ok());
    }
}

#[test]
fn a_row_of_readings_cannot_hide_the_loss_which_the_first_one_caused() {
    let bad = Gate {
        link: Link::default(),
        ..FREE
    };
    let mut s = session();
    read(&mut s, ONE, Service::Waiting, S, 1, &[1, 0x11, 2]);
    // The first answer came, then the line fell before the next question.
    s.read(ONE, ALWAYS, 3 * S, bad).ok().unwrap();
    s.sent();
    let lost = s.observe(ONE, bad.link, 4 * S);
    assert!(matches!(lost, Some(Shift::Lost(Some(_)))));
    // What the network answered before stays, only this reading is unknown.
    assert_eq!(state(&s, ONE, Service::Waiting), (Some(State::On), None));
    assert_eq!(state(&s, ONE, ALWAYS), (None, Some(Trouble::FellBack)));
    // A line which never comes back is not closed for ever.
    let later = 4 * S + HOLD_NS;
    assert!(matches!(
        s.read(ONE, ALWAYS, later - 1, bad),
        Err(Trouble::FellBack)
    ));
    s.read(ONE, ALWAYS, later, bad).ok().unwrap();
    s.sent();
    // Without LTE and IMS before the request there is nothing to lose.
    assert_eq!(s.observe(ONE, bad.link, later + S), None);
    assert!(s.busy());
}

#[test]
fn a_loss_after_the_answer_is_told_and_another_cause_is_not() {
    let mut s = session();
    read(&mut s, ONE, ALWAYS, S, 5, &forward(1, 2, "000123"));
    assert_eq!(
        s.observe(ONE, Link::default(), 20 * S),
        Some(Shift::Lost(None))
    );
    assert_eq!(state(&s, ONE, ALWAYS), (Some(State::On), None));

    let mut s = session();
    read(&mut s, ONE, ALWAYS, S, 5, &forward(1, 2, "000123"));
    assert_eq!(s.observe(ONE, Link::default(), 100 * S), None);
    // Prepared, but still on this phone.
    s.read(ONE, ALWAYS, 200 * S, FREE).ok().unwrap();
    assert_eq!(s.observe(ONE, Link::default(), 201 * S), None);
    assert!(s.busy());
    assert_eq!(state(&s, ONE, ALWAYS), (Some(State::On), None));
}

#[test]
fn a_change_during_which_the_line_falls_is_unconfirmed_and_not_read_again() {
    for accepted in [false, true] {
        let mut s = session();
        read(&mut s, ONE, Service::Waiting, S, 1, &[1, 0x11, 1]);
        let w = wish(&s, ONE, Service::Waiting, true, "");
        s.change(ONE, w, 3 * S, FREE).ok().unwrap();
        s.sent();
        if accepted {
            let verdict = s.verdict(ONE, &[0x0c, 1, 3, 0, 0x80], 4 * S);
            assert!(matches!(verdict, Turn::Send(_)));
        }
        let Some(Shift::Lost(Some(done))) = s.observe(ONE, Link::default(), 5 * S) else {
            panic!("a loss");
        };
        assert_eq!(done.result, Err(Trouble::Unconfirmed));
        assert_eq!(
            state(&s, ONE, Service::Waiting),
            (None, Some(Trouble::Unconfirmed))
        );
        assert!(!s.busy());
    }
}
