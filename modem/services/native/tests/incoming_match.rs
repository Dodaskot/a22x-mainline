//! Pattern and phrase rules over the real single-writer backend: no bus,
//! no storage, no real addresses (all values are synthetic).
use a22x_telephony::{
    backend::{
        screening::{Call, Decision, Peer, Presentation, Rule, Scope, Sms},
        screening_match::{Matcher, Part, MAX_MATCHERS},
        Backend, Id,
    },
    subscription::{Binding, Line, LineState, Slot},
    Error,
};
use std::num::NonZeroU32;

const REJECT: Rule = Rule {
    call: Some(Call::Reject),
    sms: Some(Sms::Filter),
};
const ALLOW: Rule = Rule {
    call: Some(Call::Ring),
    sms: Some(Sms::Notify),
};
const FILTER: Rule = Rule {
    call: None,
    sms: Some(Sms::Filter),
};

fn ready() -> (Backend, [Binding; 2]) {
    let mut b = Backend::new(NonZeroU32::new(1).unwrap());
    let both = Slot::ALL.map(|slot| {
        let l = Line {
            owner: Binding {
                slot,
                generation: 3,
            },
            state: LineState::Home,
        };
        b.update_line(l).unwrap();
        l.owner
    });
    b.drain().for_each(drop);
    (b, both)
}

fn addr(part: Part, s: &str) -> Matcher {
    Matcher::address(part, s).unwrap()
}
fn sms(b: &mut Backend, o: Binding, seq: u64, from: &str, body: &str) -> Id {
    b.incoming(o, seq, from.to_owned(), Some(body.to_owned()))
        .unwrap()
}
fn call(b: &mut Backend, o: Binding, seq: u64, from: &str) -> Id {
    b.incoming(o, seq, from.to_owned(), None).unwrap()
}
fn voice(b: &Backend, o: Binding, id: Id) -> Call {
    match b.incoming_decision(o, id).unwrap() {
        Decision::Call(c) => c,
        d => panic!("{d:?}"),
    }
}
fn text(b: &Backend, o: Binding, id: Id) -> Sms {
    match b.incoming_decision(o, id).unwrap() {
        Decision::Sms(s) => s,
        d => panic!("{d:?}"),
    }
}

#[test]
fn start_end_and_contains_match_digits_without_guessing_country_codes() {
    for (n, hit) in [
        ("+4930123", true),     // start, separators ignored in the pattern
        ("030123", false),      // national form is not the international one
        ("+49175559999", true), // end
        ("+4917555010", true),  // contains
        ("+4917123456", false), // shares nothing
        ("+4930", true),        // pattern equal to the whole address
    ] {
        // One live call at a time, so each address gets its own backend.
        let (mut b, [a, _]) = ready();
        let g = Scope::Global;
        b.set_incoming_match(g, addr(Part::Start, "+49 30"), REJECT)
            .unwrap();
        b.set_incoming_match(g, addr(Part::End, "9999"), REJECT)
            .unwrap();
        b.set_incoming_match(g, addr(Part::Contains, "5550"), REJECT)
            .unwrap();
        let id = sms(&mut b, a, 1, n, "x");
        assert_eq!(
            text(&b, a, id),
            if hit { Sms::Filter } else { Sms::Notify },
            "{n}"
        );
        let id = call(&mut b, a, 2, n);
        assert_eq!(
            voice(&b, a, id),
            if hit { Call::Reject } else { Call::Ring },
            "{n}"
        );
    }
}

#[test]
fn start_and_end_are_not_contains() {
    // Each pattern alone: it must hit only at its own end of the address.
    for (part, pat, n, hit) in [
        (Part::Start, "4930", "+4930123", false), // the plus belongs to the address
        (Part::Start, "+4930", "+4930123", true),
        (Part::End, "123", "+4912399", false),
        (Part::End, "123", "+4999123", true),
        (Part::Contains, "123", "+4912399", true),
    ] {
        let (mut b, [a, _]) = ready();
        b.set_incoming_match(Scope::Global, addr(part, pat), REJECT)
            .unwrap();
        let id = call(&mut b, a, 1, n);
        assert_eq!(
            voice(&b, a, id),
            if hit { Call::Reject } else { Call::Ring },
            "{pat} {n}"
        );
    }
}

#[test]
fn empty_or_unusable_patterns_are_refused_and_never_widen() {
    for raw in ["", "   ", "\n", "a\u{0}b"] {
        assert_eq!(
            Matcher::address(Part::Contains, raw).err(),
            Some(Error::InvalidArgs)
        );
    }
    for raw in ["", " ... ", "!!"] {
        assert_eq!(Matcher::phrase(raw).err(), Some(Error::InvalidArgs));
    }
    assert!(Matcher::address(Part::Start, &"1".repeat(257)).is_err());
    assert!(Matcher::phrase(&"a ".repeat(200)).is_err());
}

#[test]
fn presentation_and_empty_callers_are_never_matched_by_patterns() {
    let (mut b, [a, _]) = ready();
    b.set_incoming_match(Scope::Global, addr(Part::Contains, "1"), REJECT)
        .unwrap();
    let id = call(&mut b, a, 1, "");
    assert_eq!(voice(&b, a, id), Call::Ring);
    b.confirm_presentation(a, id, Presentation::Withheld)
        .unwrap();
    assert_eq!(voice(&b, a, id), Call::Ring);
}

#[test]
fn exact_rule_beats_card_pattern_beats_global_and_cards_stay_independent() {
    // (target slot, number, expected voice, extra exact rule on card a)
    for (on_a, n, want, exact) in [
        (true, "+4940123", Call::Ring, false), // card pattern allows on card a
        (false, "+4940123", Call::Reject, false), // global pattern still blocks card b
        (true, "+4940999", Call::Reject, false), // outside the narrow exception
        (true, "+4940999", Call::Silence, true), // exact entry beats card and global patterns
    ] {
        let (mut b, [a, z]) = ready();
        let ca = Scope::Card(b.incoming_card(a).unwrap());
        b.set_incoming_match(Scope::Global, addr(Part::Start, "+4940"), REJECT)
            .unwrap();
        b.set_incoming_match(ca, addr(Part::Start, "+494012"), ALLOW)
            .unwrap();
        if exact {
            let silent = Rule {
                call: Some(Call::Silence),
                sms: None,
            };
            b.set_incoming_rule(ca, Peer::Address(n), silent).unwrap();
        }
        let o = if on_a { a } else { z };
        let id = call(&mut b, o, 1, n);
        assert_eq!(voice(&b, o, id), want, "{n} {on_a}");
    }
}

#[test]
fn phrase_matches_whole_words_without_case_and_never_deletes() {
    let (mut b, [a, z]) = ready();
    b.set_incoming_match(
        Scope::Global,
        Matcher::phrase("Gratis  Gewinn").unwrap(),
        FILTER,
    )
    .unwrap();
    let hit = sms(&mut b, a, 1, "Shop", "Heute: GRATIS, gewinn! jetzt");
    let near = sms(&mut b, a, 2, "Shop", "gratis gewinnspiel");
    let split = sms(&mut b, z, 1, "Shop", "gratis\ngewinn");
    let gap = sms(&mut b, z, 2, "Shop", "gratis ein gewinn");
    assert_eq!(text(&b, a, hit), Sms::Filter);
    assert_eq!(text(&b, a, near), Sms::Notify);
    assert_eq!(text(&b, z, split), Sms::Filter);
    assert_eq!(text(&b, z, gap), Sms::Notify);
    // The body and the object remain; only the notification decision differs.
    assert!(b.object(hit).is_ok());
    // A later removal does not resurrect a decision made at receipt.
    b.set_incoming_match(
        Scope::Global,
        Matcher::phrase("gratis gewinn").unwrap(),
        Rule::default(),
    )
    .unwrap();
    assert_eq!(b.incoming_matches(Scope::Global).unwrap().count(), 0);
    assert_eq!(text(&b, a, hit), Sms::Filter);
    let after = sms(&mut b, a, 3, "Shop", "gratis gewinn");
    assert_eq!(text(&b, a, after), Sms::Notify);
}

#[test]
fn sender_exception_overrides_a_phrase_and_a_phrase_cannot_carry_a_voice_action() {
    let (mut b, [a, z]) = ready();
    let ca = Scope::Card(b.incoming_card(a).unwrap());
    b.set_incoming_match(Scope::Global, Matcher::phrase("angebot").unwrap(), FILTER)
        .unwrap();
    b.set_incoming_match(ca, addr(Part::Start, "Bank"), ALLOW)
        .unwrap();
    let kept = sms(&mut b, a, 1, "BankX", "Angebot");
    let dropped = sms(&mut b, z, 1, "BankX", "Angebot");
    assert_eq!(text(&b, a, kept), Sms::Notify);
    assert_eq!(text(&b, z, dropped), Sms::Filter);
    assert_eq!(
        b.set_incoming_match(Scope::Global, Matcher::phrase("x").unwrap(), REJECT),
        Err(Error::InvalidArgs)
    );
}

#[test]
fn replacement_retires_card_patterns_and_each_list_is_bounded() {
    let (mut b, [a, _]) = ready();
    let ca = Scope::Card(b.incoming_card(a).unwrap());
    b.set_incoming_match(ca, addr(Part::Start, "1"), REJECT)
        .unwrap();
    b.set_incoming_match(Scope::Global, addr(Part::Start, "2"), REJECT)
        .unwrap();
    b.update_line(Line {
        owner: a,
        state: LineState::Searching,
    })
    .unwrap();
    assert_eq!(b.incoming_matches(ca).unwrap().count(), 1);
    b.update_line(Line {
        owner: Binding {
            slot: a.slot,
            generation: 4,
        },
        state: LineState::Absent,
    })
    .unwrap();
    let fresh = Binding {
        slot: a.slot,
        generation: 5,
    };
    b.update_line(Line {
        owner: fresh,
        state: LineState::Home,
    })
    .unwrap();
    let cf = Scope::Card(b.incoming_card(fresh).unwrap());
    assert_eq!(b.incoming_matches(cf).unwrap().count(), 0);
    assert_eq!(b.incoming_matches(Scope::Global).unwrap().count(), 1);
    assert_eq!(b.incoming_matches(ca).err(), Some(Error::Stale));
    for i in 0..MAX_MATCHERS {
        b.set_incoming_match(cf, addr(Part::Start, &format!("9{i}")), REJECT)
            .unwrap();
    }
    assert_eq!(
        b.set_incoming_match(cf, addr(Part::Start, "8"), REJECT),
        Err(Error::TooMany)
    );
    b.set_incoming_match(cf, addr(Part::Start, "90"), Rule::default())
        .unwrap();
    b.set_incoming_match(cf, addr(Part::Start, "8"), REJECT)
        .unwrap();
}

// The record of a caller refused while the other line talks, and the live
// decision for the same caller, come from one lookup. A pattern that blocks
// a ring blocks the missed-call alert as well, on its own scope only.
#[test]
fn a_pattern_refusal_gives_a_record_without_an_alert_like_an_exact_one() {
    for slot in Slot::ALL {
        for card in [false, true] {
            for (part, pat, n, refused) in [
                (Part::Start, "+4930", "+4930123", true),
                (Part::End, "999", "+4917999", true),
                (Part::Contains, "5550", "+491755501", true),
                (Part::Start, "+4930", "+4917123", false),
                (Part::Start, "+4930", "", false),
            ] {
                let (mut b, owners) = ready();
                let owner = owners[slot as usize];
                let other = owners[usize::from(slot == Slot::One)];
                let scope = if card {
                    Scope::Card(b.incoming_card(owner).unwrap())
                } else {
                    Scope::Global
                };
                b.set_incoming_match(scope, addr(part, pat), REJECT)
                    .unwrap();
                let id = b.missed_incoming(owner, n.into()).unwrap();
                assert_eq!(b.missed(id), Some(!refused), "{pat} {n}");
                // The other line is refused only by a global rule.
                let id = b.missed_incoming(other, n.into()).unwrap();
                assert_eq!(b.missed(id), Some(!(refused && !card)), "{pat} {n} other");
            }
        }
    }
    // A call that ended unseen is judged by the same decision.
    let (mut b, [a, _]) = ready();
    b.set_incoming_match(Scope::Global, addr(Part::Start, "+4930"), REJECT)
        .unwrap();
    let id = call(&mut b, a, 1, "+4930777");
    b.call_observed(
        a,
        id,
        a22x_telephony::backend::CallState::Ended,
        a22x_telephony::backend::Reason::Ended,
    )
    .unwrap();
    assert!(b.end_unseen(id));
    assert_eq!(b.missed(id), Some(false));
}
