//! Exercise the real single-writer object lifecycle without any bus, transport,
//! user settings, or address in diagnostics.
use a22x_telephony::{
    backend::{
        screening::{Alert, Call, Decision, Peer, Presentation, Rule, Scope, Sms, MAX_RULES},
        Action, Backend, CallState, Change, Direction, Id, Reason, SmsState, State,
    },
    subscription::{Binding, Line, LineState, Selection, Slot},
    Error,
};
use std::num::NonZeroU32;

const GLOBAL: Scope = Scope::Global;
const SENDER: &str = "Maple";
const OTHER: &str = "Birch";
const BODY: &str = "Листя";
const BLOCK: Rule = Rule {
    call: Some(Call::Reject),
    sms: Some(Sms::Filter),
};
const ALLOW: Rule = Rule {
    call: Some(Call::Ring),
    sms: Some(Sms::Notify),
};

fn line(slot: Slot, generation: u64, state: LineState) -> Line {
    Line {
        owner: Binding { slot, generation },
        state,
    }
}

fn ready(epoch: u32, first_home: bool) -> (Backend, [Binding; 2]) {
    let mut b = Backend::new(NonZeroU32::new(epoch).unwrap());
    // Deliberately identical generations and peers on different slots.
    let both = Slot::ALL.map(|slot| {
        let home = (slot == Slot::One) == first_home;
        let l = line(
            slot,
            3,
            if home {
                LineState::Home
            } else {
                LineState::Roaming
            },
        );
        b.update_line(l).unwrap();
        l.owner
    });
    b.drain().for_each(drop);
    (b, both)
}

fn rule(b: &mut Backend, scope: Scope, r: Rule) {
    b.set_incoming_rule(scope, Peer::Address(SENDER), r)
        .unwrap();
}

fn sms(b: &mut Backend, owner: Binding, seq: u64, peer: &str) -> Id {
    b.incoming(owner, seq, peer.to_owned(), Some(BODY.to_owned()))
        .unwrap()
}

fn call(b: &mut Backend, owner: Binding, seq: u64, peer: &str) -> Id {
    b.incoming(owner, seq, peer.to_owned(), None).unwrap()
}

fn once(b: &mut Backend, owner: Binding, id: Id, decision: Decision) {
    assert_eq!(b.incoming_decision(owner, id), Ok(decision));
    assert_eq!(
        b.take_incoming_alert(owner, id),
        Ok(Some(Alert::First(decision)))
    );
    assert_eq!(b.take_incoming_alert(owner, id), Ok(None));
}

fn choices() -> impl Iterator<Item = Rule> {
    [
        None,
        Some(Call::Ring),
        Some(Call::Silence),
        Some(Call::Reject),
    ]
    .into_iter()
    .flat_map(|call| {
        [None, Some(Sms::Notify), Some(Sms::Filter)]
            .into_iter()
            .map(move |sms| Rule { call, sms })
    })
}

#[test]
fn independent_call_and_sms_overrides_on_both_registered_lines() {
    let mut cases = 0;
    for global in choices() {
        for local in choices() {
            for target in Slot::ALL {
                for home in [true, false] {
                    let (mut b, both) = ready(1, home);
                    rule(&mut b, GLOBAL, global);
                    let card = b.incoming_card(both[target as usize]).unwrap();
                    rule(&mut b, Scope::Card(card), local);
                    for owner in both {
                        let same = owner.slot == target;
                        let mut voice = global.call.unwrap_or(Call::Ring);
                        let mut message = global.sms.unwrap_or(Sms::Notify);
                        if same {
                            if let Some(v) = local.call {
                                voice = v;
                            }
                            if let Some(m) = local.sms {
                                message = m;
                            }
                        }
                        let v = call(&mut b, owner, 1, SENDER);
                        let m = sms(&mut b, owner, 1, SENDER);
                        once(&mut b, owner, v, Decision::Call(voice));
                        once(&mut b, owner, m, Decision::Sms(message));
                        assert_eq!(b.unresolved(), None);
                        assert_eq!(
                            b.object(v).unwrap().state,
                            State::Call(CallState::Incoming, Reason::Incoming)
                        );
                        b.call_progress(owner, v, CallState::Ended).unwrap();
                    }
                    assert_eq!(b.objects().count(), 4);
                    cases += 1;
                }
            }
        }
    }
    assert_eq!(cases, 576);
}

#[test]
fn block_from_history_retains_body_and_never_realerts_on_unblock() {
    let (mut b, [a, z]) = ready(1, true);
    let logged = call(&mut b, a, 1, SENDER);
    b.call_progress(a, logged, CallState::Ended).unwrap();
    let scope = Scope::Card(b.incoming_card(a).unwrap());
    b.set_incoming_rule_from_item(a, logged, SENDER, scope, BLOCK)
        .unwrap();
    b.drain().for_each(drop);
    let hidden = sms(&mut b, a, 1, SENDER);
    let visible = sms(&mut b, z, 1, SENDER);
    once(&mut b, a, hidden, Decision::Sms(Sms::Filter));
    once(&mut b, z, visible, Decision::Sms(Sms::Notify));
    let history: Vec<_> = b.drain().collect();
    for (pos, (id, owner)) in [(hidden, a), (visible, z)].into_iter().enumerate() {
        assert_eq!(
            history[pos],
            Change::Added {
                id,
                owner,
                direction: Direction::Incoming,
                state: State::Sms(SmsState::Received)
            }
        );
    }
    assert_eq!(history.len(), 2);
    b.set_incoming_rule_from_item(a, hidden, SENDER, scope, Rule::default())
        .unwrap();
    assert_eq!(b.incoming_rules(scope).unwrap().count(), 0);
    assert_eq!(b.take_incoming_alert(a, hidden), Ok(None));
    assert_eq!(b.drain().count(), 0);
    let original = b.object(hidden).unwrap();
    assert!(original.text.as_deref() == Some(BODY) && original.number == SENDER);
    assert_eq!(
        b.incoming(a, 1, SENDER.into(), Some(BODY.into())),
        Err(Error::Stale)
    );
    let next = sms(&mut b, a, 2, SENDER);
    once(&mut b, a, next, Decision::Sms(Sms::Notify));
    b.set_incoming_rule_from_item(a, next, SENDER, GLOBAL, BLOCK)
        .unwrap();
    let v = call(&mut b, z, 1, SENDER);
    once(&mut b, z, v, Decision::Call(Call::Reject));
    assert_eq!(b.take_incoming_alert(a, next), Ok(None));
}

#[test]
fn late_consumer_does_not_notify_for_a_previously_blocked_sms() {
    let (mut b, [a, z]) = ready(1, true);
    rule(&mut b, GLOBAL, BLOCK);
    let old = sms(&mut b, a, 1, SENDER);
    let sibling = sms(&mut b, z, 1, SENDER);
    // A window can open after an unblock and after the membership events.
    b.drain().for_each(drop);
    rule(&mut b, GLOBAL, Rule::default());
    once(&mut b, a, old, Decision::Sms(Sms::Filter));
    once(&mut b, z, sibling, Decision::Sms(Sms::Filter));
    let next = sms(&mut b, a, 2, SENDER);
    once(&mut b, a, next, Decision::Sms(Sms::Notify));
    assert_eq!(b.objects().count(), 3);
}

#[test]
fn stale_history_wrong_line_and_changed_caller_cannot_edit_or_consume() {
    let (mut b, [a, z]) = ready(1, true);
    let other = Scope::Card(b.incoming_card(z).unwrap());
    let id = call(&mut b, a, 1, SENDER);
    assert_eq!(b.take_incoming_alert(z, id), Err(Error::Stale));
    assert_eq!(
        b.set_incoming_rule_from_item(z, id, SENDER, GLOBAL, BLOCK),
        Err(Error::Stale)
    );
    assert_eq!(
        b.set_incoming_rule_from_item(a, id, SENDER, other, BLOCK),
        Err(Error::Stale)
    );
    b.call_number(a, id, OTHER.into()).unwrap();
    assert_eq!(
        b.set_incoming_rule_from_item(a, id, SENDER, GLOBAL, BLOCK),
        Err(Error::Stale)
    );
    once(&mut b, a, id, Decision::Call(Call::Ring));
    b.call_progress(a, id, CallState::Ended).unwrap();
    assert_eq!(b.take_incoming_alert(a, id), Err(Error::WrongState));
    b.delete(a, id).unwrap();
    assert_eq!(b.take_incoming_alert(a, id), Err(Error::NotFound));
    assert_eq!(
        b.set_incoming_rule_from_item(a, id, OTHER, GLOBAL, BLOCK),
        Err(Error::NotFound)
    );
    assert_eq!(b.incoming_rules(other).unwrap().count(), 0);
    assert_eq!(b.incoming_rules(GLOBAL).unwrap().count(), 0);
}

#[test]
fn successful_replacement_retires_only_the_old_generation() {
    for slot in Slot::ALL {
        let (mut b, both) = ready(1, true);
        let a = both[slot as usize];
        let z = both[1 - slot as usize];
        let here = Scope::Card(b.incoming_card(a).unwrap());
        let there = Scope::Card(b.incoming_card(z).unwrap());
        rule(&mut b, GLOBAL, BLOCK);
        rule(&mut b, here, ALLOW);
        rule(&mut b, there, ALLOW);
        let old = sms(&mut b, a, 1, SENDER);
        let saved = sms(&mut b, z, 1, SENDER);
        assert_eq!(
            b.update_line(line(slot, 2, LineState::Home)),
            Err(Error::Stale)
        );
        assert_eq!(
            b.update_line(line(slot, 3, LineState::Absent)),
            Err(Error::Stale)
        );
        b.update_line(line(slot, 3, LineState::Searching)).unwrap();
        assert_eq!(b.incoming_rules(here).unwrap().count(), 1);
        once(&mut b, a, old, Decision::Sms(Sms::Notify));
        b.update_line(line(slot, 4, LineState::Absent)).unwrap();
        assert_eq!(b.incoming_card(b.line(slot).owner), Err(Error::WrongState));
        for state in [LineState::Pin, LineState::Puk] {
            b.update_line(line(slot, 5, state)).unwrap();
            assert_eq!(b.incoming_card(b.line(slot).owner), Err(Error::WrongState));
        }
        let fresh = line(slot, 5, LineState::Home);
        b.update_line(fresh).unwrap();
        assert_eq!(b.take_incoming_alert(a, old), Err(Error::Stale));
        assert_eq!(
            b.take_incoming_alert(fresh.owner, old),
            Err(Error::NotFound)
        );
        assert_eq!(
            b.set_incoming_rule_from_item(a, old, SENDER, GLOBAL, ALLOW),
            Err(Error::Stale)
        );
        assert_eq!(
            b.set_incoming_rule(here, Peer::Address(SENDER), ALLOW),
            Err(Error::Stale)
        );
        assert!(matches!(b.incoming_rules(here), Err(Error::Stale)));
        let replaced = Scope::Card(b.incoming_card(fresh.owner).unwrap());
        assert_eq!(b.incoming_rules(replaced).unwrap().count(), 0);
        let now = sms(&mut b, fresh.owner, 1, SENDER);
        once(&mut b, fresh.owner, now, Decision::Sms(Sms::Filter));
        let v = call(&mut b, fresh.owner, 1, SENDER);
        once(&mut b, fresh.owner, v, Decision::Call(Call::Reject));
        once(&mut b, z, saved, Decision::Sms(Sms::Notify));
        assert_eq!(b.incoming_rules(there).unwrap().count(), 1);
    }
}

#[test]
fn restart_requires_explicit_global_reload_and_rejects_old_card_handles() {
    let (mut previous, [a, _]) = ready(1, true);
    rule(&mut previous, GLOBAL, BLOCK);
    let old = Scope::Card(previous.incoming_card(a).unwrap());
    rule(&mut previous, old, ALLOW);
    let prior = sms(&mut previous, a, 1, SENDER);
    let (mut next, _) = ready(2, true);
    assert_eq!(next.incoming_rules(GLOBAL).unwrap().count(), 0);
    for (peer, r) in previous.incoming_rules(GLOBAL).unwrap() {
        next.set_incoming_rule(GLOBAL, peer, r).unwrap();
    }
    assert_eq!(
        next.set_incoming_rule(old, Peer::Address(SENDER), ALLOW),
        Err(Error::Stale)
    );
    let now = sms(&mut next, a, 1, SENDER);
    assert_eq!(
        next.set_incoming_rule_from_item(a, prior, SENDER, GLOBAL, ALLOW),
        Err(Error::NotFound)
    );
    assert_eq!(next.take_incoming_alert(a, prior), Err(Error::NotFound));
    once(&mut next, a, now, Decision::Sms(Sms::Filter));
}

#[test]
fn empty_caller_needs_positive_presentation_and_never_matches_an_sms() {
    use Presentation::{Unavailable, Unknown, Withheld};
    for (kind, expected) in [
        (Withheld, Call::Reject),
        (Unknown, Call::Silence),
        (Unavailable, Call::Ring),
    ] {
        let (mut b, [a, z]) = ready(1, true);
        for (key, value) in [
            (Withheld, Call::Reject),
            (Unknown, Call::Silence),
            (Unavailable, Call::Reject),
        ] {
            b.set_incoming_rule(
                GLOBAL,
                Peer::Presentation(key),
                Rule {
                    call: Some(value),
                    sms: None,
                },
            )
            .unwrap();
        }
        let here = Scope::Card(b.incoming_card(a).unwrap());
        b.set_incoming_rule(
            here,
            Peer::Presentation(Unavailable),
            Rule {
                call: Some(Call::Ring),
                sms: None,
            },
        )
        .unwrap();
        assert_eq!(
            b.set_incoming_rule(GLOBAL, Peer::Presentation(kind), BLOCK),
            Err(Error::InvalidArgs)
        );
        let id = call(&mut b, a, 1, "");
        assert_eq!(b.confirm_presentation(z, id, kind), Err(Error::Stale));
        assert_eq!(
            b.set_incoming_rule_from_item(a, id, "", GLOBAL, BLOCK),
            Err(Error::InvalidArgs)
        );
        assert_eq!(b.incoming_decision(a, id), Ok(Decision::Call(Call::Ring)));
        b.confirm_presentation(a, id, kind).unwrap();
        once(&mut b, a, id, Decision::Call(expected));
        let m = sms(&mut b, a, 1, "");
        assert_eq!(b.confirm_presentation(a, m, kind), Err(Error::WrongState));
        once(&mut b, a, m, Decision::Sms(Sms::Notify));
        b.call_progress(a, id, CallState::Ended).unwrap();
        assert_eq!(b.confirm_presentation(a, id, kind), Err(Error::WrongState));
    }
}

#[test]
fn cs_late_id_updates_one_alert_and_clears_old_presentation() {
    for combined in [true, false] {
        let (mut b, [_, z]) = ready(1, true);
        b.update_line(line(z.slot, z.generation, LineState::Searching))
            .unwrap();
        let card = Scope::Card(b.incoming_card(z).unwrap());
        rule(&mut b, card, BLOCK);
        b.set_incoming_rule(
            GLOBAL,
            Peer::Presentation(Presentation::Withheld),
            Rule {
                call: Some(Call::Silence),
                sms: None,
            },
        )
        .unwrap();
        let id = b.incoming_cs(z, 1).unwrap().object();
        once(&mut b, z, id, Decision::Call(Call::Ring));
        b.confirm_presentation(z, id, Presentation::Withheld)
            .unwrap();
        assert_eq!(
            b.take_incoming_alert(z, id),
            Ok(Some(Alert::UpdateCall(Call::Silence)))
        );
        if combined {
            b.observe_call(
                z,
                id,
                CallState::Incoming.mm(),
                Reason::Incoming,
                Some(OTHER.into()),
            )
            .unwrap();
        } else {
            b.call_number(z, id, OTHER.into()).unwrap();
        }
        assert_eq!(
            b.confirm_presentation(z, id, Presentation::Withheld),
            Err(Error::WrongState)
        );
        assert_eq!(
            b.take_incoming_alert(z, id),
            Ok(Some(Alert::UpdateCall(Call::Ring)))
        );
        b.call_number(z, id, String::new()).unwrap();
        assert_eq!(b.take_incoming_alert(z, id), Ok(None));
        b.call_number(z, id, SENDER.into()).unwrap();
        assert_eq!(
            b.take_incoming_alert(z, id),
            Ok(Some(Alert::UpdateCall(Call::Reject)))
        );
        rule(&mut b, card, ALLOW);
        assert_eq!(b.take_incoming_alert(z, id), Ok(None));
        rule(&mut b, card, BLOCK);
        assert_eq!(b.take_incoming_alert(z, id), Ok(None));
        assert_eq!(b.unresolved(), None);
    }
}

#[test]
fn waiting_call_is_distinct_from_an_accepted_or_pending_answer() {
    let (mut b, [a, _]) = ready(1, true);
    let live = call(&mut b, a, 1, SENDER);
    b.call_observed(a, live, CallState::Active, Reason::Accepted)
        .unwrap();
    rule(&mut b, GLOBAL, BLOCK);
    assert_eq!(b.take_incoming_alert(a, live), Err(Error::WrongState));
    let waiting = b.incoming_waiting(a, 2, SENDER.into()).unwrap();
    once(&mut b, a, waiting, Decision::Call(Call::Reject));
    b.call_progress(a, waiting, CallState::Ended).unwrap();
    assert_eq!(b.take_incoming_alert(a, waiting), Err(Error::WrongState));
    b.call_progress(a, live, CallState::Ended).unwrap();
    let pending = call(&mut b, a, 3, SENDER);
    // The local state machine owns the answer. No ticket is dispatched.
    b.begin(pending, Action::Answer, 1).unwrap();
    assert_eq!(b.take_incoming_alert(a, pending), Err(Error::InProgress));
}

#[test]
fn numeric_keys_preserve_plus_and_all_digits_and_opaque_senders_are_exact() {
    let (mut b, [a, _]) = ready(1, true);
    let left = "7".repeat(4);
    let tail = "8".repeat(6);
    let full = format!("+{left}{tail}");
    let formatted = format!(" +({left})-{tail} ");
    b.set_incoming_rule(GLOBAL, Peer::Address(&formatted), BLOCK)
        .unwrap();
    rule(&mut b, GLOBAL, BLOCK);
    let inputs = [
        (full, Sms::Filter),
        (formatted, Sms::Filter),
        (format!("{left}{tail}"), Sms::Notify),
        (format!("+{tail}{tail}"), Sms::Notify),
        (tail, Sms::Notify),
        (SENDER.into(), Sms::Filter),
        (SENDER.to_lowercase(), Sms::Notify),
        (format!(" {SENDER}"), Sms::Notify),
        (String::new(), Sms::Notify),
    ];
    for (n, (peer, expected)) in inputs.into_iter().enumerate() {
        let id = sms(&mut b, a, n as u64 + 1, &peer);
        once(&mut b, a, id, Decision::Sms(expected));
    }
    for bad in ["", "  ", "+", "--", "( )", "\n", &"X".repeat(257)] {
        assert_eq!(
            b.set_incoming_rule(GLOBAL, Peer::Address(bad), BLOCK),
            Err(Error::InvalidArgs)
        );
    }
    assert_eq!(b.incoming_rules(GLOBAL).unwrap().count(), 2);
}

#[test]
fn outgoing_drafts_cannot_be_screened_or_edit_the_incoming_list() {
    let (mut b, [a, _]) = ready(1, true);
    let peer = "5".repeat(5);
    let call = b
        .create_call(Selection::Explicit(a.slot), peer.clone())
        .unwrap();
    let sms = b
        .create_sms(Selection::Explicit(a.slot), peer.clone(), BODY.into())
        .unwrap();
    b.set_incoming_rule(GLOBAL, Peer::Address(&peer), BLOCK)
        .unwrap();
    for id in [call, sms] {
        assert_eq!(b.take_incoming_alert(a, id), Err(Error::WrongState));
        assert_eq!(
            b.set_incoming_rule_from_item(a, id, &peer, GLOBAL, ALLOW),
            Err(Error::WrongState)
        );
    }
    assert_eq!(b.unresolved(), None);
}

#[test]
fn full_global_list_still_allows_removal_edit_and_local_exception() {
    let (mut b, [a, _]) = ready(1, true);
    rule(&mut b, GLOBAL, BLOCK);
    for n in 1..MAX_RULES {
        b.set_incoming_rule(GLOBAL, Peer::Address(&format!("Tree{n:x}")), BLOCK)
            .unwrap();
    }
    assert_eq!(b.incoming_rules(GLOBAL).unwrap().count(), MAX_RULES);
    assert_eq!(
        b.set_incoming_rule(GLOBAL, Peer::Address(OTHER), BLOCK),
        Err(Error::TooMany)
    );
    let card = Scope::Card(b.incoming_card(a).unwrap());
    rule(&mut b, card, ALLOW);
    rule(&mut b, GLOBAL, ALLOW);
    rule(&mut b, GLOBAL, Rule::default());
    b.set_incoming_rule(GLOBAL, Peer::Address(OTHER), BLOCK)
        .unwrap();
    assert_eq!(b.incoming_rules(GLOBAL).unwrap().count(), MAX_RULES);
}

#[cfg(feature = "sms-store")]
#[test]
fn verified_inbox_publication_while_searching_shares_the_same_policy() {
    let (mut b, [a, z]) = ready(1, true);
    let card = Scope::Card(b.incoming_card(z).unwrap());
    rule(&mut b, card, BLOCK);
    b.update_line(line(z.slot, z.generation, LineState::Searching))
        .unwrap();
    let (mut peer, mut body) = (SENDER.to_owned(), BODY.to_owned());
    let id = b.publish_stored_sms(z, 1, &mut peer, &mut body).unwrap();
    assert!(peer.is_empty() && body.is_empty());
    rule(&mut b, card, Rule::default());
    once(&mut b, z, id, Decision::Sms(Sms::Filter));
    assert!(b.object(id).unwrap().text.as_deref() == Some(BODY));
    let other = sms(&mut b, a, 1, SENDER);
    once(&mut b, a, other, Decision::Sms(Sms::Notify));
    b.update_line(line(z.slot, z.generation, LineState::Home))
        .unwrap();
    assert_eq!(
        b.incoming(z, 1, SENDER.into(), Some(BODY.into())),
        Err(Error::Stale)
    );
}
