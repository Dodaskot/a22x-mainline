//! A caller refused by a rule of the user, over IMS. The decision comes before
//! a draft, the audio, an object or a conversation is touched.
mod support;
use a22x_telephony::backend::screening::{Call as Verdict, Peer, Presentation, Rule, Scope};
use support::*;

const BLOCKED: &str = "+5555";

fn rule(call: Verdict) -> Rule {
    Rule {
        call: Some(call),
        sms: None,
    }
}

fn block(r: &mut Rig) {
    r.b.set_incoming_rule(Scope::Global, Peer::Address(BLOCKED), rule(Verdict::Reject))
        .unwrap();
}

fn ring(r: &mut Rig, number: Option<&str>) -> Update<'static> {
    r.send(E::Incoming(number.map(str::to_owned)))
}

/// The one Busy, its receipt and the only trace of the caller.
fn refused(r: &mut Rig, u: Update<'static>) {
    assert!(u.blocked_caller && !u.audio_changed && u.cancel_tones.is_none());
    assert!(u.announce == [None; 2] && u.missed.is_none() && u.candidate.is_none());
    let op = u.automatic.unwrap();
    assert_eq!(op, Automatic::Busy);
    // The worker may tell the same ring again. It stays one refusal.
    let again = ring(r, Some(BLOCKED));
    assert!(again.automatic.is_none() && again.announce == [None; 2]);
    let t = token(r.req(Request::Automatic(op)).unwrap());
    assert!(matches!(r.start(t), support::ims::Command::Busy));
    let seen = r.finish(t, Outcome::Confirmed).missed.unwrap();
    assert_eq!((seen.owner, seen.number.as_str()), (r.owner, BLOCKED));
    let id = r.b.missed_incoming(seen.owner, seen.number).unwrap();
    assert_eq!(r.b.missed(id), Some(false), "a record without an alert");
    let end = r.send(E::Ended("busy".into()));
    assert!(end.missed.is_none() && end.automatic.is_none());
    r.b.delete(r.owner, id).unwrap();
}

#[test]
fn a_blocked_caller_touches_neither_a_draft_nor_the_audio_nor_a_conversation() {
    for (line, other) in [(ONE, TWO), (TWO, ONE)] {
        // Nothing, a call being typed on either line, a call on the other SIM.
        for (at, talking) in [
            (None, false),
            (Some(line), false),
            (Some(other), false),
            (Some(other), true),
        ] {
            let mut r = Rig::new(line, false);
            r.online();
            block(&mut r);
            let mut kept = None;
            if let Some(at) = at {
                r.owner = at;
                let id = r.draft();
                if talking {
                    let t = ticket(r.req(R::Start(id)).unwrap());
                    let _ = r.cs_write(t);
                    let _ = r.frame(1, &[2, 6, 2, 1, 0, 0, 1, 1, 1, 0, 0, 0]).unwrap();
                }
                r.owner = line;
                kept = Some((id, r.state(id)));
            }
            r.b.drain().for_each(drop);
            let audio = r.s.audio_roster(&r.b).unwrap();
            let u = ring(&mut r, Some(BLOCKED));
            assert!(r.b.drain().next().is_none(), "no object changed");
            assert_eq!(r.s.audio_roster(&r.b).unwrap(), audio);
            refused(&mut r, u);
            assert_eq!(r.s.audio_roster(&r.b).unwrap(), audio);
            if let Some((id, state)) = kept {
                assert_eq!(r.state(id), state);
                r.owner = at.unwrap();
                if state == Phase::Draft {
                    assert!(r.req(R::Start(id)).is_ok(), "it can still be dialed");
                }
            }
        }
    }
}

#[test]
fn only_an_explicit_rule_for_a_known_number_refuses() {
    for owner in [ONE, TWO] {
        for (number, broad) in [
            (Some("+4444"), false),
            (None, true),
            (Some(""), true),
            (Some("anonymous"), true),
            // The emergency services themselves.
            (Some("112"), true),
            (Some("103"), true),
        ] {
            let mut r = Rig::new(owner, false);
            r.b.emergency_country(owner, Some(255));
            r.online();
            block(&mut r);
            if broad {
                for peer in [
                    Peer::Address("112"),
                    Peer::Address("103"),
                    Peer::Address("anonymous"),
                    Peer::Presentation(Presentation::Withheld),
                    Peer::Presentation(Presentation::Unknown),
                ] {
                    r.b.set_incoming_rule(Scope::Global, peer, rule(Verdict::Reject))
                        .unwrap();
                }
            }
            let u = ring(&mut r, number);
            assert!(!u.blocked_caller && u.automatic.is_none(), "{number:?}");
            let id = u.announce[0].expect("the phone rings");
            assert_eq!(r.state(id), Phase::Incoming);
        }
    }
}

#[test]
fn a_callback_of_the_emergency_services_rings_despite_a_rule() {
    for (line, marked) in [(ONE, ONE), (ONE, TWO), (TWO, TWO), (TWO, ONE)] {
        let mut r = Rig::new(line, false);
        r.online();
        block(&mut r);
        if marked != line {
            r.owner = marked;
            r.online();
        }
        let u = r.notice(N::Publish(E::EmergencyCallback), None).unwrap();
        assert!(u.emergency_callback && u.announce == [None; 2]);
        r.owner = line;
        assert!(ring(&mut r, Some(BLOCKED)).announce[0].is_some());
    }
}

/// The transport did not say whether the refusal went out. It is not sent a
/// second time, and the caller still leaves the one record.
#[test]
fn an_uncertain_refusal_is_not_repeated() {
    for owner in [ONE, TWO] {
        let mut r = Rig::new(owner, false);
        r.online();
        block(&mut r);
        let op = ring(&mut r, Some(BLOCKED)).automatic.unwrap();
        let t = token(r.req(Request::Automatic(op)).unwrap());
        let _ = r.start(t);
        let u = r.finish(t, Outcome::Unknown);
        assert_eq!(u.missed.unwrap().number, BLOCKED);
        assert_eq!(r.s.uncertain(), Some(t));
        for _ in 0..2 {
            let u = ring(&mut r, Some(BLOCKED));
            assert!(u.automatic.is_none() && u.announce == [None; 2]);
        }
    }
}
