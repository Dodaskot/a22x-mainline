//! An emergency conversation is never put aside: not by a client on the bus,
//! not by another caller, not for a second call. A model only: nothing here
//! can reach a modem or a network.
mod support;
use ims::client::MultiAction;
use support::*;

/// Three which count everywhere, one of the card and one of the country.
const NUMBERS: [&str; 5] = ["112", "110", "911", "122", "103"];

/// The card names 122, and the line is registered in Ukraine.
fn local(r: &mut Rig) {
    r.b.card_emergency(r.owner, &["122".into()]);
    r.b.emergency_country(r.owner, Some(255));
}

/// An answered outgoing call, alone or as the first of a group.
fn talking(owner: Binding, number: &str, group: bool) -> (Rig, Id) {
    let mut r = Rig::new(owner, true);
    local(&mut r);
    r.online();
    let id = r.req(R::Create(number)).unwrap().created.unwrap();
    let t = token(r.req(R::Start(id)).unwrap());
    let serial = t.serial;
    let _ = r.write(t);
    let _ = r.out(serial, CallEvent::Ringing);
    let _ = r.out(serial, CallEvent::Active);
    if group {
        let _ = r.leg(A, LegState::Active, None);
    }
    assert_eq!(r.state(id), Phase::Active);
    (r, id)
}

#[test]
fn an_emergency_conversation_offers_and_accepts_no_hold() {
    for owner in [ONE, TWO] {
        for number in NUMBERS {
            for group in [false, true] {
                let (mut r, id) = talking(owner, number, group);
                assert!(!r.s.can_hold(&r.b, id), "{number}");
                assert!(!r.s.can_change_hold(&r.b, id, true, false));
                assert!(!r.s.can_add_call(&r.b, owner));
                for held in [true, false] {
                    assert_eq!(r.req(R::SetHeld(id, held)).err(), Some(Error::WrongState));
                }
                assert!(r.req(R::Create("5555")).is_err(), "no second call");
                assert_eq!(r.state(id), Phase::Active);
                // The user can always end it.
                assert!(r.req(R::Hangup(id)).unwrap().intent.is_some());
            }
        }
        for number in ["5555", "999", "101103"] {
            let (r, id) = talking(owner, number, true);
            assert!(r.s.can_hold(&r.b, id) && r.s.can_add_call(&r.b, owner));
        }
    }
}

#[test]
fn a_waiting_caller_does_not_displace_it() {
    for owner in [ONE, TWO] {
        for number in NUMBERS {
            let (mut r, id) = talking(owner, number, true);
            let other = r.waiting();
            assert_eq!(r.state(other), Phase::Waiting);
            for request in [
                R::Answer(other),
                R::HoldAndAccept,
                R::HangupAndAccept,
                R::SetHeld(other, false),
            ] {
                assert_eq!(r.req(request).err(), Some(Error::WrongState));
            }
            assert!(!r.s.can_join(&r.b, other));
            // The caller can be refused.
            let t = token(r.req(R::Hangup(other)).unwrap());
            let action = MultiAction::Drop;
            assert_eq!(t.operation, Operation::Multi { key: B, action });
            assert_eq!(r.state(id), Phase::Active);
        }
    }
}

/// Over the circuit network the modem would do the hold. The request ends here,
/// before the circuit side sees it; its own suites cover the ordinary calls.
#[test]
fn a_circuit_emergency_call_stays_too() {
    for owner in [ONE, TWO] {
        for number in NUMBERS {
            let mut r = Rig::new(owner, true);
            local(&mut r);
            let id = r.req(R::Create(number)).unwrap().created.unwrap();
            let t = ticket(r.req(R::Start(id)).unwrap());
            let _ = r.cs_write(t);
            r.b.call_observed(owner, id, Phase::Active, Reason::Accepted)
                .unwrap();
            assert!(!r.s.owns_ims() && !r.s.can_hold(&r.b, id));
            for request in [R::SetHeld(id, true), R::HoldAndAccept, R::HangupAndAccept] {
                assert_eq!(r.req(request).err(), Some(Error::WrongState));
            }
            assert_eq!(r.state(id), Phase::Active);
        }
    }
}

/// The longer list protects a call that exists. It refuses no dial: a second
/// call to such a number is made as before, and then nobody puts it aside.
#[test]
fn a_local_number_can_still_be_dialed_during_a_call() {
    for owner in [ONE, TWO] {
        for number in ["122", "103"] {
            let (mut r, _) = talking(owner, "5555", true);
            assert!(r.req(R::Create(number)).unwrap().created.is_some());
        }
    }
}
