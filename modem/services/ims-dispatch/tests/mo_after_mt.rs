//! One line: an answered incoming call, a new offer inside it, the end by
//! the network, then a dial. No bearer or telephone connection.
#[allow(dead_code)]
mod support;
use a22x_ims_dispatch::*;
use adapters::{sip, worker::wire::Control};
use client::{Event, EventKind, Slot, Voice};
use std::collections::VecDeque;
use support::*;

fn request(method: &str, cseq: u32, tag: &str, sdp: &str) -> String {
    let content = if sdp.is_empty() {
        ""
    } else {
        "Content-Type: application/sdp\r\n"
    };
    format!("{method} sip:test@ims.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bK{cseq}\r\nFrom: <sip:456@example.invalid>;tag=peer\r\nTo: <sip:test@ims.invalid>{tag}\r\nContact: <sip:contact@example.invalid>\r\nCall-ID: mt@ims.invalid\r\nCSeq: {cseq} {method}\r\n{content}Content-Length: {}\r\n\r\n{sdp}",sdp.len())
}
fn offer(version: u32, direction: &str) -> String {
    format!("v=0\r\no=- 100 {version} IN IP6 2001:db8::8\r\ns=-\r\nc=IN IP6 2001:db8::8\r\nt=0 0\r\nm=audio 2304 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\na={direction}\r\n")
}

#[derive(Default)]
struct Seen {
    ringing: bool,
    answered: bool,
    active: bool,
    ended: bool,
    released: bool,
    inviting: bool,
}

/// Confirm every packet and control record until nothing is due any more.
fn settle(t: &mut Test, outputs: Vec<Output>, seen: &mut Seen) {
    let mut queue: VecDeque<_> = outputs.into();
    for _ in 0..256 {
        let Some(next) = queue.pop_front() else {
            match t.d.deadline_ns() {
                Some(at) if at <= t.now + client::SECOND => {
                    t.now = t.now.max(at);
                    queue.extend(t.take(Input::Tick));
                    continue;
                }
                _ => return,
            }
        };
        match next {
            Output::Cp(intent) => queue.extend(t.accept(intent)),
            Output::Send {
                key, transmission, ..
            } => {
                let Transmission::Packet { text, .. } = &transmission else {
                    panic!("no registration here");
                };
                if text.starts_with("SIP/2.0 200") && text.contains("CSeq: 1 INVITE") {
                    seen.answered = true;
                }
                queue.extend(t.take(Input::Delivery {
                    key,
                    outcome: Outcome::Confirmed,
                }));
            }
            Output::Observe { value, .. } => match value {
                Feedback::Voice { report, .. } => match report {
                    VoiceReport::Incoming(_) => seen.ringing = true,
                    VoiceReport::Active => seen.active = true,
                    VoiceReport::Ended(_) => seen.ended = true,
                    _ => (),
                },
                Feedback::Inviting { dialog: 2 } => seen.inviting = true,
                _ => (),
            },
            Output::SdpVersion { dialog: 1, .. } => seen.released = true,
            Output::Declined(f) => panic!("declined {f:?}"),
            _ => (),
        }
    }
    panic!("no end of the exchange");
}

#[test]
fn a_dial_follows_a_call_that_the_network_changed_and_ended() {
    for slot in Slot::ALL {
        for changed in [false, true] {
            let mut t = Test::new(Binding {
                slot,
                generation: 7,
            });
            let mut seen = Seen::default();
            t.online();
            let out = t.take(Input::Packet {
                epoch: 1,
                text: &request("INVITE", 1, "", &offer(1, "sendrecv")),
            });
            settle(&mut t, out, &mut seen);
            let out = t.worker(EventKind::Voice {
                dialog: 1,
                action: Voice::Incoming { multi: false },
            });
            settle(&mut t, out, &mut seen);
            assert!(seen.ringing);
            let answer = Event {
                binding: t.binding,
                serial: Some(10),
                kind: EventKind::Voice {
                    dialog: 1,
                    action: Voice::Control(Control::Answer),
                },
            };
            let out = t.take(Input::Worker(answer));
            settle(&mut t, out, &mut seen);
            assert!(seen.answered);
            let out = t.take(Input::Packet {
                epoch: 1,
                text: &request("ACK", 1, ";tag=localtag", ""),
            });
            settle(&mut t, out, &mut seen);
            assert!(seen.active);
            if changed {
                // Whether it is answered is not the subject here.
                let out = t.take(Input::Packet {
                    epoch: 1,
                    text: &request("INVITE", 2, ";tag=localtag", &offer(2, "sendonly")),
                });
                settle(&mut t, out, &mut seen);
                assert!(!seen.ended);
                t.now += 8 * client::SECOND;
            }
            let out = t.take(Input::Packet {
                epoch: 1,
                text: &request("BYE", 3, ";tag=localtag", ""),
            });
            settle(&mut t, out, &mut seen);
            assert!(seen.ended && seen.released && t.d.uncertain().is_none());

            let out = t.worker(EventKind::Voice {
                dialog: 2,
                action: Voice::Dial {
                    number: "+12025550123".into(),
                    multi: false,
                },
            });
            settle(&mut t, out, &mut seen);
            assert!(seen.inviting, "nothing of the ended call holds the line");
            let out = t.worker(EventKind::Permit { dialog: 2 });
            let invites = out
                .iter()
                .filter(|o| {
                    matches!(o, Output::Send { source: Source::Voice(2),
                    transmission: Transmission::Packet { text, .. }, .. }
                    if text.starts_with("INVITE ") && sip::header(text, "CSeq") == "1 INVITE")
                })
                .count();
            assert_eq!(invites, 1);
        }
    }
}
