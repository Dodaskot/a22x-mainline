mod common;
use a22x_ims_adapters::{
    multi,
    worker::{registration::Loss, service::Voice, wire::Control},
};
use a22x_ims_mo_driver::{Binding, Driver, Error, Input, Outcome, Output};
use common::*;

fn hangup() -> Input<'static> {
    Input::Control {
        action: &Voice::Control(Control::Hangup),
        rejected: false,
    }
}

#[test]
fn normalization_and_invalid_owners_never_dispatch() {
    for number in [None, Some("112"), Some("+1\r\nNew-Header: X")] {
        let mut config = config(ONE, false);
        config.normalized = number.map(str::to_owned);
        let (driver, out) = Driver::new(ONE, DIALOG, 0, config).unwrap();
        assert_eq!(reports(&out), ["fallback not-a-full-number"]);
        assert!(driver.done());
        assert!(driver.pending().is_none());
    }
    for (owner, dialog) in [
        (
            Binding {
                generation: 0,
                ..ONE
            },
            DIALOG,
        ),
        (ONE, 0),
    ] {
        assert!(matches!(
            Driver::new(owner, dialog, 0, config(ONE, false)),
            Err(Error::InvalidArgs)
        ));
    }
}

#[test]
fn each_permission_is_bound_to_one_dialog_and_issued_once() {
    for binding in [ONE, TWO] {
        let mut owner = Owner::new(binding, false);
        assert_eq!(owner.driver.deadline_ns(), Some(READY));
        assert_eq!(owner.driver.call_id(), Some("ab@a22x"));
        assert_eq!(
            owner.driver.local_identity(),
            Some("sip:caller@example.invalid")
        );
        assert!(matches!(
            owner.driver.step(binding, DIALOG, 0, Input::Permit(true)),
            Err(Error::Stale)
        ));
        owner.prepare();
        owner.now += 60 * SECOND;
        assert!(owner.step(Input::Tick).is_empty());
        assert_eq!(owner.driver.deadline_ns(), None);
        let other = if binding == ONE { TWO } else { ONE };
        for (wrong, id) in [
            (other, DIALOG),
            (
                Binding {
                    generation: 9,
                    ..binding
                },
                DIALOG,
            ),
            (binding, 2),
        ] {
            assert!(matches!(
                owner.driver.step(wrong, id, u64::MAX, Input::Permit(true)),
                Err(Error::Stale)
            ));
        }
        let first = owner.step(Input::Permit(true));
        assert!(
            matches!(&first[..], [Output::Packet { serial: 3, answer: false, text }] if text.starts_with("INVITE "))
        );
        assert!(matches!(
            owner
                .driver
                .step(binding, DIALOG, owner.now, Input::Permit(true)),
            Err(Error::Stale)
        ));
        assert!(owner.step(Input::Tick).is_empty());
        assert!(owner.confirm().is_empty());
        assert_eq!(owner.driver.deadline_ns(), Some(owner.now + SECOND / 2));
        assert!(matches!(
            owner
                .driver
                .step(binding, DIALOG, owner.now - 1, Input::Tick),
            Err(Error::Stale)
        ));
    }
}

#[test]
fn denied_or_withdrawn_permit_has_no_invite() {
    for input in [Input::Permit(false), hangup()] {
        let mut owner = Owner::new(ONE, false);
        owner.prepare();
        let out = owner.step(input);
        assert_eq!(reports(&out), ["ended local"]);
        assert!(matches!(&out[..], [Output::Report(_), Output::Plan { .. }]));
        assert!(matches!(
            owner.driver.step(ONE, DIALOG, READY, Input::Permit(true)),
            Err(Error::Stale)
        ));
        owner.finish();
        assert!(owner.driver.done());
    }
}

#[test]
fn only_matched_completion_can_advance() {
    let mut owner = Owner::new(TWO, false);
    owner.prepare();
    owner.step(Input::Permit(true));
    for serial in [0, 1, 2, 4, u64::MAX] {
        assert!(matches!(
            owner.driver.step(
                TWO,
                DIALOG,
                u64::MAX,
                Input::Complete {
                    serial,
                    outcome: Outcome::Confirmed
                }
            ),
            Err(Error::Stale)
        ));
    }
    assert!(matches!(
        owner.driver.step(TWO, DIALOG, READY, Input::Packet(&ok())),
        Err(Error::InProgress)
    ));
    assert_eq!(owner.driver.pending(), Some(3));
    owner.confirm();
    let ack = owner.step(Input::Packet(&ok()));
    assert_eq!(owner.driver.pending(), Some(4));
    assert!(packet(&ack).starts_with("ACK "));
    assert!(matches!(
        owner.driver.step(
            TWO,
            DIALOG,
            READY,
            Input::Complete {
                serial: 3,
                outcome: Outcome::Unknown
            }
        ),
        Err(Error::Stale)
    ));
    assert!(matches!(
        &owner.confirm()[..],
        [Output::Plan { serial: 5, .. }]
    ));
}

#[test]
fn unknown_is_a_single_terminal_failure_at_every_stage() {
    for lost in 1..=10 {
        let mut owner = Owner::new(ONE, true);
        let mut out = owner.step(Input::Tick);
        while owner.driver.pending() != Some(lost) {
            assert!(!failure(&out));
            out = match owner.driver.pending() {
                Some(7) => owner.complete(Outcome::Rejected),
                Some(_) => owner.confirm(),
                None if owner.driver.awaiting_permit() => owner.step(Input::Permit(true)),
                None if owner.last_serial == 3 => owner.step(Input::Packet(&ok())),
                None if owner.last_serial == 7 => {
                    owner.step(Input::Packet(&request("BYE", 2, "", "")))
                }
                _ => panic!("unexpected stage"),
            };
        }
        let out = owner.complete(Outcome::Unknown);
        assert!(
            matches!(&out[..], [Output::Failed { serial, uncertain:true, .. }] if *serial==lost)
        );
        assert!(owner.driver.done());
        assert!(owner.driver.pending().is_none());
        assert!(owner.driver.deadline_ns().is_none());
        for event in [
            Input::Tick,
            Input::Permit(true),
            Input::Complete {
                serial: lost,
                outcome: Outcome::Confirmed,
            },
            hangup(),
        ] {
            assert!(matches!(
                owner.driver.step(ONE, DIALOG, READY, event),
                Err(Error::Stale)
            ));
        }
    }
}

#[test]
fn latched_hangup_cannot_publish_stale_progress_or_prepare() {
    for stage in 1..=2 {
        let mut owner = Owner::new(ONE, false);
        owner.step(Input::Tick);
        if stage == 2 {
            owner.confirm();
        }
        assert!(owner.step(hangup()).is_empty());
        let out = owner.confirm();
        assert_eq!(reports(&out), ["ended local"]);
        assert!(!owner.driver.awaiting_permit());
        owner.finish();
        assert!(owner.driver.done());
    }
    let mut owner = Owner::new(ONE, false);
    owner.invite();
    owner.step(Input::Packet(&response(180, "", "")));
    assert!(owner.step(hangup()).is_empty());
    let cancel = owner.confirm();
    assert!(packet(&cancel).starts_with("CANCEL "));
    assert_eq!(reports(&owner.confirm()), ["ended local"]);
    owner.finish();
    assert!(owner.driver.detached());
}

#[test]
fn detached_transaction_keeps_ack_and_one_bye_per_leg() {
    let mut owner = Owner::new(ONE, false);
    owner.invite();
    let out = owner.step(hangup());
    assert_eq!(reports(&out), ["ended local"]);
    owner.finish();
    assert!(owner.driver.detached());
    assert_eq!(owner.driver.deadline_ns(), Some(READY + 32 * SECOND));
    owner.now += SECOND;
    let cancel = owner.step(Input::Packet(&response(180, "", "")));
    assert!(packet(&cancel).starts_with("CANCEL "));
    owner.confirm();
    let ack = owner.step(Input::Packet(&ok()));
    let bye = owner.confirm();
    assert!(packet(&bye).starts_with("BYE "));
    owner.confirm();
    let repeated = owner.step(Input::Packet(&ok()));
    assert_eq!(packet(&repeated), packet(&ack));
    assert!(owner.confirm().is_empty());
    owner.now += 32 * SECOND;
    assert!(owner.step(Input::Tick).is_empty());
    assert!(owner.driver.done());
}

#[test]
fn teardown_after_worker_release_suppresses_duplicate_terminal_line() {
    for action in [Voice::SessionLost, Voice::Quit] {
        let mut owner = Owner::new(TWO, false);
        owner.active();
        let out = owner.step(Input::Control {
            action: &action,
            rejected: false,
        });
        assert!(reports(&out).is_empty());
        owner.finish();
        if matches!(action, Voice::Quit) {
            assert!(packet(&out).starts_with("BYE "));
            owner.now += 2 * SECOND;
            assert!(reports(&owner.step(Input::Tick)).is_empty());
            owner.finish();
        }
        assert!(owner.driver.done());
    }
}

#[test]
fn handoff_requires_an_explicit_result_and_handles_refusal() {
    for accepted in [false, true] {
        let mut owner = Owner::new(ONE, true);
        let active = owner.active();
        assert!(
            matches!(active.last(), Some(Output::Handoff{ serial:7, value }) if matches!(value.as_ref(),multi::Handoff::Outgoing { number, .. } if number == NUMBER))
        );
        let result = owner.complete(if accepted {
            Outcome::Confirmed
        } else {
            Outcome::Rejected
        });
        assert!(result.is_empty());
        assert_eq!(owner.driver.done(), accepted);
        if !accepted {
            let bye = owner.step(hangup());
            assert!(packet(&bye).starts_with("BYE "));
        }
    }
}

#[test]
fn compact_answer_is_expanded_only_above_the_handoff_body() {
    let body = format!("{SDP}i:literal\r\nm:literal\r\nCSeq :literal\r\n");
    let expected = response(200, &body, "X-Test : m:header\r\n").replace("CSeq:", "cSeQ:");
    let compact = expected
        .replace("Call-ID: ", "i \t: ")
        .replace("Via: ", "V: ")
        .replace("From: ", "F: ")
        .replace("To: ", "t: ")
        .replace("Contact: ", "m\t: ")
        .replace("cSeQ: ", "cSeQ \t: ");
    for binding in [ONE, TWO] {
        for outcome in [Outcome::Confirmed, Outcome::Rejected, Outcome::Unknown] {
            let mut owner = Owner::new(binding, true);
            owner.invite();
            let ack = owner.step(Input::Packet(&compact));
            assert!(packet(&ack).starts_with("ACK "));
            for _ in 0..2 {
                assert!(matches!(&owner.confirm()[..], [Output::Plan { .. }]));
            }
            let active = owner.confirm();
            assert_eq!(reports(&active), ["active"]);
            let Some(Output::Handoff { serial: 7, value }) = active.last() else {
                panic!("expected outgoing handoff");
            };
            let multi::Handoff::Outgoing {
                answer,
                peer_body,
                ack: saved,
                ..
            } = value.as_ref()
            else {
                panic!("unexpected incoming handoff");
            };
            assert_eq!(answer, &expected);
            assert_eq!(peer_body, &body);
            assert_eq!(saved, packet(&ack));
            let out = owner.complete(outcome);
            if outcome == Outcome::Unknown {
                assert!(matches!(
                    &out[..],
                    [Output::Failed {
                        serial: 7,
                        uncertain: true,
                        ..
                    }]
                ));
            } else {
                assert!(out.is_empty());
            }
            assert_eq!(owner.driver.done(), outcome != Outcome::Rejected);
            assert_eq!(owner.driver.pending(), None);
            if outcome == Outcome::Rejected {
                let bye = request("BYE", 2, "", "");
                let reply = owner.step(Input::Packet(&bye));
                assert!(packet(&reply).starts_with("SIP/2.0 200 "));
                assert_eq!(reports(&owner.confirm()), ["ended remote"]);
                owner.finish();
            } else {
                assert!(owner
                    .driver
                    .step(binding, DIALOG, READY, Input::Packet(&compact))
                    .is_err());
            }
        }
    }
}

#[test]
fn matched_registration_loss_and_wrong_dialog_requests() {
    let mut owner = Owner::new(TWO, false);
    owner.active();
    let other = request("INVITE", 4, "", "").replace("ab@a22x", "other@a22x");
    assert!(
        matches!(&owner.step(Input::Packet(&other))[..], [Output::Idle(text)] if *text == other)
    );
    let foreign = request("BYE", 5, "", "").replace("tag=ef", "tag=alien");
    let reply = owner.step(Input::Packet(&foreign));
    assert!(packet(&reply).starts_with("SIP/2.0 481 "));
    owner.confirm();
    let control = Voice::BindingRemoved(Loss::Rejected);
    assert!(owner
        .step(Input::Control {
            action: &control,
            rejected: false
        })
        .is_empty());
    let out = owner.step(Input::Control {
        action: &control,
        rejected: true,
    });
    assert!(packet(&out).starts_with("BYE "));
    owner.confirm();
    owner.now += 2 * SECOND;
    assert_eq!(
        reports(&owner.step(Input::Tick)),
        ["ended failed:registration-rejected"]
    );
}

#[test]
fn repeated_offer_uses_same_sdp_origin_and_next_offer_advances_once() {
    let mut owner = Owner::new(ONE, false);
    owner.active();
    let offer = request("UPDATE", 3, SDP, "");
    let first = owner.step(Input::Packet(&offer));
    assert!(packet(&first).contains("o=- 7 2 IN IP6"));
    owner.confirm();
    let repeat = owner.step(Input::Packet(&offer));
    assert_eq!(packet(&first), packet(&repeat));
    owner.confirm();
    let next = owner.step(Input::Packet(&request("UPDATE", 4, SDP, "")));
    assert!(packet(&next).contains("o=- 7 3 IN IP6"));
}

#[test]
fn malformed_or_unrelated_response_cannot_start_media() {
    let mut owner = Owner::new(ONE, false);
    owner.invite();
    let first = owner.driver.deadline_ns();
    for invalid in [
        ok().replace("Call-ID: ab@a22x", "Call-ID: ab@a22x\r\ni: ab@a22x"),
        ok().replace("tag=ef", "tag=ef;tag=x"),
        ok().replace("CSeq: 1 INVITE", "CSeq: 0 INVITE"),
        ok().replace("Content-Length: ", "Content-Length: 1"),
        ok().replace("a=sendrecv", "a=send\0ecv"),
    ] {
        assert!(matches!(
            owner
                .driver
                .step(ONE, DIALOG, READY, Input::Packet(&invalid)),
            Err(Error::Protocol)
        ));
        assert_eq!(owner.driver.pending(), None);
    }
    for unrelated in [
        ok().replace("ab@a22x", "old@a22x"),
        ok().replace("tag=cd", "tag=other"),
        ok().replace("branch=z9hG4bK123", "branch=z9hG4bKanother"),
        ok().replace("1 INVITE", "2 INVITE"),
    ] {
        assert!(owner.step(Input::Packet(&unrelated)).is_empty());
    }
    assert_eq!(owner.driver.deadline_ns(), first);
    let compact = ok()
        .replace("Call-ID: ", "i: ")
        .replace("Via: ", "v: ")
        .replace("From: ", "f: ")
        .replace("To: ", "t: ")
        .replace("Contact: ", "m: ");
    assert!(packet(&owner.step(Input::Packet(&compact))).starts_with("ACK "));
}

#[test]
fn malformed_final_keeps_the_pending_invite_until_a_valid_result_or_deadline() {
    for binding in [ONE, TWO] {
        for invalid in [
            ok().replace(";tag=ef", ""),
            response(486, "", "").replace(";tag=ef", ";tag=ef;tag=x"),
        ] {
            for refusal in [true, false] {
                let mut owner = Owner::new(binding, false);
                owner.invite();
                // Every emitted request has a matching confirmed receipt.
                for _ in 0..3 {
                    owner.now = owner.driver.deadline_ns().unwrap();
                    let out = owner.step(Input::Tick);
                    assert!(packet(&out).starts_with("INVITE "));
                    assert!(owner.confirm().is_empty());
                }
                let due = owner.driver.deadline_ns().unwrap();
                let serial = owner.last_serial;
                let result = owner
                    .driver
                    .step(binding, DIALOG, owner.now, Input::Packet(&invalid));
                assert!(matches!(result, Err(Error::Protocol)));
                assert_eq!(owner.driver.pending(), None);
                assert_eq!(owner.driver.deadline_ns(), Some(due));
                assert!(!owner.driver.done());
                let (out, expected) = if refusal {
                    let reply = owner.step(Input::Packet(&response(486, "", "")));
                    assert!(packet(&reply).starts_with("ACK "));
                    assert!(reports(&reply).is_empty());
                    (owner.confirm(), "ended busy")
                } else {
                    owner.now = READY + 121 * SECOND;
                    let end = owner.step(Input::Tick);
                    assert_eq!(owner.last_serial, serial + 1);
                    (end, "ended failed:no-answer-from-network")
                };
                assert_eq!(reports(&out), [expected]);
                assert!(matches!(
                    out.as_slice(),
                    [Output::Report(_), Output::Plan { .. }]
                ));
                owner.finish();
                assert_eq!(owner.last_serial, serial + 2 + u64::from(refusal));
                assert!(owner.driver.done());
                assert_eq!(owner.driver.deadline_ns(), None);
            }
        }
    }
}

#[test]
fn known_refusal_before_and_after_first_invite() {
    for stage in 1..=3 {
        let mut owner = Owner::new(TWO, false);
        owner.step(Input::Tick);
        if stage >= 2 {
            owner.confirm();
        }
        if stage >= 3 {
            owner.confirm();
            owner.step(Input::Permit(true));
        }
        if stage == 2 {
            refused(&owner.complete(Outcome::Rejected));
            // The call activity is taken back, then the modem is asked again.
            assert!(matches!(owner.confirm().as_slice(), [Output::Plan { .. }]));
        }
        refused(&owner.complete(Outcome::Rejected));
        // Take back the call activity and the call list, then say it.
        assert!(matches!(owner.confirm().as_slice(), [Output::Plan { .. }]));
        let said = reports(&owner.confirm());
        if stage < 3 {
            // No INVITE existed. The registration is not at fault.
            assert_eq!(said, ["fallback not-registered"]);
        } else {
            // It never left the phone, so that says nothing either.
            assert_eq!(said, ["ended failed:not-sent"]);
        }
        assert!(owner.driver.done());
    }
}

fn refused(out: &[Output]) {
    assert!(matches!(
        out,
        [
            Output::Failed {
                error: Error::Rejected,
                uncertain: false,
                ..
            },
            Output::Plan { .. }
        ]
    ));
}

#[test]
fn a_second_answer_of_the_modem_lets_the_same_call_go_on() {
    for binding in [ONE, TWO] {
        let mut owner = Owner::new(binding, false);
        owner.step(Input::Tick);
        owner.confirm();
        refused(&owner.complete(Outcome::Rejected));
        // Also when taking the activity back is refused.
        refused(&owner.complete(Outcome::Rejected));
        assert!(matches!(owner.confirm().as_slice(), [Output::Inviting]));
        let out = owner.step(Input::Permit(true));
        assert!(packet(&out).starts_with("INVITE "));
    }
}

#[test]
fn a_hangup_during_a_refused_preparation_ends_the_call_here() {
    for binding in [ONE, TWO] {
        for again in [false, true] {
            let mut owner = Owner::new(binding, false);
            owner.step(Input::Tick);
            owner.confirm();
            if again {
                owner.complete(Outcome::Rejected);
                owner.confirm();
            }
            owner.step(hangup());
            let mut said = reports(&owner.complete(Outcome::Rejected));
            while !owner.driver.done() {
                said.extend(reports(&owner.confirm()));
            }
            assert_eq!(said, ["ended local"]);
        }
    }
}

#[test]
fn media_refusal_releases_the_established_dialog_before_reporting() {
    let mut owner = Owner::new(ONE, false);
    owner.invite();
    owner.step(Input::Packet(&ok()));
    owner.confirm();
    let bye = owner.complete(Outcome::Rejected);
    assert!(packet(&bye).starts_with("BYE "));
    assert!(reports(&bye).is_empty());
    let terminal = owner.confirm();
    assert_eq!(reports(&terminal), ["ended failed:MediaRefused"]);
    owner.finish();
    assert!(owner.driver.done());
}

fn before_media_cleanup(owner: &mut Owner, mut out: Vec<Output>) -> Vec<Output> {
    use a22x_ims_adapters::cp;
    for expected in [cp::Command::Activity, cp::Command::CallList] {
        assert_eq!(out.len(), 1);
        let Output::Plan { serial, plan } = out.pop().unwrap() else {
            panic!("expected local cleanup");
        };
        let first = cp::State::new(owner.binding)
            .prepare(owner.binding, serial, owner.now, plan)
            .unwrap();
        assert_eq!(first.command, expected);
        assert_eq!(first.data, [0]);
        out = owner.confirm();
    }
    assert!(owner.driver.done());
    out
}

#[test]
fn stop_during_initial_ack_releases_once_without_starting_or_stopping_media() {
    for binding in [ONE, TWO] {
        for action in [
            Voice::Control(Control::Hangup),
            Voice::BindingRemoved(Loss::Rejected),
            Voice::Quit,
            Voice::SessionLost,
        ] {
            let mut owner = Owner::new(binding, true);
            owner.invite();
            let ack = owner.step(Input::Packet(&ok()));
            assert!(packet(&ack).starts_with("ACK "));
            assert!(owner
                .step(Input::Control {
                    action: &action,
                    rejected: matches!(action, Voice::BindingRemoved(_)),
                })
                .is_empty());
            let mut out = owner.confirm();
            if !matches!(action, Voice::SessionLost) {
                assert_eq!(out.len(), 1);
                assert!(packet(&out).contains("CSeq: 2 BYE\r\n"));
                assert_eq!(owner.driver.pending_release_deadline_ns(), None);
                out = owner.confirm();
            }
            let reason = match action {
                Voice::Control(_) => Some("ended local"),
                Voice::BindingRemoved(_) => Some("ended failed:registration-rejected"),
                _ => None,
            };
            if let Some(reason) = reason {
                assert_eq!(reports(&out), [reason]);
                assert!(matches!(out.remove(0), Output::Report(_)));
            }
            assert!(before_media_cleanup(&mut owner, out).is_empty());
        }
    }
}

#[test]
fn stopping_cannot_convert_an_unconfirmed_initial_ack_into_a_bye() {
    for binding in [ONE, TWO] {
        for outcome in [Outcome::Rejected, Outcome::Unknown] {
            let mut owner = Owner::new(binding, false);
            owner.invite();
            assert!(packet(&owner.step(Input::Packet(&ok()))).starts_with("ACK "));
            let serial = owner.driver.pending().unwrap();
            assert!(owner.step(hangup()).is_empty());
            let mut out = owner.complete(outcome);
            if outcome == Outcome::Unknown {
                assert!(matches!(out.as_slice(), [Output::Failed {
                    serial: issued,
                    error: Error::Aborted,
                    uncertain: true,
                }] if *issued == serial));
                assert!(owner.driver.done());
                continue;
            }
            assert!(matches!(out.remove(0), Output::Failed {
                serial: issued,
                error: Error::Rejected,
                uncertain: false,
            } if issued == serial));
            let terminal = before_media_cleanup(&mut owner, out);
            assert_eq!(reports(&terminal), ["ended failed:RuntimeError"]);
        }
    }
}

#[test]
fn stop_after_media_submission_still_owns_media_teardown() {
    for binding in [ONE, TWO] {
        let mut owner = Owner::new(binding, false);
        owner.invite();
        owner.step(Input::Packet(&ok()));
        assert!(matches!(owner.confirm().as_slice(), [Output::Plan { .. }]));
        assert!(owner.step(hangup()).is_empty());
        assert!(packet(&owner.confirm()).starts_with("BYE "));
        let until = owner.now + 2 * SECOND;
        assert_eq!(owner.driver.pending_release_deadline_ns(), Some(until));
        assert!(owner.confirm().is_empty());
        owner.now = until;
        let mut out = owner.step(Input::Tick);
        assert_eq!(reports(&out), ["ended local"]);
        let Output::Plan { serial, plan } = out.pop().unwrap() else {
            panic!("expected media cleanup");
        };
        assert_eq!(
            plan_event(binding, serial, plan).as_deref(),
            Some("media stop")
        );
        owner.finish();
        assert!(owner.driver.done());
    }
}

#[test]
fn cancellation_during_setup_wins_over_registration_rejection_in_either_order() {
    let rejected = Voice::BindingRemoved(Loss::Rejected);
    for hang_first in [false, true] {
        let mut owner = Owner::new(ONE, false);
        owner.step(Input::Tick);
        owner.confirm();
        let event = || Input::Control {
            action: &rejected,
            rejected: true,
        };
        let controls = if hang_first {
            [hangup(), event()]
        } else {
            [event(), hangup()]
        };
        for control in controls {
            assert!(owner.step(control).is_empty());
        }
        let terminal = owner.confirm();
        assert_eq!(reports(&terminal), ["ended local"]);
        assert!(!owner.driver.awaiting_permit());
        owner.finish();
        assert!(owner.driver.done());
    }
}

fn stop_pair(owner: &mut Owner, first_hangup: bool, matching_identity: bool) {
    let removed = Voice::BindingRemoved(Loss::Rejected);
    let rejection = Input::Control {
        action: &removed,
        rejected: matching_identity,
    };
    let controls = if first_hangup {
        [hangup(), rejection]
    } else {
        [rejection, hangup()]
    };
    let pending = owner.driver.pending().unwrap();
    for action in controls {
        assert!(owner.step(action).is_empty());
        assert_eq!(owner.driver.pending(), Some(pending));
    }
}

fn finish_after_stop(owner: &mut Owner, terminal: &[Output], reason: &str) {
    assert!(matches!(terminal, [Output::Report(_), Output::Plan { .. }]));
    assert_eq!(reports(terminal), [reason]);
    assert!(matches!(owner.confirm().as_slice(), [Output::Plan { .. }]));
    assert!(owner.confirm().is_empty());
    assert!(owner.driver.done());
    assert_eq!(owner.driver.deadline_ns(), None);
}

#[test]
fn rejected_identity_during_invite_receipt_cannot_become_local_detach() {
    for binding in [ONE, TWO] {
        for first_hangup in [false, true] {
            let mut owner = Owner::new(binding, false);
            owner.prepare();
            let invite = owner.step(Input::Permit(true));
            assert!(packet(&invite).starts_with("INVITE "));
            stop_pair(&mut owner, first_hangup, true);
            owner.now += SECOND;
            assert!(owner.confirm().is_empty());
            assert!(!owner.driver.detached());
            assert_eq!(owner.driver.deadline_ns(), Some(READY + 32 * SECOND));
            owner.now = READY + 32 * SECOND - 1;
            assert!(owner.step(Input::Tick).is_empty());
            owner.now += 1;
            let terminal = owner.step(Input::Tick);
            finish_after_stop(&mut owner, &terminal, "ended failed:registration-rejected");
        }
    }
}

#[test]
fn rejected_identity_during_ringing_list_cancels_once_without_publishing_ringing() {
    for binding in [ONE, TWO] {
        for first_hangup in [false, true] {
            let mut owner = Owner::new(binding, false);
            owner.invite();
            let ringing = owner.step(Input::Packet(&response(180, "", "")));
            assert!(matches!(ringing.as_slice(), [Output::Plan { .. }]));
            stop_pair(&mut owner, first_hangup, true);
            owner.now += SECOND;
            let cancel = owner.confirm();
            assert_eq!(cancel.len(), 1);
            assert!(packet(&cancel).starts_with("CANCEL "));
            assert!(owner.confirm().is_empty());
            assert!(!owner.driver.detached());
            assert_eq!(owner.driver.deadline_ns(), Some(owner.now + 32 * SECOND));
            let ack = owner.step(Input::Packet(&response(487, "", "")));
            assert_eq!(ack.len(), 1);
            assert!(packet(&ack).starts_with("ACK "));
            let terminal = owner.confirm();
            finish_after_stop(&mut owner, &terminal, "ended failed:registration-rejected");
        }
    }
}

#[test]
fn reliable_ringing_keeps_one_prack_before_the_latched_cancel() {
    let removed = Voice::BindingRemoved(Loss::Rejected);
    let local = Voice::Control(Control::Hangup);
    let ring = response(180, "", "RSeq: 11\r\n");
    for binding in [ONE, TWO] {
        for action in [&removed, &local, &Voice::Quit] {
            let mut owner = Owner::new(binding, false);
            owner.invite();
            let list = owner.step(Input::Packet(&ring));
            assert!(matches!(list.as_slice(), [Output::Plan { .. }]));
            let serial = owner.last_serial;
            assert!(owner
                .step(Input::Control {
                    action,
                    rejected: matches!(action, Voice::BindingRemoved(_)),
                })
                .is_empty());
            owner.now += SECOND;
            let prack = owner.confirm();
            assert_eq!(prack.len(), 1);
            assert!(packet(&prack).starts_with("PRACK "));
            assert!(packet(&prack).contains("RAck: 11 1 INVITE\r\n"));
            assert!(packet(&prack).contains("CSeq: 2 PRACK\r\n"));
            assert!(matches!(
                owner.driver.step(
                    binding,
                    DIALOG,
                    owner.now,
                    Input::Complete {
                        serial,
                        outcome: Outcome::Confirmed,
                    }
                ),
                Err(Error::Stale)
            ));
            assert_eq!(owner.driver.deadline_ns(), None);
            owner.now += SECOND;
            let cancel = owner.confirm();
            assert_eq!(cancel.len(), 1);
            assert!(packet(&cancel).starts_with("CANCEL "));
            assert!(packet(&cancel).contains("CSeq: 1 CANCEL\r\n"));
            let end = owner.confirm();
            if matches!(action, Voice::Control(_)) {
                assert_eq!(reports(&end), ["ended local"]);
                owner.finish();
                assert!(owner.driver.detached());
            } else {
                assert!(end.is_empty());
            }
            assert!(owner.step(Input::Packet(&ring)).is_empty());
            let wait = if matches!(action, Voice::Quit) { 6 } else { 32 };
            owner.now += wait * SECOND;
            assert_eq!(owner.driver.deadline_ns(), Some(owner.now));
            let timeout = owner.step(Input::Tick);
            if matches!(action, Voice::BindingRemoved(_)) {
                assert_eq!(reports(&timeout), ["ended failed:registration-rejected"]);
            } else {
                assert!(reports(&timeout).is_empty());
            }
            owner.finish();
            assert!(owner.driver.done());
        }
    }
}

#[test]
fn quitting_during_reliable_ringing_keeps_the_rejected_dialog_window() {
    let removed = Voice::BindingRemoved(Loss::Rejected);
    let stop = |owner: &mut Owner, action: &Voice| {
        assert!(owner
            .step(Input::Control {
                action,
                rejected: matches!(action, Voice::BindingRemoved(_)),
            })
            .is_empty());
    };
    for binding in [ONE, TWO] {
        for (first, second) in [(&removed, &Voice::Quit), (&Voice::Quit, &removed)] {
            for during_list in [true, false] {
                let mut owner = Owner::new(binding, false);
                owner.invite();
                owner.step(Input::Packet(&response(180, "", "RSeq: 11\r\n")));
                stop(&mut owner, first);
                if during_list {
                    stop(&mut owner, second);
                }
                assert!(packet(&owner.confirm()).starts_with("PRACK "));
                if !during_list {
                    stop(&mut owner, second);
                }
                owner.now += SECOND;
                assert!(packet(&owner.confirm()).starts_with("CANCEL "));
                assert!(owner.confirm().is_empty());
                let deadline = owner.now + 32 * SECOND;
                assert_eq!(owner.driver.deadline_ns(), Some(deadline));
                owner.now += 6 * SECOND;
                assert!(owner.step(Input::Tick).is_empty());
                owner.now = deadline;
                assert!(matches!(
                    owner.step(Input::Tick).as_slice(),
                    [Output::Plan { .. }]
                ));
                owner.finish();
                assert!(owner.driver.done());
            }
        }
    }
}

#[test]
fn reliable_ringing_cannot_cancel_on_refusal_unknown_or_session_loss() {
    for binding in [ONE, TWO] {
        for on_prack in [false, true] {
            for outcome in [Outcome::Rejected, Outcome::Unknown, Outcome::Confirmed] {
                let mut owner = Owner::new(binding, false);
                owner.invite();
                owner.step(Input::Packet(&response(180, "", "RSeq: 11\r\n")));
                stop_pair(&mut owner, true, true);
                if on_prack {
                    assert!(packet(&owner.confirm()).starts_with("PRACK "));
                }
                if outcome == Outcome::Confirmed {
                    assert!(owner
                        .step(Input::Control {
                            action: &Voice::SessionLost,
                            rejected: false,
                        })
                        .is_empty());
                }
                let serial = owner.last_serial;
                let mut out = owner.complete(outcome);
                if outcome == Outcome::Unknown {
                    assert!(matches!(out.as_slice(), [Output::Failed {
                        serial: s, uncertain: true, ..
                    }] if *s == serial));
                } else {
                    assert_eq!(failure(&out), outcome == Outcome::Rejected);
                    assert!(reports(&out).is_empty());
                    for _ in 0..2 {
                        assert!(matches!(out.last(), Some(Output::Plan { .. })));
                        assert!(!out.iter().any(|e| matches!(e, Output::Packet { .. })));
                        out = owner.confirm();
                    }
                    if outcome == Outcome::Rejected {
                        assert_eq!(reports(&out), ["ended failed:RuntimeError"]);
                    } else {
                        assert!(out.is_empty());
                    }
                }
                assert!(owner.driver.done());
                assert_eq!(owner.driver.pending(), None);
                assert_eq!(owner.driver.deadline_ns(), None);
            }
        }
    }
}

#[test]
fn rejected_identity_during_refresh_controls_the_release_reason_in_either_order() {
    for binding in [ONE, TWO] {
        for first_hangup in [false, true] {
            for matched in [false, true] {
                let mut owner = Owner::new(binding, false);
                owner.active();
                owner.now = owner.driver.deadline_ns().unwrap();
                let refresh = owner.step(Input::Tick);
                assert!(packet(&refresh).contains("CSeq: 2 UPDATE\r\n"));
                stop_pair(&mut owner, first_hangup, matched);
                let bye = owner.confirm();
                assert_eq!(bye.len(), 1);
                assert!(packet(&bye).contains("CSeq: 3 BYE\r\n"));
                assert!(owner.confirm().is_empty());
                owner.now += 2 * SECOND;
                let terminal = owner.step(Input::Tick);
                let reason = if matched {
                    "ended failed:registration-rejected"
                } else {
                    "ended local"
                };
                finish_after_stop(&mut owner, &terminal, reason);
            }
        }
    }
}

#[test]
fn repeated_stop_cannot_hide_a_known_bye_refusal_or_restart_its_deadline() {
    for binding in [ONE, TWO] {
        for rejected in [false, true] {
            for refused in [false, true] {
                let mut owner = Owner::new(binding, false);
                owner.active();
                let revoked = Voice::BindingRemoved(Loss::Rejected);
                let release = if rejected {
                    Input::Control {
                        action: &revoked,
                        rejected: true,
                    }
                } else {
                    hangup()
                };
                let bye = owner.step(release);
                assert!(packet(&bye).starts_with("BYE "));
                let serial = owner.driver.pending().unwrap();
                let until = owner.now + 2 * SECOND;
                owner.now += SECOND;
                assert!(owner.step(hangup()).is_empty());
                assert_eq!(owner.driver.pending_release_deadline_ns(), Some(until));
                let terminal = if refused {
                    let mut out = owner.complete(Outcome::Rejected);
                    assert!(matches!(out.remove(0), Output::Failed {
                        serial: issued,
                        error: Error::Rejected,
                        uncertain: false
                    } if issued == serial));
                    out
                } else {
                    assert!(owner.confirm().is_empty());
                    assert_eq!(owner.driver.deadline_ns(), Some(until));
                    owner.now = until;
                    owner.step(Input::Tick)
                };
                let reason = if rejected {
                    "ended failed:registration-rejected"
                } else {
                    "ended local"
                };
                finish_after_stop(&mut owner, &terminal, reason);
                assert_eq!(owner.last_serial, serial + 2);
            }
        }
    }
}

#[test]
fn wrong_generation_profile_is_rejected_by_the_plan_owner_before_permit() {
    use a22x_ims_adapters::cp;
    let earlier = Binding {
        generation: ONE.generation - 1,
        ..ONE
    };
    let (mut driver, _) = Driver::new(ONE, DIALOG, 0, config(earlier, false)).unwrap();
    let mut execute = cp::State::new(ONE);
    let list = driver.step(ONE, DIALOG, READY, Input::Tick).unwrap();
    assert!(matches!(&list[..], [Output::Plan { serial: 1, .. }]));
    let plan = driver
        .step(
            ONE,
            DIALOG,
            READY,
            Input::Complete {
                serial: 1,
                outcome: Outcome::Confirmed,
            },
        )
        .unwrap()
        .pop()
        .unwrap();
    let Output::Plan { serial, plan } = plan else {
        panic!("expected preparation plan")
    };
    assert!(matches!(
        execute.prepare(ONE, serial, READY, plan),
        Err(cp::Error::Stale)
    ));
    let out = driver
        .step(
            ONE,
            DIALOG,
            READY,
            Input::Complete {
                serial,
                outcome: Outcome::Rejected,
            },
        )
        .unwrap();
    // A definitive local failure cannot be turned into registration loss.
    assert!(matches!(
        out.as_slice(),
        [
            Output::Failed {
                error: Error::Rejected,
                uncertain: false,
                ..
            },
            Output::Plan { .. }
        ]
    ));
    assert!(!driver.awaiting_permit());
    // The second attempt is just as foreign to the plan owner.
    for outcome in [
        Outcome::Confirmed,
        Outcome::Rejected,
        Outcome::Confirmed,
        Outcome::Confirmed,
    ] {
        assert!(!driver.done() && !driver.awaiting_permit());
        let serial = driver.pending().unwrap();
        let out = driver
            .step(ONE, DIALOG, READY, Input::Complete { serial, outcome })
            .unwrap();
        if driver.pending().is_none() {
            assert_eq!(reports(&out), ["fallback not-registered"]);
        } else {
            assert!(reports(&out).is_empty());
        }
    }
    assert!(driver.done());
}

#[test]
fn synthetic_driver_batch() {
    let started = std::time::Instant::now();
    for _ in 0..1000 {
        let mut owner = Owner::new(ONE, false);
        owner.active();
        let reply = owner.step(Input::Packet(&request("BYE", 2, "", "")));
        assert!(packet(&reply).starts_with("SIP/2.0 200 "));
        assert_eq!(reports(&owner.confirm()), ["ended remote"]);
        owner.finish();
        assert!(owner.driver.done());
    }
    eprintln!(
        "synthetic_calls=1000 elapsed_us={} inline_driver_bytes={}",
        started.elapsed().as_micros(),
        std::mem::size_of::<Driver>()
    );
}

#[test]
fn shared_answer_version_advances_without_changing_the_offer() {
    for version in [0, 1] {
        assert!(matches!(
            Driver::new_with_sdp_version(ONE, DIALOG, 0, config(ONE, false), version),
            Err(Error::InvalidArgs)
        ));
    }

    for (binding, version) in [(ONE, 9), (TWO, 29)] {
        let (driver, initial) =
            Driver::new_with_sdp_version(binding, DIALOG, 0, config(binding, false), version)
                .unwrap();
        assert!(initial.is_empty());
        let mut owner = Owner {
            driver,
            binding,
            now: READY,
            last_serial: 0,
        };
        owner.prepare();
        let initial_offer = owner.step(Input::Permit(true));
        assert!(packet(&initial_offer).contains("o=- 7 1 IN IP6"));
        owner.confirm();

        let update = request("UPDATE", 3, SDP, "");
        for _ in 0..2 {
            let answer = owner.step(Input::Packet(&update));
            assert!(packet(&answer).contains(&format!("o=- 7 {version} IN IP6")));
            owner.confirm();
            assert_eq!(owner.driver.next_sdp_version(), version + 1);
        }
        owner.step(Input::Packet(&ok()));
        while owner.driver.pending().is_some() {
            owner.confirm();
        }
        let reinvite = request("INVITE", 4, SDP, "");
        let answer = owner.step(Input::Packet(&reinvite));
        assert!(packet(&answer).contains(&format!("o=- 7 {} IN IP6", version + 1)));
        owner.confirm();
        owner.step(Input::Packet(&request("BYE", 5, "", "")));
        assert_eq!(reports(&owner.confirm()), ["ended remote"]);
        owner.finish();
        assert!(owner.driver.done());
        assert_eq!(owner.driver.next_sdp_version(), version + 2);
    }
}

#[test]
fn refused_foreign_reply_keeps_the_established_dialog() {
    for binding in [ONE, TWO] {
        let mut owner = Owner::new(binding, false);
        owner.active();
        for other in [
            request("BYE", 5, "", "").replace("tag=ef", "tag=other"),
            request("BYE", 6, "", "").replace("ab@a22x", "other@a22x"),
            request("UPDATE", 7, &SDP.replace("AMR/", "other/"), "").replace("tag=ef", "tag=other"),
            request("INVITE", 8, SDP, "").replace("tag=cd", "tag=other"),
        ] {
            let reply = owner.step(Input::Packet(&other));
            assert!(packet(&reply).starts_with("SIP/2.0 481 "));
            let serial = owner.driver.pending().unwrap();
            let refused = owner.complete(Outcome::Rejected);
            assert!(matches!(
                &refused[..],
                [Output::Failed { serial: failed, error: Error::Rejected, uncertain: false }]
                    if *failed == serial
            ));
            assert!(!owner.driver.done());
            assert!(owner.driver.pending().is_none());
        }
        let reply = owner.step(Input::Packet(&request("BYE", 7, "", "")));
        assert!(packet(&reply).starts_with("SIP/2.0 200 "));
        assert_eq!(reports(&owner.confirm()), ["ended remote"]);
        owner.finish();
        assert!(owner.driver.done());
    }
}

#[test]
fn absent_remote_tag_can_only_decline_an_active_bye() {
    let bye = request("BYE", 0, "", "");
    let absent = bye.replace(";tag=ef", "").replace("From:", "f:");
    assert!(matches!(
        a22x_ims_adapters::packet::request(&absent, &mut Vec::new(), None),
        Err(Error::Protocol)
    ));
    assert!(matches!(
        a22x_ims_adapters::packet::active_bye(&bye.replace("BYE", "UPDATE"), &mut Vec::new()),
        Err(Error::Protocol)
    ));
    for binding in [ONE, TWO] {
        let mut inviting = Owner::new(binding, false);
        inviting.invite();
        assert!(matches!(
            inviting
                .driver
                .step(binding, DIALOG, READY, Input::Packet(&absent)),
            Err(Error::Protocol)
        ));
        for outcome in [Outcome::Confirmed, Outcome::Rejected, Outcome::Unknown] {
            let mut owner = Owner::new(binding, false);
            owner.active();
            let deadline = owner.driver.deadline_ns();
            for bad in [
                absent.replace("BYE", "UPDATE"),
                absent.replace("BYE", "INVITE"),
                absent.replace("f: <sip:peer@example.invalid>\r\n", ""),
                absent.replace("f:", "f: <sip:peer@example.invalid>\r\nFrom:"),
                absent.replace("0 BYE", "0 ACK"),
                absent.replace("Via:", "X-Via:"),
                bye.replace("tag=ef", "tag="),
                bye.replace("tag=ef", "tag=ef;tag=ef"),
            ] {
                assert!(matches!(
                    owner
                        .driver
                        .step(binding, DIALOG, READY, Input::Packet(&bad)),
                    Err(Error::Protocol)
                ));
                assert_eq!(owner.driver.pending(), None);
            }
            let out = owner.step(Input::Packet(&absent));
            let reply = packet(&out);
            assert!(reply.starts_with("SIP/2.0 481 "));
            assert!(reply.contains("\r\nFrom: <sip:peer@example.invalid>\r\n"));
            assert!(reply.contains("\r\nCSeq: 0 BYE\r\n"));
            assert!(reports(&out).is_empty());
            assert!(matches!(
                owner
                    .driver
                    .step(binding, DIALOG, READY, Input::Packet(&bye)),
                Err(Error::InProgress)
            ));
            let out = owner.complete(outcome);
            assert_eq!(owner.driver.pending(), None);
            assert!(reports(&out).is_empty());
            if outcome == Outcome::Unknown {
                assert!(matches!(
                    &out[..],
                    [Output::Failed {
                        uncertain: true,
                        ..
                    }]
                ));
                assert!(owner.driver.done());
                assert!(matches!(
                    owner
                        .driver
                        .step(binding, DIALOG, READY, Input::Packet(&bye)),
                    Err(Error::Stale)
                ));
                continue;
            }
            if outcome == Outcome::Rejected {
                assert!(matches!(
                    &out[..],
                    [Output::Failed {
                        uncertain: false,
                        ..
                    }]
                ));
            } else {
                assert!(out.is_empty());
            }
            assert!(!owner.driver.done());
            assert_eq!(owner.driver.deadline_ns(), deadline);
            let out = owner.step(Input::Packet(&bye));
            assert!(packet(&out).starts_with("SIP/2.0 200 "));
            assert_eq!(reports(&owner.confirm()), ["ended remote"]);
            owner.finish();
            assert!(owner.driver.done());
        }
    }
}

#[test]
fn unknown_reply_to_foreign_bye_still_fences_the_dialog() {
    for binding in [ONE, TWO] {
        let mut owner = Owner::new(binding, false);
        owner.active();
        let other = request("BYE", 5, "", "").replace("tag=ef", "tag=other");
        let reply = owner.step(Input::Packet(&other));
        assert!(packet(&reply).starts_with("SIP/2.0 481 "));
        assert!(matches!(
            owner.complete(Outcome::Unknown).as_slice(),
            [Output::Failed {
                error: Error::Aborted,
                uncertain: true,
                ..
            }]
        ));
        assert!(owner.driver.done());
        assert!(owner.driver.pending().is_none());
        assert!(matches!(
            owner.driver.step(binding, DIALOG, READY, Input::Tick),
            Err(Error::Stale)
        ));
    }
}

#[test]
fn response_already_in_reader_precedes_local_release_without_extra_cancel() {
    for binding in [ONE, TWO] {
        for prior in [false, true] {
            for code in [100, 180, 183, 200, 486] {
                let mut owner = Owner::new(binding, false);
                owner.invite();
                if prior {
                    owner.step(Input::Packet(&response(180, "", "")));
                    owner.confirm();
                }
                let first = if code == 200 {
                    ok()
                } else {
                    response(code, "", "")
                };
                let out = owner.step(Input::HangupWithResponse(&first));
                assert!(owner.driver.detached());
                assert!(reports(&out).is_empty());
                let method = if code < 200 { "CANCEL " } else { "ACK " };
                assert!(packet(&out).starts_with(method));
                if code == 200 {
                    assert!(packet(&owner.confirm()).starts_with("BYE "));
                }
                assert_eq!(reports(&owner.confirm()), ["ended local"]);
                owner.finish();
                if code == 200 {
                    assert_eq!(packet(&owner.step(Input::Packet(&first))), packet(&out));
                    assert!(owner.confirm().is_empty());
                }
            }
        }
    }
}

#[test]
fn unknown_during_racing_release_or_error_cleanup_is_terminal() {
    for binding in [ONE, TWO] {
        for stage in 0..4 {
            let mut owner = Owner::new(binding, false);
            if stage < 2 {
                owner.invite();
                owner.step(Input::HangupWithResponse(&ok()));
            } else {
                owner.step(Input::Tick);
                owner.complete(Outcome::Rejected);
            }
            if stage % 2 == 1 {
                owner.confirm();
            }
            assert!(matches!(
                owner.complete(Outcome::Unknown).as_slice(),
                [Output::Failed {
                    error: Error::Aborted,
                    uncertain: true,
                    ..
                }]
            ));
            assert!(owner.driver.done());
            assert!(owner.driver.pending().is_none());
            assert!(owner.driver.deadline_ns().is_none());
            assert!(matches!(
                owner.driver.step(binding, DIALOG, READY, Input::Tick),
                Err(Error::Stale)
            ));
        }
    }
}

#[test]
fn bye_deadline_is_visible_before_receipt_but_ticks_cannot_overtake_it() {
    for binding in [ONE, TWO] {
        let mut owner = Owner::new(binding, false);
        owner.active();
        let out = owner.step(hangup());
        assert!(packet(&out).starts_with("BYE "));
        assert_eq!(
            owner.driver.pending_release_deadline_ns(),
            Some(READY + 2 * SECOND)
        );
        assert_eq!(owner.driver.deadline_ns(), None);
        owner.now += 2 * SECOND;
        assert!(owner.step(Input::Tick).is_empty());
        assert_eq!(reports(&owner.complete(Outcome::Rejected)), ["ended local"]);
        assert_eq!(owner.driver.pending_release_deadline_ns(), None);
        owner.finish();
    }
}

#[test]
fn invalid_local_offer_and_invalid_answer_are_distinct_from_cp_media_refusal() {
    for binding in [ONE, TWO] {
        let invalid = SDP.replace("AMR/", "other/");
        for method in ["INVITE", "UPDATE", "answer"] {
            let mut owner = Owner::new(binding, false);
            if method != "answer" {
                // The answered call goes on without the refused update.
                owner.active();
                let no = owner.step(Input::Packet(&request(method, 3, &invalid, "")));
                assert!(packet(&no).starts_with("SIP/2.0 488 "));
                assert!(owner.confirm().is_empty() && !owner.driver.done());
                assert_eq!(owner.driver.next_sdp_version(), 2);
                let ok = owner.step(Input::Packet(&request(method, 4, SDP, "")));
                assert!(packet(&ok).starts_with("SIP/2.0 200 "));
                continue;
            }
            let stop = {
                owner.invite();
                let ack = owner.step(Input::Packet(&response(200, &invalid, "")));
                assert!(packet(&ack).starts_with("ACK "));
                assert!(packet(&owner.confirm()).starts_with("BYE "));
                owner.confirm()
            };
            assert!(matches!(stop.as_slice(), [Output::Plan { .. }]));
            assert!(matches!(owner.confirm().as_slice(), [Output::Plan { .. }]));
            assert_eq!(reports(&owner.confirm()), ["ended failed:ValueError"]);
            assert!(owner.driver.done());
            assert_eq!(owner.driver.next_sdp_version(), 2);
        }
    }
}

#[test]
fn epoch_close_consumes_only_the_issued_receipt_then_local_cleanup() {
    for binding in [ONE, TWO] {
        for outcome in [Outcome::Confirmed, Outcome::Rejected, Outcome::Unknown] {
            let mut owner = Owner::new(binding, false);
            owner.invite();
            assert_eq!(
                owner.driver.retire_detached(binding, DIALOG),
                Err(Error::Stale)
            );
            let ack = owner.step(Input::HangupWithResponse(&ok()));
            assert!(packet(&ack).starts_with("ACK "));
            let issued = owner.driver.pending().unwrap();
            let wrong = Binding {
                generation: binding.generation + 1,
                ..binding
            };
            assert_eq!(
                owner.driver.retire_detached(wrong, DIALOG),
                Err(Error::Stale)
            );
            assert_eq!(
                owner.driver.retire_detached(binding, DIALOG + 1),
                Err(Error::Stale)
            );
            owner.driver.retire_detached(binding, DIALOG).unwrap();
            assert_eq!(owner.driver.pending(), Some(issued));
            assert_eq!(owner.driver.call_id(), None);
            assert!(matches!(
                owner
                    .driver
                    .step(binding, DIALOG, owner.now, Input::Packet(&ok())),
                Err(Error::Stale)
            ));
            let result = owner.complete(outcome);
            if outcome == Outcome::Unknown {
                assert!(
                    matches!(result.as_slice(),[Output::Failed{serial,uncertain:true,..}] if *serial==issued)
                );
            } else {
                assert!(matches!(result.last(), Some(Output::Plan { .. })));
                assert!(result.iter().all(|effect| matches!(
                    effect,
                    Output::Plan { .. }
                        | Output::Failed {
                            uncertain: false,
                            ..
                        }
                )));
                assert!(matches!(owner.confirm().as_slice(), [Output::Plan { .. }]));
                assert!(owner.confirm().is_empty());
            }
            assert!(owner.driver.done());
            assert_eq!(owner.driver.pending(), None);
            assert_eq!(owner.driver.deadline_ns(), None);
            assert!(matches!(
                owner.driver.step(
                    binding,
                    DIALOG,
                    owner.now,
                    Input::Complete {
                        serial: issued,
                        outcome
                    }
                ),
                Err(Error::Stale)
            ));
        }
    }
}

#[test]
fn rejected_registration_acknowledges_reliable_progress_before_cancelling() {
    for binding in [ONE, TWO] {
        let mut owner = Owner::new(binding, false);
        owner.invite();
        let revoked = Voice::BindingRemoved(Loss::Rejected);
        assert!(owner
            .step(Input::Control {
                action: &revoked,
                rejected: true
            })
            .is_empty());
        let reply = response(183, SDP, "RSeq: 11\r\n");
        let out = owner.step(Input::Packet(&reply));
        assert!(reports(&out).is_empty());
        assert!(packet(&out).starts_with("PRACK "));
        assert!(packet(&out).contains("RAck: 11 1 INVITE\r\n"));
        assert!(packet(&out).contains("CSeq: 2 PRACK\r\n"));
        let cancel = owner.confirm();
        assert!(packet(&cancel).starts_with("CANCEL "));
        assert!(owner.confirm().is_empty());
        assert!(owner.step(Input::Packet(&reply)).is_empty());
        let next = owner.step(Input::Packet(&response(183, SDP, "RSeq: 12\r\n")));
        assert!(packet(&next).contains("CSeq: 3 PRACK\r\n"));
        assert!(owner.confirm().is_empty());
        let ack = owner.step(Input::Packet(&ok()));
        assert!(packet(&ack).starts_with("ACK "));
        let bye = owner.confirm();
        assert!(packet(&bye).contains("CSeq: 4 BYE\r\n"));
        let end = owner.confirm();
        assert_eq!(reports(&end), ["ended failed:registration-rejected"]);
        owner.finish();
        assert!(owner.driver.done());
    }
}

#[test]
fn unknown_late_prack_never_drains_queued_cancel() {
    for binding in [ONE, TWO] {
        let mut owner = Owner::new(binding, false);
        owner.invite();
        owner.step(Input::Control {
            action: &Voice::BindingRemoved(Loss::Rejected),
            rejected: true,
        });
        let out = owner.step(Input::Packet(&response(183, SDP, "RSeq: 11\r\n")));
        assert!(packet(&out).starts_with("PRACK "));
        let serial = owner.driver.pending().unwrap();
        let failed = owner.complete(Outcome::Unknown);
        assert!(
            matches!(failed.as_slice(), [Output::Failed { serial: s, error:Error::Aborted,uncertain:true }] if *s==serial)
        );
        assert!(owner.driver.done());
        assert_eq!(owner.driver.deadline_ns(), None);
        for event in [
            Input::Tick,
            Input::Complete {
                serial,
                outcome: Outcome::Confirmed,
            },
            Input::Packet(&ok()),
        ] {
            assert!(matches!(
                owner.driver.step(binding, DIALOG, owner.now, event),
                Err(Error::Stale)
            ));
        }
    }
}

#[test]
fn refresh_starts_after_the_active_list_receipt() {
    for binding in [ONE, TWO] {
        for multi in [false, true] {
            let mut owner = Owner::new(binding, multi);
            owner.invite();
            let ack = owner.step(Input::Packet(&ok()));
            assert!(packet(&ack).starts_with("ACK "));
            for _ in 0..2 {
                assert!(matches!(owner.confirm().as_slice(), [Output::Plan { .. }]));
            }
            owner.now += 50_000_000;
            let active = owner.confirm();
            assert_eq!(reports(&active), ["active"]);
            if multi {
                assert!(owner.complete(Outcome::Rejected).is_empty());
            }
            let edge = owner.now + 45 * SECOND;
            assert_eq!(owner.driver.deadline_ns(), Some(edge + 1));
            owner.now = edge;
            assert!(owner.step(Input::Tick).is_empty());
            owner.now += 1;
            let update = owner.step(Input::Tick);
            assert!(packet(&update).contains("CSeq: 2 UPDATE\r\n"));
            assert!(owner.confirm().is_empty());
            assert_eq!(
                owner.driver.deadline_ns(),
                Some(owner.now + 45 * SECOND + 1)
            );
        }
    }
}

#[test]
fn concurrent_controls_cannot_discard_the_cancel_behind_a_late_prack() {
    let removed = Voice::BindingRemoved(Loss::Rejected);
    let cancel = Voice::Control(Control::Hangup);
    for action in [&removed, &cancel, &Voice::Quit] {
        for outcome in [Outcome::Confirmed, Outcome::Rejected, Outcome::Unknown] {
            for binding in [ONE, TWO] {
                let mut owner = Owner::new(binding, false);
                owner.invite();
                owner.step(Input::Control {
                    action: &removed,
                    rejected: true,
                });
                let late = owner.step(Input::Packet(&response(183, SDP, "RSeq: 11\r\n")));
                assert!(packet(&late).starts_with("PRACK "));
                let pending = owner.driver.pending().unwrap();
                assert!(owner
                    .step(Input::Control {
                        action,
                        rejected: matches!(action, Voice::BindingRemoved(_))
                    })
                    .is_empty());
                assert_eq!(owner.driver.pending(), Some(pending));
                owner.now += SECOND;
                let output = owner.complete(outcome);
                match outcome {
                    Outcome::Confirmed => {
                        assert_eq!(output.len(), 1);
                        assert!(packet(&output).starts_with("CANCEL "));
                        assert!(owner.confirm().is_empty());
                        assert_eq!(owner.driver.deadline_ns(), Some(owner.now + 32 * SECOND));
                        let end = owner.step(Input::Packet(&response(487, "", "")));
                        assert!(packet(&end).starts_with("ACK "));
                        let cleanup = owner.confirm();
                        if matches!(action, Voice::Quit) {
                            assert!(reports(&cleanup).is_empty());
                        } else {
                            assert_eq!(reports(&cleanup), ["ended failed:registration-rejected"]);
                        }
                        owner.finish();
                    }
                    Outcome::Rejected => {
                        assert!(failure(&output));
                        assert!(!output.iter().any(|o| matches!(o, Output::Packet { .. })));
                        let mut final_lines = reports(&output);
                        while owner.driver.pending().is_some() {
                            let out = owner.confirm();
                            assert!(!out.iter().any(|o| matches!(o, Output::Packet { .. })));
                            final_lines.extend(reports(&out));
                        }
                        if matches!(action, Voice::Quit) {
                            assert!(final_lines.is_empty());
                        } else {
                            assert_eq!(final_lines, ["ended failed:RuntimeError"]);
                        }
                    }
                    Outcome::Unknown => {
                        assert!(matches!(
                            output.as_slice(),
                            [Output::Failed {
                                uncertain: true,
                                ..
                            }]
                        ));
                    }
                }
                assert!(owner.driver.done());
            }
        }
    }
}

#[test]
fn session_loss_while_prack_is_pending_cannot_issue_cancel() {
    for binding in [ONE, TWO] {
        let mut owner = Owner::new(binding, false);
        owner.invite();
        owner.step(Input::Control {
            action: &Voice::BindingRemoved(Loss::Rejected),
            rejected: true,
        });
        let late = owner.step(Input::Packet(&response(183, SDP, "RSeq: 11\r\n")));
        assert!(packet(&late).starts_with("PRACK "));
        for action in [&Voice::SessionLost, &Voice::Control(Control::Hangup)] {
            assert!(owner
                .step(Input::Control {
                    action,
                    rejected: false
                })
                .is_empty());
        }
        let out = owner.confirm();
        assert!(reports(&out).is_empty());
        assert!(!out.iter().any(|o| matches!(o, Output::Packet { .. })));
        owner.finish();
        assert!(owner.driver.done());
    }
}

#[test]
fn early_offers_from_a_wrong_local_tag_never_consume_the_shared_sdp_version() {
    for binding in [ONE, TWO] {
        let mut owner = Owner::new(binding, true);
        owner.invite();
        let initial = owner.driver.next_sdp_version();
        for body in [SDP, &SDP.replace("AMR/", "BAD/")] {
            let other = request("UPDATE", 2, body, "").replace("tag=cd", "tag=outside");
            let reply = owner.step(Input::Packet(&other));
            assert!(packet(&reply).starts_with("SIP/2.0 481 "));
            assert!(owner.confirm().is_empty());
            assert_eq!(owner.driver.next_sdp_version(), initial);
        }
        let mut local = String::new();
        for (index, tag) in ["aa", "bb"].into_iter().enumerate() {
            let update = request("UPDATE", 3, SDP, "").replace("tag=ef", &format!("tag={tag}"));
            let reply = owner.step(Input::Packet(&update));
            let (response, body) = packet(&reply).split_once("\r\n\r\n").unwrap();
            assert!(response.starts_with("SIP/2.0 200 "));
            assert!(body.contains(&format!("o=- 7 {} IN IP6", initial + index as u64)));
            if tag == "aa" {
                local = body.to_owned();
            }
            assert!(owner.confirm().is_empty());
        }
        let final_packet = response(200, "", "").replace("tag=ef", "tag=aa");
        let ack = owner.step(Input::Packet(&final_packet));
        assert!(packet(&ack).starts_with("ACK "));
        for _ in 0..2 {
            assert!(matches!(owner.confirm().as_slice(), [Output::Plan { .. }]));
        }
        let active = owner.confirm();
        assert_eq!(reports(&active), ["active"]);
        assert!(
            matches!(active.last(),Some(Output::Handoff{value,..}) if matches!(
            value.as_ref(),multi::Handoff::Outgoing{local_sdp,peer_body,..} if local_sdp==&local && peer_body==SDP))
        );
        assert!(owner.confirm().is_empty());
        assert!(owner.driver.done());
        assert_eq!(owner.driver.next_sdp_version(), initial + 2);
    }
}

/// The peer of an outgoing call holds, returns and refreshes. Each request
/// gets one final response and none of them touches the modem.
#[test]
fn every_update_of_an_answered_call_gets_a_final_response_and_keeps_it() {
    for binding in [ONE, TWO] {
        for multi in [false, true] {
            let mut owner = Owner::new(binding, multi);
            owner.active();
            if multi {
                // The group did not take the call; the single owner stays.
                assert!(owner.complete(Outcome::Rejected).is_empty());
            }
            let (mut version, mut holds) = (0, false);
            let mut seq = 10;
            for method in ["INVITE", "UPDATE"] {
                for (ours, theirs, code) in [
                    ("a=sendonly\r\n", "a=recvonly\r\n", 200),
                    ("a=sendrecv\r\n", "a=sendrecv\r\n", 200),
                    ("a=inactive\r\n", "a=inactive\r\n", 200),
                    (
                        "m=video 9 RTP/AVP 34\r\na=inactive\r\n",
                        "m=video 0 RTP/AVP 34\r\n",
                        200,
                    ),
                    ("", "a=sendrecv\r\n", 200),
                    ("codec", "", 488),
                    ("address", "", 488),
                ] {
                    seq += 1;
                    let offer = match ours {
                        "codec" => SDP.replace("AMR/", "other/"),
                        "address" => SDP.replace("c=IN IP6", "c=IN IP7"),
                        line => format!("{SDP}{line}"),
                    };
                    let text = request(method, seq, &offer, "");
                    let out = owner.step(Input::Packet(&text));
                    let reply = packet(&out);
                    if code == 200 {
                        holds = theirs.contains("recvonly") || theirs.contains("inactive");
                    }
                    assert_eq!(owner.driver.peer_holds(), holds);
                    assert!(out.len() == 1 && reply.contains(&format!("CSeq: {seq} {method}")));
                    assert!(reply.starts_with(&format!("SIP/2.0 {code} ")), "{reply}");
                    assert!(reply.contains(theirs), "{reply}");
                    if code == 200 {
                        let origin = reply.lines().find(|l| l.starts_with("o=")).unwrap();
                        let next: u64 = origin.split(' ').nth(2).unwrap().parse().unwrap();
                        assert!(next > version);
                        version = next;
                    }
                    // Even a refused send leaves the conversation alone.
                    let done = owner.complete(if seq % 2 == 0 {
                        Outcome::Rejected
                    } else {
                        Outcome::Confirmed
                    });
                    assert!(!done.iter().any(|o| matches!(
                        o,
                        Output::Plan { .. } | Output::Report(_) | Output::Packet { .. }
                    )));
                }
            }
            // Without an offer: ours goes out and stays open until the ACK.
            let out = owner.step(Input::Packet(&request("INVITE", 40, "", "")));
            assert!(packet(&out).starts_with("SIP/2.0 200 ") && packet(&out).contains("m=audio "));
            owner.confirm();
            let out = owner.step(Input::Packet(&request("INVITE", 41, SDP, "")));
            assert!(packet(&out).starts_with("SIP/2.0 491 "));
            owner.confirm();
            assert!(owner
                .step(Input::Packet(&request("ACK", 40, SDP, "")))
                .is_empty());
            owner.step(Input::Packet(&request("BYE", 42, "", "")));
            assert_eq!(reports(&owner.confirm()), ["ended remote"]);
        }
    }
}
