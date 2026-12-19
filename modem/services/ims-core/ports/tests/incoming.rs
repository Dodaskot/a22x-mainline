//! Exercise the real adapter chain with the dispatcher's in-memory fixture.
#![forbid(unsafe_code)]
#[path = "../../../ims-dispatch/tests/support/mod.rs"]
mod support;
use a22x_ims_dispatch::*;
use adapters::sip;
use client::{Action, EventKind, Kind, Slot, Voice, SECOND};
use std::collections::VecDeque;
use support::*;

fn packet(method: &str) -> String {
    let (content, sdp) = if method == "INVITE" {
        ("c: application/sdp\r\n",
         "v=0\r\no=- 100 1 IN IP6 2001:db8::8\r\ns=-\r\nc=IN IP6 2001:db8::8\r\nt=0 0\r\nm=audio 2304 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\na=sendrecv\r\n")
    } else {
        ("", "")
    };
    format!(
        "{method} sip:test@ims.invalid SIP/2.0\r\nv: SIP/2.0/UDP peer.invalid;branch=z9hG4bK1\r\n\
        Via: SIP/2.0/UDP next.invalid;branch=z9hG4bK2\r\nf: <sip:456@example.invalid>;tag=peer\r\n\
        t: <sip:test@ims.invalid>\r\nm: <sip:contact@example.invalid>\r\ni: mt@ims.invalid\r\n\
        CSeq: 37 {method}\r\n{content}l: {}\r\n\r\n{sdp}",
        sdp.len()
    )
}

fn subscribe(t: &mut Test) {
    let v = t.action(Action::Subscribe { epoch: 1 });
    assert!(matches!(
        v.as_slice(),
        [Output::InlineReceipt {
            source: Source::Subscription,
            outcome: Outcome::Confirmed,
            ..
        }]
    ));
    assert_eq!(t.port.inline.len(), 1);
    assert!(t.port.inline[0].3.starts_with("SUBSCRIBE "));
}

fn delivered(t: &mut Test, outputs: Vec<Output>) {
    let [Output::Send {
        key,
        transmission: Transmission::Registration { attempt: 1, .. },
        ..
    }] = outputs.as_slice()
    else {
        panic!("one new leg")
    };
    assert!(t
        .take(Input::Delivery {
            key: *key,
            outcome: Outcome::Confirmed
        })
        .is_empty());
}

fn refresh(t: &mut Test, rollover: bool) -> Ticket {
    let ticket = t.ticket(3, Kind::Refresh);
    let begin = t.action(Action::Exchange {
        ticket,
        session: session(),
        requested: 7200,
        deadline_ns: t.now + 60 * SECOND,
    });
    let [Output::Prepare { key, .. }] = begin.as_slice() else {
        panic!("refresh preparation")
    };
    let offer = t.take(Input::Begin {
        key: *key,
        paths: &[2],
        metadata: &metadata(3, 7200),
    });
    delivered(t, offer);
    if rollover {
        let v = t.take(response(
            ticket,
            2,
            &register("SIP/2.0 401 Challenge", 3, ""),
        ));
        let [Output::Protected { key, .. }] = v.as_slice() else {
            panic!("handoff")
        };
        let next = t.take(Input::Protected {
            key: *key,
            path: 3,
            metadata: &metadata(4, 7200),
        });
        delivered(t, next);
        assert!(t.take(response(ticket, 3, &packet("INVITE"))).is_empty());
    }
    ticket
}

fn verify_early_cancel(t: &mut Test) {
    let mut pending: VecDeque<_> = t
        .worker(EventKind::Voice {
            dialog: 1,
            action: Voice::Incoming { multi: false },
        })
        .into();
    let mut codes = Vec::new();
    let mut cleared = false;
    for _ in 0..96 {
        let Some(output) = pending.pop_front() else {
            t.now = t.d.deadline_ns().expect("next bounded action");
            pending.extend(t.take(Input::Tick));
            continue;
        };
        match output {
            Output::ControlReceipt { .. } => {}
            Output::Cp(intent) => pending.extend(t.accept(intent)),
            Output::Send {
                key,
                transmission:
                    Transmission::Packet {
                        text, answer: true, ..
                    },
                ..
            } => {
                let (call, seq, via) = sip::transaction_key(&text);
                assert_eq!(call, "mt@ims.invalid");
                assert!(via.ends_with("branch=z9hG4bK1"));
                codes.push((sip::status(&text), seq.to_owned()));
                pending.extend(t.take(Input::Delivery {
                    key,
                    outcome: Outcome::Confirmed,
                }));
            }
            Output::Observe {
                value: Feedback::Unannounced { dialog: 1 },
                ..
            } => cleared = true,
            Output::SdpVersion { .. } => {
                assert!(cleared);
                assert_eq!(
                    codes,
                    [
                        (100, "37 INVITE".into()),
                        (200, "37 CANCEL".into()),
                        (487, "37 INVITE".into())
                    ]
                );
                return;
            }
            _ => panic!("only early cancellation and release are expected"),
        }
    }
    panic!("incoming release stalled");
}

#[test]
fn subscribed_while_refreshing_delivers_one_incoming_and_retains_early_cancel() {
    for slot in [Slot::One, Slot::Two] {
        for rollover in [false, true] {
            let mut t = Test::new(Binding {
                slot,
                generation: 7,
            });
            t.online();
            subscribe(&mut t);
            let ticket = refresh(&mut t, rollover);
            let v = t.take(response(ticket, 2, &packet("INVITE")));
            assert!(matches!(
                v.as_slice(),
                [Output::Observe {
                    value: Feedback::Incoming { epoch: 1 },
                    ..
                }]
            ));
            assert!(t
                .take(Input::Packet {
                    epoch: 1,
                    text: &packet("CANCEL")
                })
                .is_empty());
            let (path, seq) = if rollover { (3, 4) } else { (2, 3) };
            let v = t.take(response(ticket, path, &final_packet(seq, 600)));
            assert!(matches!(
                v.as_slice(),
                [Output::Observe {
                    value: Feedback::Complete {
                        result: client::ResultOf::Granted(_),
                        ..
                    },
                    ..
                }]
            ));
            assert!(t.d.online());
            verify_early_cancel(&mut t);
            assert_eq!(t.port.inline.len(), 1);
            assert!(t.d.uncertain().is_none());
        }
    }
}

#[test]
fn subscribe_before_confirmation_does_not_authorize_an_invite() {
    for slot in [Slot::One, Slot::Two] {
        let mut t = Test::new(Binding {
            slot,
            generation: 7,
        });
        t.ready();
        t.grant();
        subscribe(&mut t);
        let v = t.take(Input::Packet {
            epoch: 1,
            text: &packet("INVITE"),
        });
        let [Output::Send {
            key,
            source: Source::Idle,
            transmission:
                Transmission::Packet {
                    text, answer: true, ..
                },
            ..
        }] = v.as_slice()
        else {
            panic!("expected a single refusal")
        };
        assert_eq!(sip::status(text), 480);
        assert_eq!(sip::transaction_key(text).0, "mt@ims.invalid");
        assert!(t
            .take(Input::Delivery {
                key: *key,
                outcome: Outcome::Confirmed
            })
            .is_empty());
        assert!(!t.d.online());
        assert_eq!(t.port.inline.len(), 1);
    }
}
