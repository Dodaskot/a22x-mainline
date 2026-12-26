// SPDX-License-Identifier: GPL-2.0-or-later
//! A caller who could not be presented becomes one terminated record.
use a22x_telephony::{
    backend::{
        screening::{Call, Peer, Rule, Scope},
        Backend, CallState, Direction, Reason, State,
    },
    subscription::{Binding, Line, LineState as L, Slot},
    Error,
};
use std::num::NonZeroU32;

const FIRST: &str = "+5555";
const SECOND: &str = "+6666";

fn fixture(states: [L; 2]) -> (Backend, [Binding; 2]) {
    let mut b = Backend::new(NonZeroU32::MIN);
    let owners = Slot::ALL.map(|slot| {
        let owner = Binding {
            slot,
            generation: 3,
        };
        let state = states[slot as usize];
        b.update_line(Line { owner, state }).unwrap();
        owner
    });
    b.drain().for_each(drop);
    (b, owners)
}

#[test]
fn one_hidden_offer_becomes_one_missed_call_in_both_orders() {
    let mut cases = 0;
    for primary in Slot::ALL {
        for repeats in 1..4 {
            for state in [CallState::Incoming, CallState::Active] {
                let (mut b, owners) = fixture([L::Home, L::Home]);
                let a = owners[primary as usize];
                let other = owners[usize::from(primary == Slot::One)];
                let id = b.incoming(a, 1, FIRST.into(), None).unwrap();
                if state == CallState::Active {
                    b.call_observed(a, id, state, Reason::Accepted).unwrap();
                }
                let before = b.object(id).unwrap().state;
                for _ in 0..repeats {
                    let again = b.incoming(other, 1, SECOND.into(), None);
                    assert_eq!(again, Err(Error::InProgress));
                }
                assert_eq!(b.objects().count(), 1);
                let seen = b.missed_incoming(other, SECOND.into()).unwrap();
                let record = b.object(seen).unwrap();
                assert_eq!((record.owner, &*record.number), (other, SECOND));
                assert_eq!(record.direction, Direction::Incoming);
                assert_eq!(record.state, State::Call(CallState::Ended, Reason::Ended));
                assert_eq!(b.missed(seen), Some(true));
                // The first call can still be answered, held or released.
                assert_eq!((b.object(id).unwrap().state, b.missed(id)), (before, None));
                assert!(b.unresolved().is_none());
                // The number floor of the line was not consumed.
                b.call_observed(a, id, CallState::Ended, Reason::Ended)
                    .unwrap();
                let next = b.incoming(other, 1, SECOND.into(), None).unwrap();
                assert_eq!(b.missed(next), None);
                b.delete(other, seen).unwrap();
                assert_eq!(b.missed(seen), None);
                cases += 1;
            }
        }
    }
    assert_eq!(cases, 12);
}

#[test]
fn records_are_bounded_and_leave_with_their_card() {
    let (mut b, [a, z]) = fixture([L::Home, L::Home]);
    let mut made = 0;
    while b.missed_incoming(a, String::new()).is_ok() {
        made += 1;
        b.drain().for_each(drop);
    }
    assert_eq!(made, a22x_telephony::backend::MAX_MISSED);
    assert_eq!(b.missed_incoming(z, String::new()), Err(Error::TooMany));
    // Neither a live call nor a message loses its place.
    let live = b.incoming(z, 1, FIRST.into(), None).unwrap();
    b.incoming(z, 1, FIRST.into(), Some("fixture".into()))
        .unwrap();
    let next = Binding {
        generation: a.generation + 1,
        ..a
    };
    b.update_line(Line {
        owner: next,
        state: L::Home,
    })
    .unwrap();
    assert_eq!(b.objects().count(), 2);
    assert_eq!(b.missed_incoming(a, String::new()), Err(Error::Stale));
    assert!(b.missed_incoming(next, String::new()).is_ok());
    assert!(b.object(live).is_ok());
    assert_eq!(
        b.missed_incoming(next, "5\n5".into()),
        Err(Error::InvalidArgs)
    );
}

#[test]
fn a_refused_number_has_a_record_without_an_alert_on_its_scope_only() {
    let reject = Rule {
        call: Some(Call::Reject),
        sms: None,
    };
    for slot in Slot::ALL {
        for card in [false, true] {
            let (mut b, owners) = fixture([L::Home, L::Home]);
            let owner = owners[slot as usize];
            let other = owners[usize::from(slot == Slot::One)];
            let scope = if card {
                Scope::Card(b.incoming_card(owner).unwrap())
            } else {
                Scope::Global
            };
            b.set_incoming_rule(scope, Peer::Address(FIRST), reject)
                .unwrap();
            for (line, number, alert) in [
                (owner, FIRST, false),
                (other, FIRST, card),
                (owner, SECOND, true),
                (owner, "", true),
            ] {
                let id = b.missed_incoming(line, number.into()).unwrap();
                assert_eq!(b.missed(id), Some(alert));
            }
        }
    }
}

#[test]
fn only_a_plain_unanswered_end_can_be_marked_later() {
    for (state, reason, marked) in [
        (CallState::Ended, Reason::Ended, true),
        (CallState::Ended, Reason::Failed, false),
        (CallState::Active, Reason::Accepted, false),
    ] {
        let (mut b, [a, _]) = fixture([L::Home, L::Home]);
        let id = b.incoming(a, 1, FIRST.into(), None).unwrap();
        assert!(!b.end_unseen(id));
        b.call_observed(a, id, state, reason).unwrap();
        assert_eq!(b.end_unseen(id), marked);
        assert_eq!(b.end_unseen(id), marked);
        assert_eq!(b.missed(id), marked.then_some(true));
    }
}
