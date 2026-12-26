//! Only the dispatcher can authorize delivery or declare it uncertain.
//! Exercise the real MT/dispatcher seam with synthetic in-memory receipts.
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "pair/cases.rs"]
mod cases;
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../ims-dispatch/tests/support/mod.rs"]
mod support;

use a22x_ims_dispatch::*;
use adapters::{sip, worker::wire::Control};
use client::{Event, EventKind, MediaFlow, Slot, Voice, SECOND};
use std::collections::VecDeque;
use support::Test;

fn pending(slot: Slot) -> (Test, Key, u64) {
    let mut t = Test::new(Binding {
        slot,
        generation: 7,
    });
    t.online();
    let invite = cases::packet("INVITE", "");
    assert!(matches!(
        t.take(Input::Packet {
            epoch: 1,
            text: &invite
        })
        .as_slice(),
        [Output::Observe {
            value: Feedback::Incoming { epoch: 1 },
            ..
        }]
    ));
    let mut pending: VecDeque<_> = t
        .worker(EventKind::Voice {
            dialog: 1,
            action: Voice::Incoming { multi: false },
        })
        .into();
    let mut responses = Vec::new();
    let mut sound = Vec::new();
    let mut answered = false;
    let mut active = false;
    for _ in 0..96 {
        let Some(next) = pending.pop_front() else {
            t.now = t.d.deadline_ns().expect("next MT action");
            pending.extend(t.take(Input::Tick));
            continue;
        };
        match next {
            Output::ControlReceipt { .. } => {}
            Output::Cp(i) => pending.extend(t.accept(i)),
            Output::Send {
                key,
                source: Source::Voice(1),
                deadline_ns,
                transmission:
                    Transmission::Packet {
                        epoch: 1,
                        answer: true,
                        text,
                    },
            } => {
                assert_eq!(deadline_ns, t.now + 5 * SECOND);
                assert_eq!(sip::header(&text, "CSeq"), "17 INVITE");
                responses.push(sip::status(&text));
                pending.extend(t.take(Input::Delivery {
                    key,
                    outcome: Outcome::Confirmed,
                }));
            }
            Output::Observe {
                value:
                    Feedback::Voice {
                        dialog: 1,
                        report: VoiceReport::Incoming(_),
                    },
                ..
            } => {
                assert!(!answered);
                assert_eq!(responses, [100, 180]);
                answered = true;
                pending.extend(t.worker(EventKind::Voice {
                    dialog: 1,
                    action: Voice::Control(Control::Answer),
                }));
            }
            Output::Observe {
                value:
                    Feedback::Voice {
                        dialog: 1,
                        report: VoiceReport::Active,
                    },
                ..
            } => {
                assert!(answered && !active);
                assert_eq!(responses, [100, 180, 200]);
                active = true;
                let ack = cases::packet("ACK", "").replace(
                    "To: <sip:local@example.invalid>",
                    "To: <sip:local@example.invalid>;tag=localtag",
                );
                assert!(t
                    .take(Input::Packet {
                        epoch: 1,
                        text: &ack
                    })
                    .is_empty());
                pending.extend(t.worker(EventKind::Voice {
                    dialog: 1,
                    action: Voice::Control(Control::Hangup),
                }));
            }
            Output::Send {
                key,
                source: Source::Voice(1),
                deadline_ns,
                transmission:
                    Transmission::Packet {
                        epoch: 1,
                        answer: false,
                        text,
                    },
            } => {
                assert!(active && pending.is_empty());
                assert_eq!(sound, [MediaFlow::Changing, MediaFlow::Running(Some(8000))]);
                assert!(text.starts_with("BYE sip:contact@example.invalid SIP/2.0\r\n"));
                assert_eq!(sip::header(&text, "CSeq"), "90 BYE");
                assert_eq!(key.binding, t.binding);
                assert_eq!(deadline_ns, t.now + 2 * SECOND);
                assert_eq!(t.d.deadline_ns(), Some(deadline_ns));
                t.now = deadline_ns - 1;
                assert!(t.take(Input::Tick).is_empty());
                assert_eq!(t.d.deadline_ns(), Some(deadline_ns));
                return (t, key, deadline_ns);
            }
            // One start of the channel, not before the user has answered.
            Output::Publish(Event {
                kind: EventKind::Media(flow),
                binding,
                serial: None,
            }) => {
                assert!(answered && binding == t.binding);
                sound.push(flow);
            }
            Output::Declined(f) => panic!("unexpected refusal {f:?}"),
            _ => panic!("unexpected MT setup effect"),
        }
    }
    panic!("missing BYE")
}

/// One ns before the expiry, or a refusal at or after it: the refusal
/// proves that the BYE was never written (a phone that slept, an owner
/// loop that was held), so it is known as well.
#[test]
fn known_bye_result_one_ns_before_expiry_releases_media_and_clears_the_call_once() {
    use cp::Command::{Activity, CallList, Channel, Media};
    for slot in Slot::ALL {
        for (outcome, late) in [
            (Outcome::Confirmed, None),
            (Outcome::Rejected, None),
            (Outcome::Rejected, Some(0)),
            (Outcome::Rejected, Some(1)),
        ] {
            let (mut t, key, due) = pending(slot);
            if let Some(after) = late {
                t.now = due + after;
            }
            let mut queue: VecDeque<_> = t.take(Input::Delivery { key, outcome }).into();
            let mut declined = Vec::new();
            let mut commands = Vec::new();
            let mut ended = 0;
            let mut released = 0;
            let mut receipts = 0;
            let mut sound = Vec::new();
            for _ in 0..24 {
                let Some(next) = queue.pop_front() else {
                    if released != 0 {
                        break;
                    }
                    t.now = t.d.deadline_ns().expect("expected cleanup");
                    queue.extend(t.take(Input::Tick));
                    continue;
                };
                match next {
                    Output::Declined(f) => declined.push(f),
                    Output::Observe {
                        value:
                            Feedback::Voice {
                                dialog: 1,
                                report: VoiceReport::Ended(reason),
                            },
                        ..
                    } => {
                        assert_eq!(reason, "local");
                        ended += 1;
                    }
                    Output::Cp(i) => {
                        assert_eq!(ended, 1);
                        commands.push(i.command);
                        queue.extend(t.accept(i));
                    }
                    Output::ControlReceipt { .. } => receipts += 1,
                    Output::SdpVersion {
                        binding, dialog: 1, ..
                    } if binding == t.binding => released += 1,
                    Output::Publish(Event {
                        kind: EventKind::Media(flow),
                        ..
                    }) => sound.push(flow),
                    _ => panic!("extra effect during MT cleanup"),
                }
            }
            assert!(queue.is_empty());
            assert_eq!((ended, receipts, released), (1, 2, 1));
            assert_eq!(commands, [Media, Channel, Activity, CallList]);
            assert_eq!(sound, [MediaFlow::Changing, MediaFlow::Stopped]);
            let rejection = Failure {
                key,
                source: Source::Voice(1),
                error: if late.is_some() {
                    Error::Timeout
                } else {
                    Error::Rejected
                },
                uncertain: false,
            };
            assert_eq!(
                declined,
                (outcome == Outcome::Rejected)
                    .then_some(rejection)
                    .as_slice()
            );
            assert_eq!(t.d.uncertain(), None);
            assert!(!t.d.stopped());
            assert!(matches!(
                t.d.step(
                    t.binding,
                    t.now,
                    0,
                    Input::Delivery { key, outcome },
                    &mut t.port
                ),
                Err(Error::Stale)
            ));
        }
    }
}

#[test]
fn unknown_or_missing_bye_receipt_fences_the_original_owner_at_exact_expiry() {
    for slot in Slot::ALL {
        for (elapsed, outcome) in [
            (2 * SECOND - 1, Some(Outcome::Unknown)),
            (2 * SECOND, None),
            (2 * SECOND, Some(Outcome::Confirmed)),
            (2 * SECOND + 1, Some(Outcome::Confirmed)),
        ] {
            let (mut t, key, due) = pending(slot);
            t.now = due - 2 * SECOND + elapsed;
            let input = outcome.map_or(Input::Tick, |outcome| Input::Delivery { key, outcome });
            let output = t.take(input);
            let [Output::Declined(failure)] = output.as_slice() else {
                panic!("no release or second transmission after an ambiguous BYE")
            };
            let error = if t.now >= due {
                Error::Timeout
            } else {
                Error::Aborted
            };
            assert_eq!(
                *failure,
                Failure {
                    key,
                    source: Source::Voice(1),
                    error,
                    uncertain: true
                }
            );
            assert!(t.d.stopped());
            assert_eq!(t.d.deadline_ns(), None);
            assert_eq!(t.d.uncertain_all().collect::<Vec<_>>(), [key]);
            assert!(matches!(
                t.d.step(t.binding, t.now, 0, Input::Tick, &mut t.port),
                Err(Error::WrongState)
            ));
        }
    }
}
