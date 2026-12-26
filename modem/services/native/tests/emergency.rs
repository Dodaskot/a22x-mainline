//! Emergency numbers of a card and of a country, over the real backend. No
//! bus and no modem; nothing here can dial.
use a22x_telephony::{
    backend::{Backend, CallState, Reason},
    subscription::{Binding, Line, LineState, Selection, Slot},
};
use std::num::NonZeroU32;

const UKRAINE: Option<u16> = Some(255);
const GERMANY: Option<u16> = Some(262);
const BRITAIN: Option<u16> = Some(234);

fn line(b: &mut Backend, slot: Slot, generation: u64, state: LineState) -> Binding {
    let owner = Binding { slot, generation };
    b.update_line(Line { owner, state }).unwrap();
    owner
}

fn ready() -> (Backend, [Binding; 2]) {
    let mut b = Backend::new(NonZeroU32::new(1).unwrap());
    let both = Slot::ALL.map(|slot| line(&mut b, slot, 3, LineState::Home));
    (b, both)
}

#[test]
fn each_line_has_the_numbers_of_its_own_network() {
    let (mut b, [one, two]) = ready();
    assert!(!b.names_emergency(one, "101"));
    b.emergency_country(one, UKRAINE);
    b.emergency_country(two, BRITAIN);
    for number in ["101", "102", "103"] {
        assert!(b.names_emergency(one, number) && !b.names_emergency(two, number));
    }
    assert!(b.names_emergency(two, "999") && !b.names_emergency(one, "999"));
    // Only the whole number, as it is dialed.
    for number in ["", "10", "1011", "+101", "0101", "5555"] {
        assert!(!b.names_emergency(one, number), "{number}");
    }
    // Over the border, and into a network which is not known.
    b.emergency_country(one, GERMANY);
    assert!(!b.names_emergency(one, "101"));
    b.emergency_country(one, UKRAINE);
    b.emergency_country(one, None);
    assert!(!b.names_emergency(one, "101"));
    // A test network and an international one have no country.
    for code in [0, 1, 901, 999] {
        b.emergency_country(one, Some(code));
        assert!(!b.names_emergency(one, "101") && !b.names_emergency(one, "999"));
    }
}

/// Help lines are in the data of Android, too, without a named service.
#[test]
fn help_lines_and_information_are_ordinary_numbers() {
    let (mut b, [one, _]) = ready();
    for (country, numbers) in [
        (228, &["143", "147"][..]),
        (208, &["116111", "116117"]),
        (214, &["016", "116111"]),
        (262, &["115", "116117", "11833"]),
    ] {
        b.emergency_country(one, Some(country));
        for number in numbers {
            assert!(!b.names_emergency(one, number), "{country} {number}");
        }
    }
}

#[test]
fn the_numbers_of_a_card_go_with_it() {
    let (mut b, [one, two]) = ready();
    b.card_emergency(one, &["122".into(), "08".into()]);
    assert!(b.names_emergency(one, "122") && b.names_emergency(one, "08"));
    assert!(!b.names_emergency(two, "122"));
    // Card and country do not displace each other.
    b.emergency_country(one, UKRAINE);
    assert!(b.names_emergency(one, "122") && b.names_emergency(one, "101"));
    let empty = line(&mut b, Slot::One, 4, LineState::Absent);
    for owner in [one, empty] {
        assert!(!b.names_emergency(owner, "122") && !b.names_emergency(owner, "101"));
    }
    // An empty holder has no numbers, whatever a late answer says.
    b.card_emergency(empty, &["122".into()]);
    assert!(!b.names_emergency(empty, "122"));
    let next = line(&mut b, Slot::One, 5, LineState::Home);
    for owner in [one, next] {
        assert!(!b.names_emergency(owner, "122") && !b.names_emergency(owner, "101"));
    }
    // A late answer about the old card says nothing about the new one.
    b.card_emergency(one, &["122".into()]);
    b.emergency_country(one, UKRAINE);
    for owner in [one, next] {
        assert!(!b.names_emergency(owner, "122") && !b.names_emergency(owner, "101"));
    }
}

#[test]
fn a_call_keeps_its_protection_until_it_ends() {
    let (mut b, [one, _]) = ready();
    b.emergency_country(one, UKRAINE);
    let id = b
        .create_call(Selection::Explicit(Slot::One), "103".into())
        .unwrap();
    for lost in [None, GERMANY] {
        b.emergency_country(one, lost);
        assert!(b.names_emergency(one, "103"));
    }
    b.call_observed(one, id, CallState::Ended, Reason::Ended)
        .unwrap();
    b.emergency_country(one, GERMANY);
    assert!(!b.names_emergency(one, "103"));
}
