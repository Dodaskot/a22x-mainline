use a22x_telephony::{
    backend::{
        Action, Backend, CallState, Change, Direction, Id, Outcome, Reason, SmsState, Start, State,
        Ticket, CALL_ROOM, MAX_OBJECTS, MAX_TEXT_BYTES,
    },
    subscription::{
        Binding, Line, LineState,
        Selection::*,
        Service,
        Slot::{self, One, Two},
    },
    Error,
};
use std::num::NonZeroU32;

const TEST: &str = "00000001";

fn line(slot: Slot, generation: u64, state: LineState) -> Line {
    Line {
        owner: Binding { slot, generation },
        state,
    }
}

fn ready() -> Backend {
    let mut b = Backend::new(NonZeroU32::new(17).unwrap());
    b.update_line(line(One, 8, LineState::Home)).unwrap();
    b.update_line(line(Two, 14, LineState::Roaming)).unwrap();
    b.drain().for_each(drop);
    b
}

fn start(b: &mut Backend, id: Id, action: Action) -> Ticket {
    let Start::Submit(ticket) = b.begin(id, action, 1).unwrap() else {
        panic!("no dispatch")
    };
    ticket
}

fn confirm(b: &mut Backend, id: Id, action: Action) {
    let ticket = start(b, id, action);
    b.finish(ticket, Outcome::Confirmed, 2).unwrap();
}

#[test]
fn pending_voice_dispatch_excludes_sms_and_unresolved_receipts() {
    let mut b = ready();
    let sms = b
        .create_sms(Explicit(One), TEST.into(), "data".into())
        .unwrap();
    let send = start(&mut b, sms, Action::Send);
    assert_eq!(b.check_voice_submission(send, 1), Err(Error::Stale));
    assert_eq!(b.finish(send, Outcome::Rejected, 2), Err(Error::Rejected));
    let id = b.create_call(Explicit(Two), TEST.into()).unwrap();
    let dial = start(&mut b, id, Action::Start);
    assert_eq!(b.check_voice_submission(dial, 0), Err(Error::Protocol));
    b.check_voice_submission(dial, 1).unwrap();
    assert_eq!(
        b.check_voice_submission(dial, dial.deadline()),
        Err(Error::Timeout)
    );
    assert_eq!(b.finish(dial, Outcome::Unknown, 2), Err(Error::Timeout));
    assert_eq!(b.check_voice_submission(dial, 3), Err(Error::Stale));
    assert_eq!(b.unresolved(), Some(dial));
}

#[test]
fn one_release_after_confirmed_answer_cannot_rebind_or_infer_active() {
    for slot in [One, Two] {
        let mut b = ready();
        let owner = b.line(slot).owner;
        let id = b.incoming(owner, 1, TEST.into(), None).unwrap();
        b.drain().for_each(drop);
        let answer = start(&mut b, id, Action::Answer);
        assert_eq!(b.reserve(usize::MAX), Err(Error::TooMany));
        b.reserve(5).unwrap();
        assert_eq!(b.supersede_answer(answer, 0), Err(Error::Protocol));
        let end = b.supersede_answer(answer, 3).unwrap();
        assert_eq!(end.action(), Action::Hangup);
        assert_eq!((end.owner(), end.object()), (owner, id));
        assert!(end.serial() > answer.serial());
        assert_eq!(b.supersede_answer(answer, 4), Err(Error::Stale));
        assert_eq!(b.supersede_answer(end, 4), Err(Error::Stale));
        assert_eq!(b.finish(answer, Outcome::Confirmed, 4), Err(Error::Stale));
        assert_eq!(b.unresolved(), Some(end));
        assert_eq!(b.drain().count(), 0);
        b.finish(end, Outcome::Confirmed, 5).unwrap();
        assert_eq!(
            b.object(id).unwrap().state,
            State::Call(CallState::Ended, Reason::Ended)
        );
    }
}

#[test]
fn expired_unknown_or_replaced_answers_do_not_allow_implicit_release() {
    for scenario in 0..3 {
        let mut b = ready();
        let owner = b.line(Two).owner;
        let id = b.incoming(owner, 1, TEST.into(), None).unwrap();
        let t = start(&mut b, id, Action::Answer);
        match scenario {
            0 => assert_eq!(b.supersede_answer(t, t.deadline()), Err(Error::Timeout)),
            1 => {
                assert_eq!(b.finish(t, Outcome::Unknown, 2), Err(Error::Timeout));
                assert_eq!(b.supersede_answer(t, 3), Err(Error::Stale));
            }
            _ => {
                b.update_line(line(Two, 15, LineState::Home)).unwrap();
                assert_eq!(b.supersede_answer(t, 3), Err(Error::Stale));
            }
        }
        assert_eq!(b.unresolved(), Some(t));
    }
}

#[test]
fn explicit_selection_never_follows_a_fallback_policy() {
    let mut b = ready();
    b.prefer(Service::Data, One);
    b.update_line(line(One, 8, LineState::Searching)).unwrap();
    for sel in [
        Explicit(One),
        Preferred,
        AutomaticData {
            allow_roaming_fallback: false,
        },
    ] {
        assert_eq!(b.choose(Service::Data, sel), Err(Error::WrongState));
    }
    let automatic = AutomaticData {
        allow_roaming_fallback: true,
    };
    assert_eq!(b.choose(Service::Voice, automatic), Err(Error::InvalidArgs));
    let choice = b.choose(Service::Data, automatic).unwrap();
    assert!(choice.fallback);
    assert_eq!(choice.owner.slot, Two);
    assert_eq!(b.preferences(), [None, None, Some(One)]);
    b.prefer(Service::Voice, Two);
    assert_eq!(
        b.choose(Service::Messaging, Preferred),
        Err(Error::WrongState)
    );
}

#[test]
fn two_phase_calls_keep_the_owner_and_are_idempotent_only_while_dialing() {
    let mut b = ready();
    b.prefer(Service::Voice, Two);
    let id = b.create_call(Preferred, TEST.into()).unwrap();
    let owner = b.line(Two).owner;
    assert_eq!(b.unresolved(), None);
    assert_eq!(
        b.drain().collect::<Vec<_>>(),
        vec![Change::Added {
            id,
            owner,
            direction: Direction::Outgoing,
            state: State::Call(CallState::Draft, Reason::None)
        }]
    );
    b.prefer(Service::Voice, One);
    assert_eq!(b.delete(b.line(One).owner, id), Err(Error::InvalidArgs));
    let t = start(&mut b, id, Action::Start);
    assert_eq!(t.owner(), owner);
    assert_eq!(b.begin(id, Action::Start, 2), Err(Error::InProgress));
    b.finish(t, Outcome::Confirmed, 3).unwrap();
    assert_eq!(b.begin(id, Action::Start, 4), Ok(Start::AlreadyStarted));
    assert_eq!(
        b.create_call(Explicit(One), TEST.into()),
        Err(Error::InProgress)
    );
    assert_eq!(
        b.call_progress(b.line(One).owner, id, CallState::Alerting),
        Err(Error::Stale)
    );
    b.call_progress(owner, id, CallState::Alerting).unwrap();
    assert_eq!(b.begin(id, Action::Start, 5), Ok(Start::AlreadyStarted));
    b.call_progress(owner, id, CallState::Active).unwrap();
    assert_eq!(b.begin(id, Action::Start, 6), Err(Error::WrongState));
    assert_eq!(b.delete(owner, id), Err(Error::WrongState));
    confirm(&mut b, id, Action::Hangup);
    b.delete(owner, id).unwrap();
    assert!(matches!(b.drain().last(), Some(Change::Removed {id:gone,..}) if gone == id));
}

#[test]
fn sms_no_retry_and_no_false_received_status() {
    let mut b = ready();
    b.prefer(Service::Messaging, One);
    let id = b.create_sms(Preferred, TEST.into(), "text".into()).unwrap();
    b.prefer(Service::Messaging, Two);
    let t = start(&mut b, id, Action::Send);
    assert_eq!(t.owner(), b.line(One).owner);
    assert_eq!(b.begin(id, Action::Send, 2), Err(Error::InProgress));
    assert_eq!(b.finish(t, Outcome::Rejected, 2), Err(Error::Rejected));
    assert_eq!(b.object(id).unwrap().state, State::Sms(SmsState::Failed));
    assert_eq!(SmsState::Failed.mm(), 0);
    assert_eq!(b.object(id).unwrap().direction, Direction::Outgoing);
    assert_eq!(b.begin(id, Action::Send, 3), Err(Error::WrongState));
    assert_eq!(b.finish(t, Outcome::Confirmed, 4), Err(Error::Stale));
    let second = b
        .create_sms(Explicit(Two), TEST.into(), "text".into())
        .unwrap();
    confirm(&mut b, second, Action::Send);
    assert_eq!(b.object(second).unwrap().state, State::Sms(SmsState::Sent));
    assert_eq!(b.begin(second, Action::Send, 4), Err(Error::WrongState));
}

#[test]
fn timeout_fences_the_single_writer_and_requires_the_matching_receipt() {
    let mut b = ready();
    let id = b
        .create_sms(Explicit(One), TEST.into(), "a".into())
        .unwrap();
    let sms = b
        .create_sms(Explicit(Two), TEST.into(), "b".into())
        .unwrap();
    let earlier = start(&mut b, id, Action::Send);
    b.finish(earlier, Outcome::Confirmed, 2).unwrap();
    let t = start(&mut b, sms, Action::Send);
    assert_eq!(b.finish(t, Outcome::Confirmed, 0), Err(Error::Protocol));
    assert_eq!(
        b.finish(t, Outcome::Confirmed, t.deadline()),
        Err(Error::Timeout)
    );
    assert_eq!(
        b.object(sms).unwrap().state,
        State::Sms(SmsState::Uncertain)
    );
    assert_eq!(b.reconcile(earlier, Outcome::Confirmed), Err(Error::Stale));
    assert_eq!(b.reconcile(t, Outcome::Unknown), Err(Error::Timeout));
    assert_eq!(b.delete(t.owner(), sms), Err(Error::InProgress));
    let call = b.create_call(Explicit(One), TEST.into()).unwrap();
    assert_eq!(b.begin(call, Action::Start, 5), Err(Error::InProgress));
    b.reconcile(t, Outcome::Confirmed).unwrap();
    assert_eq!(b.object(sms).unwrap().state, State::Sms(SmsState::Sent));
    assert_eq!(b.begin(sms, Action::Send, 5), Err(Error::WrongState));
    confirm(&mut b, call, Action::Start);
}

#[test]
fn generation_withdraws_objects_and_stale_ack_cannot_touch_a_new_card() {
    let mut b = ready();
    let owner = b.line(Two).owner;
    let id = b.create_call(Explicit(Two), TEST.into()).unwrap();
    let sms = b
        .create_sms(Explicit(Two), TEST.into(), "text".into())
        .unwrap();
    let t = start(&mut b, id, Action::Start);
    b.drain().for_each(drop);
    b.update_line(line(Two, 15, LineState::Absent)).unwrap();
    let signals = b.drain().collect::<Vec<_>>();
    assert_eq!(signals.len(), 3);
    assert!(matches!(signals.last(), Some(Change::Line { .. })));
    assert_eq!(
        b.update_line(line(Two, 15, LineState::Home)),
        Err(Error::Stale)
    );
    b.update_line(line(Two, 16, LineState::Pin)).unwrap();
    assert_eq!(
        b.create_call(Explicit(Two), TEST.into()),
        Err(Error::WrongState)
    );
    b.update_line(line(Two, 16, LineState::Home)).unwrap();
    assert_eq!(b.begin(sms, Action::Send, 3), Err(Error::NotFound));
    assert_eq!(b.finish(t, Outcome::Confirmed, 4), Err(Error::Stale));
    assert_eq!(b.unresolved(), Some(t));
    assert_eq!(b.reconcile(t, Outcome::Confirmed), Err(Error::Stale));
    assert_eq!(b.unresolved(), None);
    let replacement = b.create_call(Explicit(Two), TEST.into()).unwrap();
    assert_ne!(replacement, id);
    assert_ne!(b.object(replacement).unwrap().owner, owner);
    assert_eq!(
        b.call_progress(owner, replacement, CallState::Ended),
        Err(Error::Stale)
    );
}

#[test]
fn independent_incoming_streams_and_shared_voice_rf() {
    let mut b = ready();
    let one = b.line(One).owner;
    let two = b.line(Two).owner;
    for owner in [one, two] {
        let sms = b
            .incoming(owner, 1, TEST.into(), Some("same".into()))
            .unwrap();
        assert_eq!(b.object(sms).unwrap().owner, owner);
        assert_eq!(b.begin(sms, Action::Send, 0), Err(Error::WrongState));
        assert_eq!(
            b.incoming(owner, 1, TEST.into(), Some("same".into())),
            Err(Error::Stale)
        );
    }
    let call = b.incoming(two, 1, TEST.into(), None).unwrap();
    assert_eq!(
        b.incoming(one, 1, TEST.into(), None),
        Err(Error::InProgress)
    );
    let outbound = b
        .create_sms(Explicit(One), TEST.into(), "queued".into())
        .unwrap();
    assert_eq!(b.begin(outbound, Action::Send, 1), Err(Error::InProgress));
    confirm(&mut b, call, Action::Answer);
    assert_eq!(
        b.object(call).unwrap().state,
        State::Call(CallState::Active, Reason::Accepted)
    );
    confirm(&mut b, call, Action::Hangup);
    confirm(&mut b, outbound, Action::Send);
}

#[test]
fn malformed_or_excessive_work_never_reaches_dispatch() {
    let mut b = ready();
    for n in ["", "+", "123xx45", "a", "+12+345", "123\0", "１２"] {
        assert_eq!(
            b.create_call(Explicit(One), n.into()),
            Err(Error::InvalidArgs)
        );
    }
    assert_eq!(
        b.create_sms(Explicit(One), TEST.into(), "x".repeat(MAX_TEXT_BYTES + 1)),
        Err(Error::InvalidArgs)
    );
    for _ in 0..MAX_OBJECTS - CALL_ROOM {
        b.create_sms(Explicit(One), TEST.into(), "x".into())
            .unwrap();
    }
    assert_eq!(
        b.create_sms(Explicit(One), TEST.into(), "x".into()),
        Err(Error::TooMany)
    );
    assert_eq!(b.unresolved(), None);
}

#[test]
fn withheld_and_alphanumeric_inbound_addresses_are_not_dial_strings() {
    let mut b = ready();
    let owner = b.line(One).owner;
    let id = b.incoming(owner, 1, String::new(), None).unwrap();
    assert_eq!(b.begin(id, Action::Start, 1), Err(Error::WrongState));
    let msg = b
        .incoming(owner, 1, "DEMO".into(), Some("hello".into()))
        .unwrap();
    assert_eq!(b.begin(msg, Action::Send, 1), Err(Error::WrongState));
}

#[test]
fn three_part_send_needs_ordered_matching_proof() {
    let mut b = ready();
    let options = a22x_telephony::backend::SmsOptions::new(Some(635040), true).unwrap();
    let id = b
        .create_sms_with(Explicit(Two), "+1 (2).3".into(), "a".repeat(307), options)
        .unwrap();
    assert_eq!(b.object(id).unwrap().number, "+123");
    let ticket = start(&mut b, id, Action::Send);
    for position in 1..=3 {
        assert_eq!(b.sms_progress(ticket), Some((position, 3)));
        assert_eq!(
            b.finish_sms_part(ticket, position, Outcome::Confirmed, 5),
            Err(Error::Stale)
        );
        let part = b.take_sms_part(ticket, 6).unwrap();
        assert_eq!((part.number, part.total), (position, 3));
        assert_eq!(part.bytes[0], 0x71);
        assert_eq!(part.bytes[8], 255);
        assert_eq!(&part.bytes[10..16], &[5, 0, 3, 1, 3, position]);
        assert!(matches!(b.take_sms_part(ticket, 7), Err(Error::InProgress)));
        assert_eq!(
            b.finish_sms_part(ticket, position + 1, Outcome::Confirmed, 8),
            Err(Error::Stale)
        );
        assert_eq!(
            b.finish_sms_part(ticket, position - 1, Outcome::Confirmed, 8),
            Err(Error::Stale)
        );
        assert_eq!(
            b.finish(ticket, Outcome::Confirmed, 9),
            Err(Error::Protocol)
        );
        assert_eq!(b.object(id).unwrap().state, State::Sms(SmsState::Sending));
        assert_eq!(
            b.finish_sms_part(ticket, position, Outcome::Confirmed, 10),
            Ok(position == 3)
        );
    }
    assert_eq!(b.object(id).unwrap().state, State::Sms(SmsState::Sent));
    assert_eq!(b.sms_progress(ticket), None);
    assert!(matches!(b.take_sms_part(ticket, 20), Err(Error::Stale)));
    assert_eq!(b.begin(id, Action::Send, 21), Err(Error::WrongState));
}

#[test]
fn partial_late_success_does_not_send_or_confirm_the_tail() {
    for completed in 0..3 {
        let mut b = ready();
        let id = b
            .create_sms(Explicit(One), TEST.into(), "a".repeat(307))
            .unwrap();
        let ticket = start(&mut b, id, Action::Send);
        for position in 1..=completed {
            b.take_sms_part(ticket, 2).unwrap();
            assert_eq!(
                b.finish_sms_part(ticket, position, Outcome::Confirmed, 5),
                Ok(false)
            );
        }
        let current = completed + 1;
        b.take_sms_part(ticket, 6).unwrap();
        assert_eq!(
            b.finish_sms_part(ticket, current, Outcome::Confirmed, ticket.deadline()),
            Err(Error::Timeout)
        );
        assert!(matches!(
            b.take_sms_part(ticket, ticket.deadline()),
            Err(Error::Stale)
        ));
        assert_eq!(b.object(id).unwrap().state, State::Sms(SmsState::Uncertain));
        assert_eq!(
            b.reconcile(ticket, Outcome::Confirmed),
            Err(Error::Protocol)
        );
        assert_eq!(
            b.reconcile_sms_part(ticket, current + 1, Outcome::Confirmed),
            Err(Error::Stale)
        );
        assert_eq!(
            b.reconcile_sms_part(ticket, current, Outcome::Confirmed),
            if current == 3 {
                Ok(())
            } else {
                Err(Error::Rejected)
            }
        );
        let final_state = if current == 3 {
            SmsState::Sent
        } else {
            SmsState::Failed
        };
        assert_eq!(b.object(id).unwrap().state, State::Sms(final_state));
        assert_eq!(b.unresolved(), None);
        assert_eq!(b.begin(id, Action::Send, 100), Err(Error::WrongState));
    }
}

#[test]
fn changed_card_discards_unsent_parts() {
    let mut b = ready();
    let id = b
        .create_sms(Explicit(Two), TEST.into(), "a".repeat(161))
        .unwrap();
    let ticket = start(&mut b, id, Action::Send);
    b.take_sms_part(ticket, 5).unwrap();
    b.update_line(line(Two, 15, LineState::Home)).unwrap();
    assert!(b.object(id).is_err());
    assert!(matches!(b.take_sms_part(ticket, 6), Err(Error::Stale)));
    assert_eq!(
        b.finish_sms_part(ticket, 1, Outcome::Confirmed, 7),
        Err(Error::Stale)
    );
    assert_eq!(
        b.reconcile_sms_part(ticket, 2, Outcome::Confirmed),
        Err(Error::Stale)
    );
    assert_eq!(b.unresolved(), Some(ticket));
    assert_eq!(
        b.reconcile_sms_part(ticket, 1, Outcome::Confirmed),
        Err(Error::Stale)
    );
    assert_eq!(b.unresolved(), None);
}

#[test]
fn draft_and_send_bounds_are_separate() {
    let mut b = ready();
    for invalid in ["", "++001", "000000000000000000000", "123a"] {
        assert_eq!(
            b.create_sms(Explicit(One), invalid.into(), "a".into()),
            Err(Error::InvalidArgs)
        );
    }
    assert_eq!(
        b.create_sms(Explicit(One), TEST.into(), String::new()),
        Err(Error::InvalidArgs)
    );
    let invalid = b
        .create_sms(Explicit(One), TEST.into(), "😀".repeat(255 * 33 + 1))
        .unwrap();
    assert_eq!(b.begin(invalid, Action::Send, 0), Err(Error::InvalidArgs));
    assert_eq!(b.unresolved(), None);
    assert_eq!(
        b.object(invalid).unwrap().state,
        State::Sms(SmsState::Draft)
    );
    let id = b
        .create_sms(Explicit(One), TEST.into(), "x".repeat(255 * 153))
        .unwrap();
    let t = start(&mut b, id, Action::Send);
    for n in 1..=255 {
        let part = b.take_sms_part(t, 5).unwrap();
        assert_eq!((part.number, part.total), (n, 255));
        assert_eq!(
            b.finish_sms_part(t, n, Outcome::Confirmed, 10),
            Ok(n == 255)
        );
    }
    assert_eq!(b.object(id).unwrap().state, State::Sms(SmsState::Sent));
}

#[test]
fn refused_or_busy_requires_network_evidence_on_an_outgoing_setup() {
    use CallState::*;
    assert_eq!(Reason::Declined as u32, 5);
    for slot in [One, Two] {
        for phase in [Draft, Dialing, Alerting, Active, Incoming] {
            let mut b = ready();
            let owner = b.line(slot).owner;
            let id = if phase == Incoming {
                b.incoming(owner, 1, TEST.into(), None).unwrap()
            } else {
                let id = b.create_call(Explicit(slot), TEST.into()).unwrap();
                if phase != Draft {
                    let ticket = start(&mut b, id, Action::Start);
                    assert_eq!(
                        b.call_observed(owner, id, Ended, Reason::Declined),
                        Err(Error::InProgress)
                    );
                    b.finish(ticket, Outcome::Confirmed, 2).unwrap();
                    if phase != Dialing {
                        b.call_progress(owner, id, phase).unwrap();
                    }
                }
                id
            };
            let before = b.object(id).unwrap().state;
            let result = b.call_observed(owner, id, Ended, Reason::Declined);
            if matches!(phase, Dialing | Alerting) {
                result.unwrap();
                assert_eq!(
                    b.object(id).unwrap().state,
                    State::Call(Ended, Reason::Declined)
                );
                assert_eq!(
                    b.call_observed(owner, id, Ended, Reason::Ended),
                    Err(Error::WrongState)
                );
            } else {
                assert_eq!(result, Err(Error::WrongState));
                assert_eq!(b.object(id).unwrap().state, before);
            }
        }
    }
}

#[test]
fn observed_roster_corrects_only_unestablished_phases() {
    use CallState::*;
    for (from, to, reason) in [
        (Dialing, Alerting, Reason::None),
        (Alerting, Dialing, Reason::None),
        (Dialing, Held, Reason::None),
        (Alerting, Held, Reason::None),
        (Incoming, Held, Reason::None),
        (Waiting, Held, Reason::None),
        (Incoming, Waiting, Reason::Incoming),
    ] {
        let mut b = ready();
        let owner = b.line(One).owner;
        let id = match from {
            Incoming | Waiting => {
                let id = b.incoming(owner, 1, "".into(), None).unwrap();
                if from == Waiting {
                    b.call_observed(owner, id, Waiting, Reason::Incoming)
                        .unwrap();
                }
                id
            }
            _ => {
                let id = b.create_call(Explicit(One), TEST.into()).unwrap();
                confirm(&mut b, id, Action::Start);
                if from == Alerting {
                    b.call_progress(owner, id, Alerting).unwrap();
                }
                id
            }
        };
        b.call_observed(owner, id, to, reason).unwrap();
        assert_eq!(b.object(id).unwrap().state, State::Call(to, reason));
        if to == Held {
            for target in [Dialing, Alerting, Incoming, Waiting] {
                assert_eq!(
                    b.call_observed(owner, id, target, Reason::None),
                    Err(Error::WrongState)
                );
            }
        }
        b.call_observed(owner, id, Ended, Reason::Ended).unwrap();
        assert_eq!(
            b.call_observed(owner, id, to, reason),
            Err(Error::WrongState)
        );
    }
}

#[test]
fn same_subscription_call_waiting_is_explicit_and_bounded() {
    let mut b = ready();
    let owner = b.line(Two).owner;
    let other = b.line(One).owner;
    assert_eq!(
        b.incoming_waiting(owner, 1, "".into()),
        Err(Error::InProgress)
    );
    let first = b.incoming(owner, 1, "".into(), None).unwrap();
    b.call_number(owner, first, TEST.into()).unwrap();
    let ticket = start(&mut b, first, Action::Answer);
    assert_eq!(
        b.observe_call(owner, first, 4, Reason::Accepted, None),
        Err(Error::InProgress)
    );
    b.finish(ticket, Outcome::Confirmed, 2).unwrap();
    assert_eq!(
        b.incoming_waiting(other, 2, TEST.into()),
        Err(Error::InProgress)
    );
    assert_eq!(b.incoming_waiting(owner, 1, TEST.into()), Err(Error::Stale));
    let second = b.incoming_waiting(owner, 2, "".into()).unwrap();
    assert_eq!(
        b.incoming_waiting(owner, 3, "".into()),
        Err(Error::InProgress)
    );
    assert_eq!(
        b.object(second).unwrap().state,
        State::Call(CallState::Waiting, Reason::Incoming)
    );
    assert_eq!(CallState::Waiting.mm(), 6);
    assert_eq!(CallState::Held.mm(), 5);
    assert_eq!(CallState::Waiting.ofono(), Some("waiting"));
    assert_eq!(CallState::Held.ofono(), Some("held"));
    assert_eq!(
        b.observe_call(other, first, 5, Reason::Accepted, None),
        Err(Error::Stale)
    );
    assert_eq!(
        b.observe_call(owner, first, 5, Reason::Accepted, Some("bad\n".into())),
        Err(Error::InvalidArgs)
    );
    assert_eq!(
        b.object(first).unwrap().state,
        State::Call(CallState::Active, Reason::Accepted)
    );
    b.observe_call(owner, first, 5, Reason::Accepted, None)
        .unwrap();
    b.observe_call(owner, second, 3, Reason::Incoming, Some(TEST.into()))
        .unwrap();
    assert_eq!(b.object(second).unwrap().number, TEST);
    b.observe_call(owner, second, 4, Reason::Accepted, None)
        .unwrap();
    b.observe_call(owner, second, 7, Reason::Failed, None)
        .unwrap();
    assert_eq!(
        b.observe_call(owner, second, 4, Reason::Accepted, None),
        Err(Error::WrongState)
    );
    b.observe_call(owner, first, 4, Reason::Accepted, None)
        .unwrap();
    b.update_line(line(Two, 15, LineState::Home)).unwrap();
    assert_eq!(
        b.call_number(owner, first, String::new()),
        Err(Error::Stale)
    );
    assert_eq!(
        b.observe_call(owner, first, 7, Reason::Ended, None),
        Err(Error::Stale)
    );
}

#[test]
fn delivery_status_is_recorded_only_on_a_sent_outgoing_message_of_its_owner() {
    let mut b = ready();
    let draft = b
        .create_sms(Explicit(One), TEST.into(), "text".into())
        .unwrap();
    let owner = b.object(draft).unwrap().owner;
    let other = b.line(Two).owner;
    assert_eq!(b.object(draft).unwrap().delivery_status, None);
    assert_eq!(b.set_sms_delivery(owner, draft, 0), Err(Error::WrongState));
    confirm(&mut b, draft, Action::Send);
    assert_eq!(b.set_sms_delivery(other, draft, 0), Err(Error::Stale));
    b.set_sms_delivery(owner, draft, 0x20).unwrap();
    b.set_sms_delivery(owner, draft, 0).unwrap();
    assert_eq!(b.object(draft).unwrap().delivery_status, Some(0));
    // The message state itself is untouched by a report.
    assert_eq!(b.object(draft).unwrap().state, State::Sms(SmsState::Sent));
}

#[test]
fn a_status_report_is_its_own_object_and_outlives_the_submitted_one() {
    let mut b = ready();
    let owner = b.line(One).owner;
    let report = b.publish_status_report(owner, TEST, 7, 0).unwrap();
    let object = b.object(report).unwrap();
    assert!(object.sms_report && object.sms_reference == Some(7));
    assert_eq!(object.state, State::Sms(SmsState::Received));
    let stale = Binding {
        generation: owner.generation + 1,
        ..owner
    };
    assert_eq!(
        b.publish_status_report(stale, TEST, 7, 0),
        Err(Error::Stale)
    );
    for reference in 0..20 {
        b.publish_status_report(owner, TEST, reference, 0).unwrap();
    }
    assert!(b.objects().filter(|o| o.sms_report).count() <= 16);
    assert!(b.object(report).is_err() && b.is_status_report(report));
}

/// A client that never deletes messages must not take the telephone away.
#[test]
fn undeleted_messages_leave_room_for_calls() {
    let mut b = ready();
    let owner = b.line(Slot::One).owner;
    let mut kept = 0;
    let full = loop {
        kept += 1;
        assert!(kept <= MAX_OBJECTS as u64 + 1, "no limit at all");
        let text = Some("text".to_owned());
        if let Err(error) = b.incoming(owner, kept, "+5550".into(), text) {
            break error;
        }
        b.drain().for_each(drop);
    };
    assert_eq!(full, Error::TooMany);
    let id = b.create_call(Explicit(One), "112".into()).expect("a dial");
    assert!(matches!(b.object(id).unwrap().state, State::Call(..)));
    b.drain().for_each(drop);
    b.refuse_draft(owner, id).unwrap();
    b.incoming(owner, 1, "+5551".into(), None).expect("a ring");
}
