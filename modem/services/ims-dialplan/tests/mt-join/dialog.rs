//! Use the shipping SIP state machine, dispatcher and incoming port.
//! All send/prepare requests stop at deterministic, in-memory receipts.
use super::{client, dispatch, Binding, Channel, Error, Feedback};
use a22x_ims_dispatch::{
    adapters::sip, cp, mt, Input, Outcome, Output, Ports, Source, Transmission, VoiceReport,
};
use a22x_ims_ports::{Context, Incoming};
use client::{Event, EventKind, Voice};
use std::collections::VecDeque;

pub struct Caller<'a> {
    pub label: &'static str,
    pub from: &'a str,
    pub extra: &'a str,
    pub display: Option<&'a str>,
}

impl Caller<'_> {
    pub fn packet(&self, n: u64, method: &str) -> String {
        let offer = concat!(
            "v=0\r\no=- 8 1 IN IP6 2001:db8::8\r\ns=-\r\nc=IN IP6 2001:db8::8\r\n",
            "t=0 0\r\nm=audio 2304 RTP/AVP 116\r\na=rtpmap:116 AMR-WB/16000/1\r\na=sendrecv\r\n"
        );
        let (extra, body) = if method == "INVITE" {
            (
                format!("{}Content-Type: application/sdp\r\n", self.extra),
                offer,
            )
        } else {
            assert_eq!(method, "CANCEL");
            (String::new(), "")
        };
        format!("{method} sip:test@ims.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bK{n}\r\nFrom: {};tag=peer{n}\r\nTo: <sip:test@ims.invalid>\r\nContact: <sip:contact@example.invalid>\r\nCall-ID: synthetic-{n}@example.invalid\r\nCSeq: 1 {method}\r\n{extra}Content-Length: {}\r\n\r\n{body}", self.from, body.len())
    }
}

struct Port<'a>(&'a mut dispatch::Fake, u64);
impl Ports for Port<'_> {
    fn incoming(
        &mut self,
        b: Binding,
        epoch: u64,
        dialog: u64,
        invite: String,
        multi: bool,
    ) -> Result<mt::Config, Error> {
        // Only the templates are borrowed from the existing fake. The actual
        // terminating port receives the original packet without rewriting it.
        let profile = self
            .0
            .incoming(b, epoch, dialog, String::new(), multi)?
            .profile;
        let context = Context {
            binding: b,
            epoch,
            dialog,
            now_ns: self.1,
            registration: self.0.registration(b, epoch).unwrap(),
            ps: 5082,
            policy: sip::VoicePolicy::default(),
            profile: &profile,
            sdp_id: 7,
            sdp_ver: dialog,
        };
        a22x_ims_incoming::State::new().incoming(
            context,
            invite,
            multi,
            &mut |owner, bytes: &mut [u8]| {
                assert_eq!(owner, b);
                assert_eq!(bytes.len(), 18);
                bytes.fill(0);
                bytes[3] = 1;
                bytes[9] = 1;
                bytes[17] = 1;
                Ok(())
            },
        )
    }
}

pub struct Dialog(pub dispatch::Test);
impl Dialog {
    pub fn registered(owner: Binding) -> Self {
        let mut t = dispatch::Test::new(owner);
        t.online();
        Self(t)
    }

    pub fn packet(&mut self, text: &str) -> Vec<Output> {
        self.0.take(Input::Packet { epoch: 1, text })
    }

    pub fn offer(&mut self, wire: &mut Channel, invite: &str) -> Event {
        let out = self.packet(invite);
        let [Output::Observe { binding, value }] = out.as_slice() else {
            panic!("no incoming admission")
        };
        assert_eq!(*binding, self.0.binding);
        assert!(matches!(value, Feedback::Incoming { epoch: 1 }));
        let (public, text) = wire.forward(value).unwrap();
        assert!(!public);
        let event = wire.private(&text).unwrap();
        assert!(matches!(
            event.kind,
            EventKind::Voice {
                action: Voice::Incoming { multi: false },
                ..
            }
        ));
        event
    }

    pub fn start(&mut self, event: Event, duplicate: Option<&str>) -> Vec<Output> {
        let t = &mut self.0;
        let (mut out, consumed) =
            t.d.step_worker(
                t.binding,
                t.now,
                5000,
                event,
                duplicate.map(|s| (1, s)),
                &mut Port(&mut t.port, t.now),
            )
            .unwrap();
        assert!(!consumed);
        if let Some(text) = duplicate {
            let again = t.take(Input::Packet { epoch: 1, text });
            // Only a retransmission of the same received transaction.
            assert!(again.is_empty());
            out.extend(again);
        }
        out
    }

    /// Drive either ringing or a remote cancellation, with one receipt per
    /// requested effect. Stop at the feedback boundary before writing a pipe.
    fn finish(
        &mut self,
        out: Vec<Output>,
        n: u64,
        expected: Option<&str>,
        ending: bool,
    ) -> Feedback {
        let t = &mut self.0;
        let mut queue = VecDeque::from(out);
        let mut statuses = vec![];
        let mut report = None;
        let mut lists = 0;
        let mut receipts = 0;
        for _ in 0..64 {
            let Some(action) = queue.pop_front() else {
                if t.d.deadline_ns().is_some_and(|at| at <= t.now) {
                    queue.extend(t.take(Input::Tick));
                    continue;
                }
                assert_eq!(statuses, if ending { [200, 487] } else { [100, 180] });
                assert_eq!(lists, 1);
                assert_eq!(receipts, 2);
                return report.expect("one voice report");
            };
            match action {
                Output::Send {
                    key,
                    source: Source::Voice(dialog),
                    transmission:
                        Transmission::Packet {
                            epoch: 1,
                            answer: true,
                            text,
                        },
                    ..
                } => {
                    assert_eq!(dialog, n);
                    let status: u16 = text
                        .split_ascii_whitespace()
                        .nth(1)
                        .unwrap()
                        .parse()
                        .unwrap();
                    statuses.push(status);
                    queue.extend(t.take(Input::Delivery {
                        key,
                        outcome: Outcome::Confirmed,
                    }));
                }
                Output::Cp(i) => {
                    assert_eq!(i.binding, t.binding);
                    if i.command == cp::Command::CallList {
                        lists += 1;
                        if ending {
                            assert!(i.data.as_slice() == [0]);
                        } else {
                            let shown = expected.unwrap_or_default().as_bytes();
                            assert!(
                                i.data.len() == 9 + shown.len() && i.data[4] == 2 && i.data[5] == 5
                            );
                            assert!(i.data[7] as usize == shown.len() && i.data[9..] == *shown);
                        }
                    }
                    queue.extend(t.accept(i));
                }
                Output::ControlReceipt { key, .. } => {
                    assert_eq!(key.binding, t.binding);
                    receipts += 1;
                }
                Output::SdpVersion {
                    binding, dialog, ..
                } => {
                    assert_eq!((binding, dialog), (t.binding, n));
                }
                Output::Observe { binding, value } => {
                    assert_eq!(binding, t.binding);
                    match &value {
                        Feedback::Voice {
                            dialog,
                            report: VoiceReport::Incoming(display),
                        } if !ending => {
                            assert_eq!(*dialog, n);
                            assert!(display.as_deref() == expected);
                        }
                        Feedback::Voice {
                            dialog,
                            report: VoiceReport::Ended(reason),
                        } if ending => {
                            assert_eq!(*dialog, n);
                            assert_eq!(reason, "remote");
                        }
                        _ => panic!("unexpected feedback"),
                    }
                    assert!(report.replace(value).is_none());
                }
                _ => panic!("unexpected dialog effect"),
            }
        }
        panic!("no terminal feedback")
    }

    pub fn ring(
        &mut self,
        event: Event,
        n: u64,
        display: Option<&str>,
        duplicate: Option<&str>,
    ) -> Feedback {
        let start = self.start(event, duplicate);
        self.ring_from(start, n, display)
    }

    pub fn ring_from(&mut self, start: Vec<Output>, n: u64, display: Option<&str>) -> Feedback {
        self.finish(start, n, display, false)
    }

    pub fn cancel(&mut self, n: u64, caller: &Caller<'_>) -> Feedback {
        let start = self.packet(&caller.packet(n, "CANCEL"));
        self.finish(start, n, None, true)
    }

    pub fn publish(&mut self, event: Event) -> Event {
        let mut output = self.0.take(Input::Worker(event));
        assert_eq!(output.len(), 1);
        let Output::Publish(event) = output.pop().unwrap() else {
            panic!("missing public event")
        };
        event
    }
}
