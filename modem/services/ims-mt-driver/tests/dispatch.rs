mod common;
use a22x_ims_adapters::{
    cp,
    incoming::{End, Report, PROBE_NS},
    multi, sip,
    worker::{registration::Loss, service::Voice, wire::Control, Slot, SECOND},
};
use a22x_ims_mt_driver::{Binding, Driver, Error, Input, Outcome, Output};

const DIALOG: u64 = 19;
const SDP: &str = "v=0\r\no=- 100 1 IN IP6 2001:db8::8\r\ns=-\r\nc=IN IP6 2001:db8::8\r\nt=0 0\r\nm=audio 2304 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\na=sendrecv\r\n";

fn packet(method: &str, seq: u32, extra: &str, body: &str) -> String {
    let tag = if matches!(method, "INVITE" | "CANCEL") {
        ""
    } else {
        ";tag=a22x1"
    };
    let ct = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/sdp\r\n"
    };
    format!(
        "{method} sip:target@example.invalid SIP/2.0\r\n\
         Via: SIP/2.0/UDP peer.invalid;branch=z9hG4bK{seq}\r\n\
         From: <sip:456@example.invalid>;tag=peer\r\nTo: <sip:local@example.invalid>{tag}\r\n\
         Contact: <sip:contact@example.invalid>\r\nCall-ID: example\r\nCSeq: {seq} {method}\r\n\
         {extra}{ct}Content-Length: {}\r\n\r\n{body}",
        body.len(),
    )
}

fn reply(out: &[Output], code: u16, method: &str) {
    assert!(matches!(out, [Output::Packet { answer: true, text, .. }]
        if sip::status(text) == code && sip::header(text, "CSeq").ends_with(method)));
}

fn plan(out: &[Output]) {
    assert!(matches!(out, [Output::Plan { .. }]));
}

struct Harness {
    owner: Binding,
    now: u64,
    next: u64,
    driver: Driver,
}

impl Harness {
    fn new(slot: Slot, multi: bool, extra: &str) -> Self {
        let owner = common::owner(slot);
        let config = common::config(owner, packet("INVITE", 1, extra, SDP), multi);
        let (driver, trying) = Driver::new(owner, DIALOG, 0, config).unwrap();
        reply(&trying, 100, "INVITE");
        assert_eq!(driver.pending(), Some(1));
        assert_eq!(driver.local_identity(), Some("sip:target@example.invalid"));
        Self {
            owner,
            now: 0,
            next: 1,
            driver,
        }
    }

    fn send(&mut self, input: Input<'_>) -> Vec<Output> {
        self.driver
            .step(self.owner, DIALOG, self.now, input)
            .unwrap()
    }

    fn complete(&mut self, outcome: Outcome) -> Vec<Output> {
        let serial = self.next;
        assert_eq!(self.driver.pending(), Some(serial));
        self.next += 1;
        self.send(Input::Complete { serial, outcome })
    }

    fn ok(&mut self) -> Vec<Output> {
        self.complete(Outcome::Confirmed)
    }

    fn control(&mut self, action: Voice) -> Vec<Output> {
        self.send(Input::Control {
            action: &action,
            rejected: false,
        })
    }

    fn ring(&mut self) {
        plan(&self.ok());
        reply(&self.ok(), 180, "INVITE");
        plan(&self.ok());
        assert!(matches!(self.ok().as_slice(),
            [Output::Report(Report::Incoming(n))] if n == "456"));
        assert_eq!(self.driver.pending(), None);
    }

    fn answer(&mut self) {
        plan(&self.control(Voice::Control(Control::Answer)));
    }

    fn talk(&mut self) {
        self.ring();
        self.answer();
        reply(&self.ok(), 200, "INVITE");
        plan(&self.ok()); // deferred channel start
        plan(&self.ok());
        assert!(matches!(
            self.ok().as_slice(),
            [Output::Report(Report::Active)]
        ));
    }
}

#[test]
fn reliable_ringing_negotiates_audio_before_answer_and_waits_for_prack() {
    for slot in Slot::ALL {
        for header in [
            "Supported: 100rel\r\n",
            "Require: 100rel\r\n",
            "k: 100rel, timer\r\n",
        ] {
            for early_click in [false, true] {
                let mut h = reliable_ims(slot, header);
                plan(&h.ok());
                let provisional = h.ok();
                reply(&provisional, 180, "INVITE");
                let Output::Packet { text, .. } = &provisional[0] else {
                    unreachable!()
                };
                assert_eq!(sip::header(text, "Require"), "100rel");
                assert_eq!(sip::header(text, "RSeq"), "1");
                assert_eq!(sip::header(text, "Content-Type"), "application/sdp");
                assert!(text.contains("\r\nm=audio "));
                assert!(!text.contains("a=des:qos"));
                plan(&h.ok());
                assert!(matches!(
                    h.ok().as_slice(),
                    [Output::Report(Report::Incoming(_))]
                ));
                if early_click {
                    for _ in 0..2 {
                        assert!(h.control(Voice::Control(Control::Answer)).is_empty());
                    }
                }
                h.now = SECOND / 2;
                let repeat = h.send(Input::Tick);
                assert!(
                    matches!(repeat.as_slice(), [Output::Packet { text: retry, .. }] if text == retry)
                );
                assert!(h.ok().is_empty());
                for bad in [
                    "RAck: 2 1 INVITE\r\n",
                    "RAck: 1 2 INVITE\r\n",
                    "RAck: 1 1 UPDATE\r\n",
                ] {
                    let request = packet("PRACK", 2, bad, "");
                    reply(&h.send(Input::Packet(&request)), 481, "PRACK");
                    assert!(h.ok().is_empty());
                }
                let request = packet("PRACK", 3, "RAck: 1 1 INVITE\r\n", "");
                reply(&h.send(Input::Packet(&request)), 200, "PRACK");
                if early_click {
                    plan(&h.ok());
                } else {
                    assert!(h.ok().is_empty());
                    reply(&h.send(Input::Packet(&request)), 200, "PRACK");
                    assert!(h.ok().is_empty());
                    h.answer();
                }
                let answer = h.ok();
                reply(&answer, 200, "INVITE");
                assert!(
                    matches!(&answer[0], Output::Packet { text, .. } if text.ends_with("\r\n\r\n"))
                );
                plan(&h.ok());
                plan(&h.ok());
                assert!(matches!(
                    h.ok().as_slice(),
                    [Output::Report(Report::Active)]
                ));
            }
        }
    }
}

fn reliable_ims(slot: Slot, header: &str) -> Harness {
    let owner = common::owner(slot);
    let cfg = common::config(owner, packet("INVITE", 1, header, SDP), true);
    let (driver, trying) = Driver::with_placement(
        owner,
        DIALOG,
        0,
        cfg,
        a22x_ims_mt_driver::AnswerPlacement::ReliableRinging,
    )
    .unwrap();
    reply(&trying, 100, "INVITE");
    Harness {
        owner,
        now: 0,
        next: 1,
        driver,
    }
}

#[test]
fn pending_pickup_is_retired_by_cancel_or_reliable_response_timeout() {
    for slot in Slot::ALL {
        for cancel in [false, true] {
            let mut h = reliable_ims(slot, "Supported: 100rel\r\n");
            h.ring();
            assert!(h.control(Voice::Control(Control::Answer)).is_empty());
            if cancel {
                let request = packet("CANCEL", 1, "", "");
                reply(&h.send(Input::Packet(&request)), 200, "CANCEL");
                reply(&h.ok(), 487, "INVITE");
            } else {
                for _ in 0..5 {
                    h.now = h.driver.deadline_ns().unwrap();
                    reply(&h.send(Input::Tick), 180, "INVITE");
                    assert!(h.ok().is_empty());
                }
                h.now = h.driver.deadline_ns().unwrap();
                reply(&h.send(Input::Tick), 480, "INVITE");
            }
            let expected = if cancel {
                End::Remote
            } else {
                End::Unavailable
            };
            assert!(matches!(h.ok().as_slice(),
                [Output::Report(Report::Ended(end)), Output::Plan { .. }] if *end == expected));
            plan(&h.ok());
            assert!(h.ok().is_empty());
        }
    }
}

#[test]
fn unsupported_reliable_transport_keeps_sdp_in_the_final_answer() {
    for slot in Slot::ALL {
        for header in ["", "Supported: timer, x100rel\r\n", "X-Test: 100rel\r\n"] {
            let mut h = reliable_ims(slot, header);
            plan(&h.ok());
            let p = h.ok();
            reply(&p, 180, "INVITE");
            assert!(
                matches!(&p[0], Output::Packet {text, ..} if text.ends_with("\r\n\r\n")
                && sip::header(text, "RSeq").is_empty())
            );
            plan(&h.ok());
            assert!(matches!(
                h.ok().as_slice(),
                [Output::Report(Report::Incoming(_))]
            ));
            h.answer();
            let final_response = h.ok();
            reply(&final_response, 200, "INVITE");
            assert!(
                matches!(&final_response[0], Output::Packet {text, ..} if text.contains("\r\nm=audio "))
            );
        }
    }
}

#[test]
fn refusal_after_the_final_answer_ends_the_dialog_without_ever_publishing_active() {
    for slot in Slot::ALL {
        let mut h = Harness::new(slot, false, "");
        h.ring();
        h.answer();
        reply(&h.ok(), 200, "INVITE");
        plan(&h.ok());
        assert!(matches!(h.complete(Outcome::Rejected).as_slice(),
            [Output::Packet {answer:false,text,..}] if text.starts_with("BYE ")));
        assert!(matches!(
            h.ok().as_slice(),
            [
                Output::Report(Report::Ended(End::MediaUnavailable)),
                Output::Plan { .. }
            ]
        ));
        plan(&h.ok());
        assert!(h.ok().is_empty());
        assert!(h.driver.done());
    }
}

#[test]
fn cancel_precedes_both_media_verdicts_even_with_a_full_inbox() {
    for slot in Slot::ALL {
        for starting in [false, true] {
            for outcome in [Outcome::Confirmed, Outcome::Rejected] {
                let mut h = Harness::new(slot, false, "");
                if starting {
                    h.ring();
                    h.answer();
                } else {
                    plan(&h.ok());
                }
                let pending = h.driver.pending();
                let mut fifo = Vec::new();
                for n in 0..sip::MAX_RECORDS {
                    let msg = packet("OPTIONS", n as u32 + 3, "", "")
                        .replace("Call-ID: example", &format!("Call-ID: unrelated{n}"));
                    assert!(h.send(Input::Packet(&msg)).is_empty());
                    fifo.push(msg);
                }
                assert!(matches!(
                    h.driver.step(
                        h.owner,
                        DIALOG,
                        h.now,
                        Input::Packet(&packet("OPTIONS", 99, "", ""))
                    ),
                    Err(Error::TooMany)
                ));
                let cancel = packet("CANCEL", 1, "", "");
                for _ in 0..2 {
                    assert!(h.send(Input::Packet(&cancel)).is_empty());
                }
                assert_eq!(h.driver.pending(), pending);
                reply(&h.complete(outcome), 200, "CANCEL");
                reply(&h.ok(), 487, "INVITE");
                assert!(matches!(
                    h.ok().as_slice(),
                    [
                        Output::Report(Report::Ended(End::Remote)),
                        Output::Plan { .. }
                    ]
                ));
                plan(&h.ok());
                let deferred = h
                    .ok()
                    .into_iter()
                    .map(|o| match o {
                        Output::Idle(packet) => packet,
                        _ => panic!("unexpected output after cleanup"),
                    })
                    .collect::<Vec<_>>();
                assert_eq!(deferred, fifo);
                assert!(h.driver.done());
            }
        }
    }
}

// Exercise mixed header forms in wire order. The top Via is compact and
// the second Via deliberately has a different transaction branch.
fn mixed_packet(method: &str, seq: u32, extra: &str, body: &str) -> String {
    let msg = packet(method, seq, extra, body)
        .replace("\r\nVia:", "\r\nv:")
        .replace(
            "\r\nFrom:",
            "\r\nVia: SIP/2.0/UDP hop.invalid;branch=z9hG4bKsecond\r\nf:",
        )
        .replace("\r\nTo:", "\r\nt:")
        .replace("\r\nContact:", "\r\nm:")
        .replace("\r\nContent-Type:", "\r\nc:")
        .replace("\r\nContent-Length:", "\r\nl:");
    if method == "INVITE" {
        msg.replace("\r\nCall-ID:", "\r\ni:")
    } else {
        msg
    }
}

fn mixed_call(slot: Slot, seq: u32) -> Harness {
    let owner = common::owner(slot);
    let invite = mixed_packet("INVITE", seq, "k: 100rel\r\n", SDP);
    let config = common::config(owner, invite, false);
    let (driver, trying) = Driver::new(owner, DIALOG, 0, config).unwrap();
    reply(&trying, 100, "INVITE");
    let Output::Packet { text, .. } = &trying[0] else {
        unreachable!()
    };
    assert_eq!(sip::header(text, "CSeq"), format!("{seq} INVITE"));
    let via: Vec<_> = sip::headers(text, "Via").collect();
    assert_eq!(via.len(), 2);
    assert!(via[0].ends_with(&format!("branch=z9hG4bK{seq}")));
    assert!(via[1].ends_with("branch=z9hG4bKsecond"));
    assert_eq!(sip::header(text, "Call-ID"), "example");
    Harness {
        owner,
        now: 0,
        next: 1,
        driver,
    }
}

#[test]
fn ready_audio_tcp_invite_udp_prack_requires_local_and_delivery_receipts() {
    for slot in [Slot::One, Slot::Two] {
        for outcome in [Outcome::Rejected, Outcome::Unknown, Outcome::Confirmed] {
            let owner = common::owner(slot);
            let body = format!("{SDP}a=curr:qos local sendrecv\r\na=curr:qos remote none\r\na=des:qos mandatory local sendrecv\r\na=des:qos mandatory remote sendrecv\r\n");
            let invite = packet("INVITE", 5, "Supported: 100rel, precondition\r\n", &body)
                .replace("SIP/2.0/UDP", "SIP/2.0/TCP");
            let config = common::config(owner, invite, true);
            let (driver, trying) = Driver::new(owner, DIALOG, 0, config).unwrap();
            reply(&trying, 100, "INVITE");
            let mut h = Harness {
                owner,
                now: 0,
                next: 1,
                driver,
            };
            plan(&h.ok());
            let progress = h.complete(outcome);
            if outcome != Outcome::Confirmed {
                assert!(progress.iter().all(|effect| match effect {
                    Output::Packet { text, .. } => sip::status(text) >= 300,
                    Output::Report(Report::Incoming(_)) => false,
                    _ => true,
                }));
                continue;
            }
            reply(&progress, 183, "INVITE");
            let prack = packet("PRACK", 6, "RAck: 1 5 INVITE\r\n", "");
            // Even a PRACK already in the reader may not bypass the 183 receipt.
            assert!(h.send(Input::Packet(&prack)).is_empty());
            reply(&h.ok(), 200, "PRACK");
            reply(&h.ok(), 180, "INVITE");
            plan(&h.ok());
            assert!(matches!(
                h.ok().as_slice(),
                [Output::Report(Report::Incoming(_))]
            ));
            h.answer();
            reply(&h.ok(), 200, "INVITE");
        }
    }
}

fn reliable_media_flow(slot: Slot, seq: u32) {
    let mut h = mixed_call(slot, seq);
    plan(&h.ok());
    let provisional = h.ok();
    reply(&provisional, 180, "INVITE");
    let Output::Packet { text, .. } = &provisional[0] else {
        unreachable!()
    };
    assert_eq!(sip::header(text, "Require"), "100rel");
    assert_eq!(sip::header(text, "RSeq"), "1");
    let rack = format!("RAck: 1 {seq} INVITE\r\n");
    let prack = mixed_packet("PRACK", seq + 1, &rack, "");
    assert!(h.send(Input::Packet(&prack)).is_empty());
    plan(&h.ok());
    let events = h.ok();
    assert!(matches!(&events[0], Output::Report(Report::Incoming(n)) if n == "456"));
    reply(&events[1..], 200, "PRACK");
    assert!(h.ok().is_empty());
    h.answer();
    reply(&h.ok(), 200, "INVITE");
    // ACK crosses the final answer receipt. It must retire the timer
    // after the list is committed, without publishing Active twice.
    let ack = mixed_packet("ACK", seq, "", "");
    assert!(h.send(Input::Packet(&ack)).is_empty());
    plan(&h.ok()); // start before the list, ACK still queued
    plan(&h.ok());
    assert!(matches!(
        h.ok().as_slice(),
        [Output::Report(Report::Active)]
    ));
    // Only the RFC 5057 dialog probe remains, from the ACK on.
    assert_eq!(h.driver.deadline_ns(), Some(PROBE_NS));
    h.now = 32 * SECOND;
    assert!(matches!(h.send(Input::Tick).as_slice(),
        [Output::Packet { answer: false, text, .. }]
        if text.starts_with("OPTIONS sip:contact@example.invalid ") && sip::header(text, "CSeq") == "101 OPTIONS"));
    assert!(h.ok().is_empty());
    let update = mixed_packet("UPDATE", seq + 2, "", &SDP.replace("2304", "2306"));
    reply(&h.send(Input::Packet(&update)), 200, "UPDATE");
    plan(&h.ok());
    assert!(matches!(h.complete(Outcome::Rejected).as_slice(),
        [Output::Packet { answer: false, text, .. }]
        if text.starts_with("BYE sip:contact@example.invalid ") && sip::header(text, "CSeq") == "102 BYE"));
    assert!(matches!(
        h.ok().as_slice(),
        [
            Output::Report(Report::Ended(End::MediaUnavailable)),
            Output::Plan { .. }
        ]
    ));
    plan(&h.ok());
    assert!(h.ok().is_empty() && h.driver.done());
}

fn queued_cancellation(slot: Slot, seq: u32) {
    let mut h = mixed_call(slot, seq);
    plan(&h.ok());
    let cancel = mixed_packet("CANCEL", seq, "", "");
    let wrong = cancel.replace(&format!("branch=z9hG4bK{seq}"), "branch=z9hG4bKother");
    assert!(h.send(Input::Packet(&wrong)).is_empty());
    assert!(h.send(Input::Packet(&cancel)).is_empty());
    let selected = h.ok();
    reply(&selected, 200, "CANCEL");
    let Output::Packet { text, .. } = &selected[0] else {
        unreachable!()
    };
    assert!(sip::header(text, "Via").ends_with(&format!("branch=z9hG4bK{seq}")));
    reply(&h.ok(), 487, "INVITE");
    assert!(matches!(
        h.ok().as_slice(),
        [
            Output::Report(Report::Ended(End::Remote)),
            Output::Plan { .. }
        ]
    ));
    plan(&h.ok());
    assert!(matches!(h.ok().as_slice(), [Output::Idle(packet)] if packet == &wrong));
    assert!(h.driver.done());
}

#[test]
fn compact_invite_prack_queued_ack_media_loss_and_cancel_both_slots() {
    for slot in Slot::ALL {
        reliable_media_flow(slot, 1);
        queued_cancellation(slot, 1);
    }
}

#[test]
fn wrong_cancel_and_malformed_packets_cannot_displace_the_verdict() {
    let mut h = Harness::new(Slot::Two, false, "");
    plan(&h.ok());
    let cancel = packet("CANCEL", 1, "", "");
    let wrong = cancel.replace("z9hG4bK1", "z9hG4bK2");
    assert!(h.send(Input::Packet(&wrong)).is_empty());
    let malformed = cancel.replace("Content-Length: 0", "Content-Length: 2");
    assert!(matches!(
        h.driver.step(h.owner, DIALOG, 0, Input::Packet(&malformed)),
        Err(Error::Protocol)
    ));
    reply(&h.ok(), 180, "INVITE");
    plan(&h.ok());
    assert!(matches!(h.ok().as_slice(),
        [Output::Report(Report::Incoming(_)), Output::Packet {text, ..}] if sip::status(text) == 481));
    assert!(h.ok().is_empty());
    assert!(!h.driver.done());
    reply(&h.send(Input::Packet(&cancel)), 200, "CANCEL");
}

#[test]
fn old_dialog_wrong_slot_stale_generation_clock_and_duplicate_receipt_are_inert() {
    let mut h = Harness::new(Slot::One, false, "");
    let owner = h.owner;
    for (binding, dialog, serial) in [
        (common::owner(Slot::Two), DIALOG, 1),
        (
            Binding {
                generation: owner.generation + 1,
                ..owner
            },
            DIALOG,
            1,
        ),
        (owner, DIALOG + 1, 1),
        (owner, DIALOG, 0),
        (owner, DIALOG, 2),
    ] {
        assert!(matches!(
            h.driver.step(
                binding,
                dialog,
                100,
                Input::Complete {
                    serial,
                    outcome: Outcome::Unknown
                }
            ),
            Err(Error::Stale)
        ));
    }
    h.now = 4;
    plan(&h.ok());
    for (now, serial) in [(3, 2), (4, 1)] {
        assert!(matches!(
            h.driver.step(
                owner,
                DIALOG,
                now,
                Input::Complete {
                    serial,
                    outcome: Outcome::Confirmed
                }
            ),
            Err(Error::Stale)
        ));
    }
    assert_eq!(h.driver.pending(), Some(2));
    reply(&h.ok(), 180, "INVITE");
}

#[test]
fn unknown_completion_is_terminal_at_every_serial() {
    for slot in Slot::ALL {
        for stop_at in 1..=11 {
            let mut h = Harness::new(slot, false, "");
            while h.next < stop_at {
                let out = h.ok();
                if matches!(out.as_slice(), [Output::Report(Report::Incoming(_))]) {
                    h.answer();
                } else if matches!(out.as_slice(), [Output::Report(Report::Active)]) {
                    assert!(matches!(
                        h.control(Voice::Control(Control::Hangup)).as_slice(),
                        [Output::Packet { answer: false, .. }]
                    ));
                }
            }
            assert!(matches!(h.complete(Outcome::Unknown).as_slice(),
                [Output::Failed { serial, error: Error::Aborted, uncertain: true }] if *serial == stop_at));
            assert!(h.driver.done());
            assert_eq!(h.driver.pending(), None);
            assert_eq!(h.driver.deadline_ns(), None);
            for input in [
                Input::Tick,
                Input::Complete {
                    serial: stop_at,
                    outcome: Outcome::Confirmed,
                },
            ] {
                assert!(matches!(
                    h.driver.step(h.owner, DIALOG, SECOND, input),
                    Err(Error::Stale)
                ));
            }
        }
    }
}

#[test]
fn local_shutdown_suppresses_duplicate_terminal_reports_and_still_cleans_once() {
    for slot in Slot::ALL {
        let mut h = Harness::new(slot, false, "");
        h.ring();
        h.answer();
        assert!(h.control(Voice::SessionLost).is_empty());
        plan(&h.ok());
        plan(&h.ok());
        assert!(h.ok().is_empty());
        assert!(h.driver.done());

        let mut h = Harness::new(slot, false, "");
        h.talk();
        assert!(matches!(h.control(Voice::Quit).as_slice(),
            [Output::Packet { answer: false, text, .. }] if text.starts_with("BYE ")));
        plan(&h.ok());
        plan(&h.ok());
        assert!(h.ok().is_empty());
        assert!(h.driver.done());
    }
}

#[test]
fn bye_deadline_stays_with_dispatcher_and_quit_keeps_its_terminal_report() {
    for slot in Slot::ALL {
        for outcome in [Outcome::Rejected, Outcome::Unknown] {
            let mut h = Harness::new(slot, false, "");
            h.talk();
            assert_eq!(h.driver.pending_release_deadline_ns(), None);
            h.now = 123;
            let due = h.now + 2 * SECOND;
            let bye = h.control(Voice::Quit);
            assert!(
                matches!(bye.as_slice(), [Output::Packet {answer: false, text, ..}]
                if text.starts_with("BYE "))
            );
            let pending = h.driver.pending();
            assert_eq!(pending, Some(h.next));
            for now in [h.now, due - 1, due] {
                if now == due && outcome == Outcome::Rejected {
                    break;
                }
                h.now = now;
                assert!(h.send(Input::Tick).is_empty());
                assert_eq!(h.driver.pending_release_deadline_ns(), Some(due));
                assert_eq!(h.driver.deadline_ns(), None);
                assert_eq!(h.driver.pending(), pending);
            }
            let out = h.complete(outcome);
            assert_eq!(h.driver.pending_release_deadline_ns(), None);
            if outcome == Outcome::Rejected {
                plan(&out);
                plan(&h.ok());
                assert!(h.ok().is_empty());
            } else {
                assert!(matches!(out.as_slice(), [Output::Failed {
                    error: Error::Aborted, uncertain: true, serial,
                }] if Some(*serial) == pending));
            }
            assert!(h.driver.done());
        }
    }
}

#[test]
fn handoff_requires_an_exact_ack_and_a_single_confirmed_transfer() {
    for outcome in [Outcome::Confirmed, Outcome::Rejected, Outcome::Unknown] {
        let mut h = Harness::new(Slot::Two, true, "");
        h.talk();
        let ack = packet("ACK", 1, "", "");
        assert!(h
            .send(Input::Packet(&ack.replace("tag=peer", "tag=other")))
            .is_empty());
        let transfer = h.send(Input::Packet(&ack));
        let [Output::Handoff { serial, value }] = transfer.as_slice() else {
            panic!("missing transfer")
        };
        assert_eq!(*serial, h.next);
        assert!(matches!(value.as_ref(), multi::Handoff::Incoming {
            number, local_sdp, primary_final, ..} if number == "456" && primary_final.ends_with(local_sdp)));
        assert!(matches!(
            h.driver.step(
                h.owner,
                DIALOG,
                0,
                Input::Control {
                    action: &Voice::Control(Control::Hangup),
                    rejected: false
                }
            ),
            Err(Error::InProgress)
        ));
        let result = h.complete(outcome);
        match outcome {
            Outcome::Confirmed => {
                assert!(result.is_empty() && h.driver.done());
            }
            Outcome::Rejected => {
                assert!(result.is_empty() && !h.driver.done());
                assert!(h.send(Input::Packet(&ack)).is_empty());
                assert!(matches!(
                    h.control(Voice::Control(Control::Hangup)).as_slice(),
                    [Output::Packet { answer: false, .. }]
                ));
            }
            Outcome::Unknown => {
                assert!(h.driver.done());
                assert!(matches!(
                    result.as_slice(),
                    [Output::Failed {
                        uncertain: true,
                        ..
                    }]
                ));
            }
        }
    }
}

#[test]
fn reliable_answer_replays_only_after_confirmed_delivery_and_stops_at_ack() {
    let mut h = Harness::new(Slot::One, false, "");
    h.ring();
    h.answer();
    let answer = h.ok();
    reply(&answer, 200, "INVITE");
    assert_eq!(h.driver.deadline_ns(), None);
    h.now = SECOND;
    assert!(h.send(Input::Tick).is_empty());
    plan(&h.ok()); // media
    plan(&h.ok());
    assert!(matches!(
        h.ok().as_slice(),
        [Output::Report(Report::Active)]
    ));
    assert_eq!(h.driver.deadline_ns(), Some(SECOND / 2));
    let repeat = h.send(Input::Tick);
    assert!(matches!((&answer[0], &repeat[0]),
        (Output::Packet { serial: a, text: first, .. }, Output::Packet {serial: b, text: next, ..})
        if a < b && first == next));
    assert!(h.send(Input::Packet(&packet("ACK", 1, "", ""))).is_empty());
    assert!(h.ok().is_empty());
    assert_eq!(h.driver.deadline_ns(), Some(SECOND + PROBE_NS));
    h.now = 40 * SECOND;
    assert!(matches!(h.send(Input::Tick).as_slice(),
        [Output::Packet { answer: false, text, .. }] if text.starts_with("OPTIONS ")));
    assert!(h.ok().is_empty());
    assert!(!h.driver.done());
}

#[test]
fn delayed_controls_do_not_advertise_rejected_or_nonexistent_media() {
    let mut h = Harness::new(Slot::Two, false, "");
    h.ring();
    h.answer();
    let removal = Voice::BindingRemoved(Loss::Rejected);
    assert!(h
        .send(Input::Control {
            action: &removal,
            rejected: true
        })
        .is_empty());
    reply(&h.ok(), 480, "INVITE");
    assert!(matches!(
        h.ok().as_slice(),
        [
            Output::Report(Report::Ended(End::RegistrationRejected)),
            Output::Plan { .. }
        ]
    ));

    let mut h = Harness::new(Slot::One, false, "");
    h.ring();
    h.answer();
    assert!(h.control(Voice::Control(Control::Busy)).is_empty());
    reply(&h.ok(), 486, "INVITE");

    let owner = common::owner(Slot::One);
    let offer = format!("{SDP}a=fmtp:96 mode-set=8\r\n");
    let config = common::config(owner, packet("INVITE", 1, "", &offer), false);
    let (driver, _) = Driver::new(owner, DIALOG, 0, config).unwrap();
    let mut h = Harness {
        owner,
        driver,
        now: 0,
        next: 1,
    };
    h.ring();
    reply(&h.control(Voice::Control(Control::Answer)), 480, "INVITE");
    assert!(matches!(
        h.ok().as_slice(),
        [
            Output::Report(Report::Ended(End::MediaUnavailable)),
            Output::Plan { .. }
        ]
    ));
}

#[test]
fn cp_owner_rejects_another_slots_profile_before_any_step() {
    let owner = common::owner(Slot::One);
    let mut config = common::config(owner, packet("INVITE", 1, "", SDP), false);
    config.profile = common::config(common::owner(Slot::Two), String::new(), false).profile;
    let (mut driver, _) = Driver::new(owner, DIALOG, 0, config).unwrap();
    let mut out = driver
        .step(
            owner,
            DIALOG,
            0,
            Input::Complete {
                serial: 1,
                outcome: Outcome::Confirmed,
            },
        )
        .unwrap();
    let Output::Plan { serial, plan } = out.pop().unwrap() else {
        panic!("missing plan")
    };
    assert!(matches!(
        cp::State::new(owner).prepare(owner, serial, 0, plan),
        Err(cp::Error::Stale)
    ));
}

mod worker_flow {
    use super::*;
    use a22x_ims_adapters::{
        voice,
        worker::{
            marker::{Bound, Store},
            registration::{Grant, ResultOf},
            service::{Intent, Service},
            session::{Network, Session},
            wire::Command,
            Clock,
        },
    };
    use std::{io, net::Ipv6Addr};

    struct Memory;
    impl Store for Memory {
        fn load(&self, _: Slot, _: u64) -> io::Result<Bound> {
            Ok(Bound::Clear)
        }
        fn write(&mut self, _: Slot, _: u64, _: Bound) -> io::Result<()> {
            Ok(())
        }
    }

    fn online(owner: Binding) -> Service<Memory> {
        let clock = Clock::default();
        let mut service = Service::new(owner, clock, Memory).unwrap();
        let local = format!("2001:db8::{}", owner.slot.number())
            .parse()
            .unwrap();
        let peer = "2001:db8::8".parse().unwrap();
        service
            .sample(
                owner,
                clock,
                Network {
                    lte: true,
                    session: Session::new(local, peer, None),
                },
            )
            .unwrap();
        let mut out = vec![];
        service.tick(owner, clock, &mut out).unwrap();
        for result in [
            ResultOf::Granted(Grant {
                lifetime: 600,
                peer,
                sole_aor: true,
                subscribe: true,
            }),
            ResultOf::Confirmed,
        ] {
            let ticket = service.registration().pending().unwrap();
            service.complete(ticket, clock, result, &mut out).unwrap();
        }
        assert!(service.registration().usable());
        service
    }

    #[derive(Default)]
    struct Group {
        lines: Vec<String>,
    }
    impl multi::Control for Group {
        fn random(&mut self) -> u64 {
            7
        }
        fn answer_sdp(&mut self, _: Ipv6Addr, _: u64, _: &str) -> Result<String, Error> {
            unreachable!()
        }
        fn send(&mut self, _: &str) -> multi::Delivery {
            unreachable!()
        }
        fn answer(&mut self, _: &str) -> multi::Delivery {
            unreachable!()
        }
        fn replay(&mut self, _: &str) -> multi::Delivery {
            unreachable!()
        }
        fn acquire(&mut self, _: multi::Media<'_>) -> bool {
            panic!("duplicate media start")
        }
        fn release(&mut self) -> bool {
            panic!("handoff must retain media")
        }
        fn clear_call_list(&mut self) {
            panic!("handoff must retain call list")
        }
        fn line(&mut self, line: &str) {
            self.lines.push(line.into());
        }
        fn idle_request(&mut self, _: &str) {
            unreachable!()
        }
        fn binding_loss(&self) -> bool {
            false
        }
        fn dialog_rejected(&self, _: &str) -> bool {
            false
        }
        fn queued_cancel(&mut self, _: &str) -> Option<String> {
            None
        }
    }

    #[test]
    fn refused_delivery_before_announcement_does_not_occupy_the_next_dialog() {
        for slot in Slot::ALL {
            for refused in [1, 3, 4] {
                let owner = common::owner(slot);
                let mut service = online(owner);
                let epoch = service.registration().epoch();
                let mut out = vec![];
                service.incoming(owner, epoch, &mut out).unwrap();
                let dialog = service.voice().unwrap();
                let cfg = common::config(owner, packet("INVITE", 1, "", SDP), false);
                let (mut driver, mut effects) = Driver::new(owner, dialog, 0, cfg).unwrap();
                for serial in 1..=refused {
                    match serial {
                        1 => reply(&effects, 100, "INVITE"),
                        3 => reply(&effects, 180, "INVITE"),
                        _ => plan(&effects),
                    }
                    let outcome = if serial == refused {
                        Outcome::Rejected
                    } else {
                        Outcome::Confirmed
                    };
                    effects = driver
                        .step(owner, dialog, 0, Input::Complete { serial, outcome })
                        .unwrap();
                }
                assert!(driver.done() && driver.pending().is_none());
                for effect in effects {
                    match effect {
                        Output::Failed {
                            serial,
                            error: Error::Rejected,
                            uncertain: false,
                        } => assert_eq!(serial, refused),
                        Output::Unannounced => service.release_unannounced(owner, dialog).unwrap(),
                        _ => panic!("rejected delivery cannot start another operation"),
                    }
                }
                assert_eq!(
                    service.voice(),
                    None,
                    "slot {slot:?} rejected serial {refused}"
                );
                out.clear();
                service.incoming(owner, epoch, &mut out).unwrap();
                assert_eq!(service.voice(), Some(dialog + 1));
                assert!(matches!(
                    service.release_unannounced(owner, dialog),
                    Err(Error::Stale)
                ));
            }
        }
    }

    #[test]
    fn worker_releases_a_rejected_offer_and_transfers_the_next_dialog_without_reacquiring_media() {
        for slot in Slot::ALL {
            let owner = common::owner(slot);
            let mut service = online(owner);
            let mut out = Vec::new();
            service
                .commands(
                    owner,
                    Clock::default(),
                    vec![Command::EnableMulti],
                    &mut out,
                )
                .unwrap();
            for malformed in [true, false] {
                out.clear();
                service
                    .incoming(owner, service.registration().epoch(), &mut out)
                    .unwrap();
                let [Intent::Voice {
                    serial,
                    action: Voice::Incoming { multi: true },
                }] = out.as_slice()
                else {
                    panic!("worker did not allocate MT");
                };
                let dialog = *serial;
                let invite = packet("INVITE", 1, "", if malformed { "" } else { SDP });
                let config = common::config(owner, invite, true);
                let mut group = multi::State::new(
                    owner,
                    multi::Config {
                        me: config.incoming.session.me,
                        pc: config.pc,
                        contact: config.incoming.contact.clone(),
                        server: config.security_verify.clone(),
                        ringing_ns: 120 * SECOND,
                    },
                    0,
                )
                .unwrap();
                let (mut driver, mut outputs) = Driver::new(owner, dialog, 0, config).unwrap();
                let mut lines = Vec::new();
                for _ in 0..32 {
                    let mut next = None;
                    for item in outputs.drain(..) {
                        let event = match item {
                            Output::Packet { serial, .. } | Output::Plan { serial, .. } => {
                                Input::Complete {
                                    serial,
                                    outcome: Outcome::Confirmed,
                                }
                            }
                            Output::Unannounced => {
                                service.release_unannounced(owner, dialog).unwrap();
                                continue;
                            }
                            Output::Report(report) => {
                                voice::report(
                                    &mut service,
                                    owner,
                                    dialog,
                                    voice::Report::Incoming(&report),
                                    &mut lines,
                                )
                                .unwrap();
                                match report {
                                    Report::Incoming(_) => {
                                        out.clear();
                                        service
                                            .commands(
                                                owner,
                                                Clock::default(),
                                                vec![Command::Control(Control::Answer)],
                                                &mut out,
                                            )
                                            .unwrap();
                                        assert!(matches!(out.as_slice(), [Intent::Voice {
                                            serial, action: Voice::Control(Control::Answer)
                                        }] if *serial == dialog));
                                        Input::Control {
                                            action: &Voice::Control(Control::Answer),
                                            rejected: false,
                                        }
                                    }
                                    Report::Active => {
                                        next = Some(
                                            driver
                                                .step(
                                                    owner,
                                                    dialog,
                                                    0,
                                                    Input::Packet(&packet("ACK", 1, "", "")),
                                                )
                                                .unwrap(),
                                        );
                                        continue;
                                    }
                                    _ => panic!("unexpected termination"),
                                }
                            }
                            Output::Handoff { serial, value } => {
                                let mut io = Group::default();
                                group.start(owner, 0, *value, &mut io).unwrap();
                                assert!(group.active());
                                assert_eq!(io.lines.len(), 1);
                                voice::report(
                                    &mut service,
                                    owner,
                                    dialog,
                                    voice::Report::Multi(&io.lines[0]),
                                    &mut lines,
                                )
                                .unwrap();
                                Input::Complete {
                                    serial,
                                    outcome: Outcome::Confirmed,
                                }
                            }
                            _ => panic!("unexpected dispatch"),
                        };
                        assert!(next
                            .replace(driver.step(owner, dialog, 0, event).unwrap())
                            .is_none());
                    }
                    if driver.done() && next.as_ref().is_none_or(Vec::is_empty) {
                        break;
                    }
                    outputs = next.unwrap();
                }
                assert!(driver.done());
                if malformed {
                    assert!(service.voice().is_none() && lines.is_empty());
                } else {
                    assert_eq!(service.voice(), Some(dialog));
                    assert!(matches!(lines.as_slice(),
                        [Intent::Line(ring), Intent::Line(active), Intent::Line(group)]
                        if ring == "incoming 456" && active == "active" && group == "multi 1-1 active"));
                }
            }
        }
    }
}

#[test]
fn duplicate_pending_invite_cannot_escape_as_a_new_idle_request_after_unknown_delivery() {
    let mut h = Harness::new(Slot::Two, false, "");
    plan(&h.ok());
    let original = packet("INVITE", 1, "", SDP);
    assert!(h.send(Input::Packet(&original)).is_empty());
    assert!(matches!(
        h.complete(Outcome::Unknown).as_slice(),
        [Output::Failed {
            uncertain: true,
            ..
        }]
    ));
}

#[test]
fn queued_cancel_duplicate_on_full_boundary_cannot_be_returned_twice() {
    let mut h = Harness::new(Slot::One, false, "");
    plan(&h.ok());
    let cancel = packet("CANCEL", 1, "", "");
    assert!(h.send(Input::Packet(&cancel)).is_empty());
    for n in 1..sip::MAX_RECORDS {
        let msg = packet("OPTIONS", n as u32, "", "")
            .replace("Call-ID: example", &format!("Call-ID: unrelated{n}"));
        assert!(h.send(Input::Packet(&msg)).is_empty());
    }
    assert!(h.send(Input::Packet(&cancel)).is_empty());
    reply(&h.ok(), 200, "CANCEL");
    reply(&h.ok(), 487, "INVITE");
    assert!(matches!(
        h.ok().as_slice(),
        [Output::Report(_), Output::Plan { .. }]
    ));
    plan(&h.ok());
    let remaining = h.ok();
    assert_eq!(remaining.len(), sip::MAX_RECORDS - 1);
    assert!(remaining
        .iter()
        .all(|o| matches!(o, Output::Idle(p) if p.starts_with("OPTIONS "))));
}

#[test]
fn invalid_deferred_header_is_rejected_without_consuming_the_media_verdict() {
    let mut h = Harness::new(Slot::One, false, "");
    plan(&h.ok());
    let bad = packet("CANCEL", 1, "X-Test: value\x07\r\n", "");
    assert!(matches!(
        h.driver.step(h.owner, DIALOG, 0, Input::Packet(&bad)),
        Err(Error::Protocol)
    ));
    reply(&h.ok(), 180, "INVITE");
}

#[test]
fn explicit_packet_or_auxiliary_plan_refusal_is_terminal_and_not_uncertain() {
    for serial in [1, 3, 4] {
        let mut h = Harness::new(Slot::One, false, "");
        for _ in 1..serial {
            let _ = h.ok();
        }
        let result = h.complete(Outcome::Rejected);
        assert!(matches!(result.as_slice(), [Output::Failed {
            serial: n, error: Error::Rejected, uncertain: false,
        }, Output::Unannounced] if *n == serial));
        assert!(h.driver.done());
    }
}

#[test]
fn rejected_delivery_closes_only_the_report_that_the_worker_still_owns() {
    for slot in Slot::ALL {
        let mut h = Harness::new(slot, false, "");
        h.ring();
        h.answer();
        reply(&h.ok(), 200, "INVITE");
        assert!(matches!(
            h.complete(Outcome::Rejected).as_slice(),
            [
                Output::Failed {
                    uncertain: false,
                    ..
                },
                Output::Report(Report::Ended(End::Unavailable))
            ]
        ));
        assert!(h.driver.done());

        let mut h = Harness::new(slot, false, "");
        h.ring();
        h.answer();
        reply(&h.complete(Outcome::Rejected), 480, "INVITE");
        assert!(matches!(
            h.complete(Outcome::Rejected).as_slice(),
            [
                Output::Failed {
                    uncertain: false,
                    ..
                },
                Output::Report(Report::Ended(End::MediaUnavailable))
            ]
        ));
        let mut h = Harness::new(slot, false, "");
        h.ring();
        reply(&h.control(Voice::Control(Control::Busy)), 486, "INVITE");
        assert!(matches!(
            h.ok().as_slice(),
            [
                Output::Report(Report::Ended(End::Busy)),
                Output::Plan { .. }
            ]
        ));
        assert!(matches!(
            h.complete(Outcome::Rejected).as_slice(),
            [Output::Failed {
                uncertain: false,
                ..
            }]
        ));

        let mut h = Harness::new(slot, false, "");
        assert!(h.control(Voice::Quit).is_empty());
        assert!(matches!(
            h.complete(Outcome::Rejected).as_slice(),
            [Output::Failed {
                uncertain: false,
                ..
            }]
        ));
    }
}

#[test]
fn zero_sequence_invite_with_ack_during_final_delivery() {
    for slot in Slot::ALL {
        reliable_media_flow(slot, 0);
    }
}

#[test]
fn zero_sequence_invite_with_cancel_during_preparation() {
    for slot in Slot::ALL {
        queued_cancellation(slot, 0);
    }
}

/// The network's final answer to one of our in-dialog requests.
fn answer_to(request: &str, code: u16) -> String {
    let (_, rest) = request.split_once("\r\n").unwrap();
    format!("SIP/2.0 {code} Reason\r\n{rest}")
}

fn probe_packet(out: &[Output]) -> String {
    let [Output::Packet {
        answer: false,
        text,
        ..
    }] = out
    else {
        panic!("missing OPTIONS")
    };
    assert!(text.starts_with("OPTIONS "));
    text.clone()
}

/// Answered and acknowledged at zero, with a P-CSCF Record-Route.
fn probed_call(slot: Slot) -> Harness {
    let mut h = Harness::new(slot, false, "Record-Route: <sip:pcscf.invalid;lr>\r\n");
    h.talk();
    assert!(h.send(Input::Packet(&packet("ACK", 1, "", ""))).is_empty());
    assert_eq!(h.driver.deadline_ns(), Some(PROBE_NS));
    h
}

#[test]
fn dialog_probe_is_sent_like_the_bye_and_the_bye_follows_its_cseq() {
    for slot in Slot::ALL {
        let mut h = probed_call(slot);
        h.now = PROBE_NS;
        let first = probe_packet(&h.send(Input::Tick));
        assert!(h.ok().is_empty());
        assert!(h.send(Input::Packet(&answer_to(&first, 200))).is_empty());
        h.now = 2 * PROBE_NS;
        let options = probe_packet(&h.send(Input::Tick));
        assert!(h.ok().is_empty());
        h.now += 1;
        let out = h.control(Voice::Control(Control::Hangup));
        let [Output::Packet {
            answer: false,
            text: bye,
            ..
        }] = out.as_slice()
        else {
            panic!("missing BYE")
        };
        let target = "sip:contact@example.invalid SIP/2.0";
        assert_eq!(options.lines().next(), Some(&*format!("OPTIONS {target}")));
        assert_eq!(bye.lines().next(), Some(&*format!("BYE {target}")));
        for key in [
            "Max-Forwards",
            "Route",
            "From",
            "To",
            "Call-ID",
            "Security-Verify",
            "Proxy-Require",
            "Require",
            "Content-Length",
        ] {
            assert_eq!(sip::header(&options, key), sip::header(bye, key), "{key}");
        }
        assert_eq!(sip::header(&options, "Route"), "<sip:pcscf.invalid;lr>");
        assert_eq!(sip::header(&options, "Content-Length"), "0");
        assert!(options.ends_with("\r\n\r\n") && !options.contains("Session-Expires"));
        assert!(sip::header(&options, "From").ends_with(";tag=a22x1"));
        assert_eq!(sip::header(&first, "CSeq"), "101 OPTIONS");
        assert_eq!(sip::header(&options, "CSeq"), "102 OPTIONS");
        assert_eq!(sip::header(bye, "CSeq"), "103 BYE");
        // Every request has its own transaction branch.
        let branches: Vec<_> = [&first, &options, bye]
            .iter()
            .map(|t| sip::header(t, "Via").to_string())
            .collect();
        assert!(branches[0] != branches[1] && branches[1] != branches[2]);
        assert!(branches[2].contains("branch=z9hG4bK1;"));
    }
}

#[test]
fn a_481_to_the_probe_ends_the_call_without_a_bye() {
    for deferred in [false, true] {
        let mut h = probed_call(Slot::Two);
        h.now = PROBE_NS;
        let options = probe_packet(&h.send(Input::Tick));
        let gone = answer_to(&options, 481);
        let ended = if deferred {
            // The answer overtakes the send receipt and waits for it.
            assert!(h.send(Input::Packet(&gone)).is_empty());
            h.ok()
        } else {
            assert!(h.ok().is_empty());
            h.send(Input::Packet(&gone))
        };
        assert!(matches!(
            ended.as_slice(),
            [
                Output::Report(Report::Ended(End::Remote)),
                Output::Plan { .. }
            ]
        ));
        plan(&h.ok());
        assert!(h.ok().is_empty() && h.driver.done());
    }
}

#[test]
fn a_refused_or_unanswered_probe_keeps_the_call() {
    let mut h = probed_call(Slot::One);
    h.now = PROBE_NS;
    probe_packet(&h.send(Input::Tick));
    assert!(h.complete(Outcome::Rejected).is_empty());
    assert!(!h.driver.done());
    assert_eq!(h.driver.deadline_ns(), Some(2 * PROBE_NS));
    h.now = 2 * PROBE_NS;
    let options = probe_packet(&h.send(Input::Tick));
    assert_eq!(sip::header(&options, "CSeq"), "102 OPTIONS");
    assert!(h.ok().is_empty());
    for code in [408, 500] {
        assert!(h.send(Input::Packet(&answer_to(&options, code))).is_empty());
    }
    assert!(!h.driver.done());

    let mut h = Harness::new(Slot::One, false, "");
    h.driver.probe_interval(0);
    h.talk();
    assert!(h.send(Input::Packet(&packet("ACK", 1, "", ""))).is_empty());
    assert_eq!(h.driver.deadline_ns(), None);
}

/// The peer's hold inside an answered call: 100, then 200, and neither a CP
/// plan nor a report. A refused send leaves the conversation alone.
#[test]
fn a_peer_hold_is_answered_in_order_and_a_refused_send_keeps_the_call() {
    for slot in Slot::ALL {
        for outcome in [Outcome::Confirmed, Outcome::Rejected] {
            let mut h = Harness::new(slot, false, "");
            h.talk();
            assert!(h.send(Input::Packet(&packet("ACK", 1, "", ""))).is_empty());
            for (seq, ours, theirs) in [
                (2, "a=sendonly", "a=recvonly"),
                (3, "a=sendrecv", "a=sendrecv"),
            ] {
                let offer = SDP.replace("a=sendrecv", ours);
                let invite = packet("INVITE", seq, "", &offer)
                    .replace("invalid>\r\nContact", "invalid>;tag=a22x1\r\nContact")
                    .replace("SIP/2.0/UDP", "SIP/2.0/TCP");
                reply(&h.send(Input::Packet(&invite)), 100, "INVITE");
                let last = h.complete(outcome);
                reply(&last, 200, "INVITE");
                assert!(matches!(&last[0], Output::Packet { text, .. }
                    if text.contains(theirs) && text.contains("Via: SIP/2.0/TCP ")));
                assert!(h.complete(outcome).is_empty());
                assert!(h
                    .send(Input::Packet(&packet("ACK", seq, "", "")))
                    .is_empty());
            }
            assert!(!h.driver.done());
            assert_eq!(h.driver.deadline_ns(), Some(PROBE_NS));
            reply(
                &h.send(Input::Packet(&packet("BYE", 4, "", ""))),
                200,
                "BYE",
            );
        }
    }
}
