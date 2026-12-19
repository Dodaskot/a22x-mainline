mod common;
use a22x_ims_core::header;
use a22x_ims_ussi::{
    wire::{self, Command, Event, Mode, Reason},
    xml::{self, Body},
    Dialogs, Transport,
};
use common::Fake;

const COOKIE: u64 = 20;
const TOKEN: u64 = 30;
const DEADLINE: u64 = 31_000;
const NOW: u64 = 1_000;

fn start(token: u64) -> String {
    Command::Start {
        cookie: COOKIE,
        token,
        deadline_ms: DEADLINE,
        text: "*21#",
    }
    .encode()
    .unwrap()
}

fn cancel(token: u64) -> String {
    Command::Cancel {
        cookie: COOKIE,
        token,
    }
    .encode()
    .unwrap()
}

fn send(io: &mut Fake, prefix: &str) -> String {
    let (kind, packet) = io.output.pop_front().unwrap();
    assert_eq!(kind, "send");
    assert!(packet.starts_with(prefix));
    packet
}

fn reply(io: &mut Fake, code: u16) -> String {
    let (kind, packet) = io.output.pop_front().unwrap();
    assert_eq!(kind, "answer");
    assert!(packet.starts_with(&format!("SIP/2.0 {code} ")));
    packet
}

fn event(io: &mut Fake, expected: Event) {
    let (kind, line) = io.output.pop_front().unwrap();
    assert_eq!(kind, "event");
    assert!(Event::decode(&line).unwrap() == expected);
}

fn error(io: &mut Fake, reason: Reason) {
    event(
        io,
        Event::Error {
            token: TOKEN,
            reason,
        },
    );
}

fn registered() -> (Dialogs, Fake) {
    let mut io = Fake::default();
    let mut state = Dialogs::default();
    state.registered(COOKIE, Some(Mode::Online), &mut io);
    event(
        &mut io,
        Event::Ready {
            cookie: COOKIE,
            mode: Mode::Online,
        },
    );
    (state, io)
}

fn response(invite: &str, code: u16, tag: &str) -> String {
    let h = |name| header(invite, name);
    let sdp = "m=audio 0 RTP/AVP 96\r\n";
    format!(
        "SIP/2.0 {code} Test\r\nVia: {}\r\nFrom: {}\r\nTo: {};tag={tag}\r\n\
        Call-ID: {}\r\nCSeq: 1 INVITE\r\nContact: <sip:remote@example.test>\r\n\
        Recv-Info: g.3gpp.ussd\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}",
        h("Via"),
        h("From"),
        h("To"),
        h("Call-ID"),
        sdp.len()
    )
}

fn request(invite: &str, seq: u32, method: &str, body: &str) -> String {
    let h = |name| header(invite, name);
    format!("{method} sip:user@example.test SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::2];branch=z9hG4bK{seq}\r\n\
        From: {};tag=peer\r\nTo: {}\r\nCall-ID: {}\r\nCSeq: {seq} {method}\r\nInfo-Package: g.3gpp.ussd\r\n\
        Content-Type: application/vnd.3gpp.ussd+xml\r\nContent-Length: {}\r\n\r\n{body}",
        h("To"), h("From"), h("Call-ID"), body.len())
}

fn connected() -> (Dialogs, Fake, String) {
    let (mut state, mut io) = registered();
    state.control(NOW, true, false, &[start(TOKEN)], &mut io);
    let invite = send(&mut io, "INVITE ");
    assert!(state.receive(NOW, &response(&invite, 200, "peer"), &mut io));
    send(&mut io, "ACK ");
    (state, io, invite)
}

#[test]
fn independent_sim_owners_even_with_same_cookie_and_token() {
    let (mut sim1, mut io1, invite1) = connected();
    let (mut sim2, mut io2, invite2) = connected();
    let info = request(&invite1, 1, "INFO", &xml::text("choose").unwrap());
    assert!(sim1.receive(NOW, &info, &mut io1));
    reply(&mut io1, 200);
    event(
        &mut io1,
        Event::Need {
            token: TOKEN,
            text: "choose".into(),
        },
    );
    assert_eq!(sim1.deadline_ms(), Some(NOW + 120_000));
    assert_eq!(sim2.deadline_ms(), Some(DEADLINE));
    sim2.reset(false, &mut io2);
    error(&mut io2, Reason::Lost);
    assert!(!sim2.receive(NOW, &response(&invite2, 200, "peer"), &mut io2));
    assert!(io2.output.is_empty());
    let command = Command::Reply {
        cookie: COOKIE,
        token: TOKEN,
        deadline_ms: DEADLINE,
        text: "Ж&<>",
    };
    sim1.control(NOW, true, true, &[command.encode().unwrap()], &mut io1);
    let info = send(&mut io1, "INFO ");
    let body = info.split_once("\r\n\r\n").unwrap().1;
    assert_eq!(header(&info, "Content-Length"), body.len().to_string());
    assert!(xml::read(body).unwrap() == Body::Text("Ж&<>".into()));
    let bye = request(&invite1, 2, "BYE", "");
    assert!(sim1.receive(NOW, &bye, &mut io1));
    let answer = reply(&mut io1, 200);
    event(
        &mut io1,
        Event::Result {
            token: TOKEN,
            text: String::new(),
        },
    );
    assert!(sim1.receive(NOW, &bye, &mut io1));
    assert!(reply(&mut io1, 200) == answer);
    assert!(io1.output.is_empty());
}

#[test]
fn cancel_dominates_a_batch_and_registration_loss_prevents_sending() {
    let (mut state, mut io) = registered();
    state.control(NOW, true, false, &[start(TOKEN), cancel(TOKEN)], &mut io);
    error(&mut io, Reason::Cancelled);
    for line in [
        start(TOKEN).replace("31000", "1000"),
        start(TOKEN).replace("31000", "32001"),
        start(TOKEN).replace("31000", "+2000"),
        format!(
            "start {COOKIE:016x} {TOKEN:016x} 30000 {}",
            "A".repeat(1025)
        ),
        format!("reply {COOKIE:016x} {TOKEN:016x} 30000 /w=="),
    ] {
        state.control(NOW, true, false, &[line], &mut io);
        error(&mut io, Reason::Failed);
    }
    io.now = Some(DEADLINE);
    state.control(NOW, true, false, &[start(TOKEN)], &mut io);
    error(&mut io, Reason::Failed);
    io.now = None;
    io.domain = "bad.domain\r\nInjected: no";
    state.control(NOW, true, false, &[start(TOKEN)], &mut io);
    error(&mut io, Reason::Failed);
    io.unavailable = true;
    state.control(NOW, true, false, &[start(TOKEN)], &mut io);
    error(&mut io, Reason::Failed);
    assert!(io.output.is_empty() && state.deadline_ms().is_none());
}

#[test]
fn uncertain_delivery_keeps_late_responses_but_never_redials() {
    let (mut state, mut io) = registered();
    io.fail_send = true;
    state.control(NOW, true, false, &[start(TOKEN), start(TOKEN)], &mut io);
    let invite = send(&mut io, "INVITE ");
    error(&mut io, Reason::Failed);
    assert!(io.output.is_empty());
    let provisional = response(&invite, 180, "peer");
    for _ in 0..2 {
        assert!(state.receive(NOW, &provisional, &mut io));
    }
    let packet = send(&mut io, "CANCEL ");
    assert_eq!(header(&packet, "Via"), header(&invite, "Via"));
    assert_eq!(header(&packet, "To"), header(&invite, "To"));
    assert_eq!(header(&packet, "Require"), "");
    assert!(io.output.is_empty());
    let final_response = response(&invite, 200, "peer");
    assert!(state.receive(NOW, &final_response, &mut io));
    let ack = send(&mut io, "ACK ");
    send(&mut io, "BYE ");
    assert!(state.receive(NOW, &final_response, &mut io));
    assert!(send(&mut io, "ACK ") == ack);
    assert!(io.output.is_empty());
    assert!(!state.receive(NOW + 32000, &final_response, &mut io));
}

#[test]
fn reply_rechecks_current_time_and_the_channel_after_building_info() {
    use a22x_ims_ussi::{Error, Registration};

    // The old registration snapshot can still exist after the worker
    // withdrew its write permission. It must not be used for cleanup.
    struct Closed<'a>(&'a mut Fake);
    impl Transport for Closed<'_> {
        fn registration(&self) -> Option<Registration<'_>> {
            self.0.registration()
        }
        fn usable(&self) -> bool {
            false
        }
        fn random(&mut self, bytes: &mut [u8]) -> Result<(), Error> {
            self.0.random(bytes)
        }
        fn send(&mut self, _: &str) -> Result<(), Error> {
            panic!("write to a withdrawn channel")
        }
        fn event(&mut self, notice: Event) {
            self.0.event(notice);
        }
    }

    for closed in [false, true] {
        let (mut state, mut io, invite) = connected();
        let prompt = request(&invite, 1, "INFO", &xml::text("choose").unwrap());
        assert!(state.receive(NOW, &prompt, &mut io));
        reply(&mut io, 200);
        event(
            &mut io,
            Event::Need {
                token: TOKEN,
                text: "choose".into(),
            },
        );
        let cmd = Command::Reply {
            cookie: COOKIE,
            token: TOKEN,
            deadline_ms: DEADLINE,
            text: "1",
        }
        .encode()
        .unwrap();
        if closed {
            state.control(NOW, true, false, &[cmd], &mut Closed(&mut io));
        } else {
            io.now = Some(DEADLINE);
            state.control(NOW, true, false, &[cmd], &mut io);
        }
        error(&mut io, Reason::Failed);
        if !closed {
            send(&mut io, "BYE ");
        }
        assert!(io.output.is_empty() && state.deadline_ms().is_none());
        state.reset(false, &mut io);
        assert!(io.output.is_empty());
    }
    let (mut state, mut io, _) = connected();
    state.reset(true, &mut Closed(&mut io));
    error(&mut io, Reason::Lost);
    state.reset(false, &mut io);
    assert!(io.output.is_empty() && state.deadline_ms().is_none());
}

#[test]
fn reply_failure_finishes_once_without_a_second_info() {
    let (mut state, mut io, invite) = connected();
    let prompt = request(&invite, 1, "INFO", &xml::text("question").unwrap());
    assert!(state.receive(NOW, &prompt, &mut io));
    reply(&mut io, 200);
    event(
        &mut io,
        Event::Need {
            token: TOKEN,
            text: "question".into(),
        },
    );
    io.fail_send = true;
    let cmd = Command::Reply {
        cookie: COOKIE,
        token: TOKEN,
        text: "reply",
        deadline_ms: DEADLINE,
    };
    state.control(NOW, true, false, &[cmd.encode().unwrap()], &mut io);
    send(&mut io, "INFO ");
    error(&mut io, Reason::Failed);
    send(&mut io, "BYE ");
    assert!(state.receive(NOW, &prompt, &mut io));
    reply(&mut io, 200);
    assert!(io.output.is_empty());
}

#[test]
fn only_original_route_and_port_on_negative_ack() {
    let (mut state, mut io) = registered();
    state.control(NOW, true, false, &[start(TOKEN)], &mut io);
    let invite = send(&mut io, "INVITE ");
    io.server = "new-agreement";
    io.port = 5071;
    let response = response(&invite, 404, "peer");
    assert!(state.receive(NOW, &response, &mut io));
    let ack = send(&mut io, "ACK ");
    for name in ["Via", "Route", "Security-Verify"] {
        assert_eq!(header(&ack, name), header(&invite, name));
    }
    assert_eq!(header(&ack, "Require"), "");
    error(&mut io, Reason::Unsupported);
    assert!(state.receive(NOW, &response, &mut io));
    assert!(send(&mut io, "ACK ") == ack);
    assert!(io.output.is_empty());
}

#[test]
fn retired_transactions_and_reply_caches_are_bounded() {
    let (mut state, mut io, invite) = connected();
    for seq in 1..=17 {
        assert!(state.receive(NOW, &request(&invite, seq, "OPTIONS", ""), &mut io));
        reply(&mut io, 405);
    }
    for (seq, code) in [(1, 500), (2, 405), (2_147_483_648, 400)] {
        assert!(state.receive(NOW, &request(&invite, seq, "OPTIONS", ""), &mut io));
        reply(&mut io, code);
    }
    for i in 1..=10 {
        let other = response(&invite, 200, &format!("fork{i}"));
        assert!(state.receive(NOW, &other, &mut io));
        send(&mut io, "ACK ");
        if i <= 8 {
            send(&mut io, "BYE ");
        }
        assert!(io.output.is_empty());
    }
    state.control(NOW, true, false, &[cancel(TOKEN)], &mut io);
    error(&mut io, Reason::Cancelled);
    send(&mut io, "BYE ");
    for token in 1..=8 {
        state.control(NOW, true, false, &[start(token)], &mut io);
        let current = send(&mut io, "INVITE ");
        assert!(state.receive(NOW, &response(&current, 400, "peer"), &mut io));
        send(&mut io, "ACK ");
        event(
            &mut io,
            Event::Error {
                token,
                reason: Reason::Failed,
            },
        );
    }
    assert!(!state.receive(NOW, &response(&invite, 200, "peer"), &mut io));
    assert!(io.output.is_empty());
}

#[test]
fn service_info_and_abort_recheck_the_last_write() {
    let mut reports = Vec::new();
    for elapsed in [4999, 5000, 5001] {
        for revoke in [false, true] {
            let (mut state, mut io, invite) = connected();
            let invalid = request(&invite, 1, "INFO", "<bad>");
            // receive's clock is sampled before building the error report.
            // The final send sees the later sample and the current permission.
            io.now = Some(NOW + elapsed);
            io.revoke_during_build = revoke;
            assert!(io.usable());
            assert!(state.receive(NOW, &invalid, &mut io));
            let accepted = reply(&mut io, 200);
            assert!(io.registration().is_some());
            assert_eq!(io.usable(), !revoke);
            let deadline = state.deadline_ms();
            let reason = if deadline.is_some() {
                let report = send(&mut io, "INFO ");
                assert_eq!(header(&report, "CSeq"), "2 INFO");
                assert!(report.ends_with(&xml::error(1).unwrap()));
                assert!(io.output.is_empty());
                Reason::Expired
            } else {
                Reason::Protocol
            };
            let end = NOW + elapsed.max(5000);
            io.now = Some(end);
            state.expire(end, &mut io);
            error(&mut io, reason);
            let bye = !io.output.is_empty();
            if bye {
                assert_eq!(header(&send(&mut io, "BYE "), "CSeq"), "3 BYE");
            }
            assert!(io.output.is_empty() && state.deadline_ms().is_none());
            // Duplicate delivery can replay the cached answer only.
            assert!(state.receive(end, &invalid, &mut io));
            assert_eq!(reply(&mut io, 200), accepted);
            state.expire(end, &mut io);
            state.reset(true, &mut io);
            assert!(io.output.is_empty());
            println!("service-info\t{elapsed}\t{revoke}\t200\t{deadline:?}\tinfo={}\t{reason:?}\tbye={bye}\t200", deadline.is_some());
            reports.push((elapsed, revoke, deadline, reason, bye));
        }
    }

    let mut cleanups = Vec::new();
    for confirmed in [false, true] {
        for revoke in [false, true] {
            let (mut state, mut io) = registered();
            state.control(NOW, true, false, &[start(TOKEN)], &mut io);
            let invite = send(&mut io, "INVITE ");
            let status = if confirmed { 200 } else { 180 };
            assert!(state.receive(NOW, &response(&invite, status, "peer"), &mut io));
            if confirmed {
                send(&mut io, "ACK ");
            }
            io.revoke_on_finish = revoke;
            assert!(io.usable());
            state.reset(true, &mut io);
            error(&mut io, Reason::Lost);
            assert!(io.registration().is_some());
            assert_eq!(io.usable(), !revoke);
            let cleanup = if io.output.is_empty() {
                None
            } else {
                let (method, seq) = if confirmed {
                    ("BYE ", "2 BYE")
                } else {
                    ("CANCEL ", "1 CANCEL")
                };
                assert_eq!(header(&send(&mut io, method), "CSeq"), seq);
                Some(seq)
            };
            state.reset(true, &mut io);
            state.reset(false, &mut io);
            assert!(io.output.is_empty() && state.deadline_ms().is_none());
            println!("abort\t{status}\t{revoke}\tLost\t{cleanup:?}");
            cleanups.push((confirmed, revoke, cleanup));
        }
    }

    assert_eq!(
        (reports, cleanups),
        (
            vec![
                (4999, false, Some(NOW + 5000), Reason::Expired, true),
                (4999, true, None, Reason::Protocol, false),
                (5000, false, None, Reason::Protocol, true),
                (5000, true, None, Reason::Protocol, false),
                (5001, false, None, Reason::Protocol, true),
                (5001, true, None, Reason::Protocol, false),
            ],
            vec![
                (false, false, Some("1 CANCEL")),
                (false, true, None),
                (true, false, Some("2 BYE")),
                (true, true, None),
            ]
        )
    );
}

#[test]
fn malformed_info_waits_five_seconds_and_peer_bye_wins() {
    let (mut state, mut io, invite) = connected();
    let invalid = request(&invite, 1, "INFO", "<bad>");
    assert!(state.receive(NOW, &invalid, &mut io));
    reply(&mut io, 200);
    let report = send(&mut io, "INFO ");
    assert!(report.ends_with(&xml::error(1).unwrap()));
    assert_eq!(state.timeout_ms(NOW, u64::MAX), 5000);
    assert!(state.receive(NOW + 4999, &request(&invite, 2, "BYE", ""), &mut io));
    reply(&mut io, 200);
    error(&mut io, Reason::Protocol);
    state.expire(NOW + 5000, &mut io);
    assert!(io.output.is_empty());
}

#[test]
fn message_identity_and_deadline_checks_precede_any_result() {
    let (mut state, mut io, invite) = connected();
    let bye = request(&invite, 1, "BYE", &xml::text("success").unwrap());
    assert!(!state.receive(
        NOW,
        &bye.replace(header(&invite, "Call-ID"), "other"),
        &mut io
    ));
    assert!(state.receive(DEADLINE, &bye, &mut io));
    error(&mut io, Reason::Expired);
    send(&mut io, "BYE ");
    reply(&mut io, 481);
    assert!(io.output.is_empty());
    let (mut state, mut io, invite) = connected();
    let malformed =
        request(&invite, 1, "BYE", "bad").replace("Content-Length: 3", "Content-Length: 9");
    assert!(state.receive(NOW, &malformed, &mut io));
    reply(&mut io, 200);
    error(&mut io, Reason::Protocol);
    assert!(io.output.is_empty());
}

#[test]
fn wire_event_and_command_contracts() {
    let mut events = Vec::new();
    wire::offline(&[start(TOKEN), "bad".into(), cancel(TOKEN)], |e| {
        events.push(e)
    });
    assert_eq!(events.len(), 2);
    for v in events {
        assert!(
            v == Event::Error {
                token: TOKEN,
                reason: Reason::Lost
            }
        );
    }
    for text in ["A", "AB", "ABC", "Київ", "😀🦀", &"🙂".repeat(512)] {
        let need = Event::Need {
            token: u64::MAX,
            text: text.into(),
        };
        assert!(Event::decode(&need.encode()).unwrap() == need);
        assert!(Event::decode(&need.encode()[5..]).unwrap() == need);
    }
    for reason in [
        Reason::Busy,
        Reason::Lost,
        Reason::Protocol,
        Reason::Failed,
        Reason::Expired,
        Reason::Cancelled,
        Reason::Unsupported,
        Reason::Network(1),
        Reason::Network(2),
        Reason::Network(3),
        Reason::Network(4),
    ] {
        let e = Event::Error { token: 0, reason };
        assert!(Event::decode(&e.encode()).unwrap() == e);
    }
    assert_eq!(wire::token(&start(TOKEN)), Some(TOKEN));
    assert_eq!(
        wire::event_token(&format!("ussi {TOKEN:016x} need ??")),
        Some(TOKEN)
    );
    assert_eq!(
        wire::event_token("ussi ready 0000000000000000 online"),
        None
    );
    assert_eq!(
        wire::event_token(&format!("{TOKEN:016x} need extra words")),
        None
    );
    assert!(wire::token("start 0000000000000000 000000000000000F").is_none());
    for payload in [
        "-",
        "====",
        "AA==",
        "/w==",
        "@@@@",
        "AA==QQ==",
        "AA=",
        "Q Q==",
        &"A".repeat(2736),
    ] {
        assert!(Event::decode(&format!("{TOKEN:016x} need {payload}")).is_err());
    }
    assert!(wire::valid_dial(&format!("#{}#", "2".repeat(180))));
    assert!(!wire::valid_dial(&format!("*{}#", "2".repeat(181))));
    assert!(!wire::valid_dial("12#"));
    assert!(!wire::valid_dial("##"));
    assert!(wire::valid_text(&"🦀".repeat(182)));
    assert!(!wire::valid_text(&"🦀".repeat(183)));
    assert!(Command::Reply {
        cookie: COOKIE,
        token: TOKEN,
        deadline_ms: DEADLINE,
        text: "bad\r"
    }
    .encode()
    .is_err());
}

#[test]
fn offline_worker_default_transport() {
    struct Offline(usize);
    impl Transport for Offline {
        fn event(&mut self, event: Event) {
            assert!(
                event
                    == Event::Error {
                        token: TOKEN,
                        reason: Reason::Lost
                    }
            );
            self.0 += 1;
        }
    }
    let mut io = Offline(0);
    Dialogs::default().control(NOW, false, false, &[start(TOKEN)], &mut io);
    assert_eq!(io.0, 1);
}

#[test]
fn xml_document_and_binary_length_bounds() {
    let doc = |text: &str| format!("<ussd-data><ussd-string>{text}</ussd-string></ussd-data>");
    let count = 8192 - doc("").len() - "<!-- -->".len();
    let exact = format!("<!-- {}-->{}", "a".repeat(count), doc(""));
    assert_eq!(exact.len(), 8192);
    assert!(xml::read(&exact).unwrap() == Body::Text(String::new()));
    assert!(xml::read(&format!("{exact} ")).is_err());
    assert!(xml::read(&doc(&"🦀".repeat(512))).is_ok());
    assert!(xml::read(&doc(&"🦀".repeat(513))).is_err());
    assert!(
        xml::read(&doc("<![CDATA[<]]>a&amp;<!-- split -->b")).unwrap() == Body::Text("<a&b".into())
    );
    assert!(xml::read(&doc("<x/>")).is_err());
    assert!(
        xml::read("<ussd-data><error-code>+4</error-code></ussd-data>").unwrap() == Body::Error(4)
    );
}

#[test]
fn repeated_call_id_never_replaces_a_retired_dialog() {
    let (mut state, mut io) = registered();
    state.control(NOW, true, false, &[start(1)], &mut io);
    let first = send(&mut io, "INVITE ");
    state.control(NOW, true, false, &[cancel(1)], &mut io);
    event(
        &mut io,
        Event::Error {
            token: 1,
            reason: Reason::Cancelled,
        },
    );
    // Reset only the synthetic entropy counter.
    let mut repeated = Fake::default();
    state.control(NOW, true, false, &[start(TOKEN)], &mut repeated);
    error(&mut repeated, Reason::Failed);
    assert!(repeated.output.is_empty());
    assert!(state.receive(NOW, &response(&first, 180, "peer"), &mut repeated));
    send(&mut repeated, "CANCEL ");
    assert!(repeated.output.is_empty());
}

/// Bounded host workload for a release build, including the synthetic
/// transport, message construction, validation, and all test assertions.
#[cfg(all(not(debug_assertions), target_arch = "x86_64"))]
#[test]
fn release_workload() {
    let started = std::time::Instant::now();
    for _ in 0..4096 {
        let (mut state, mut io, invite) = connected();
        let info = request(&invite, 1, "INFO", &xml::text("choose").unwrap());
        assert!(state.receive(NOW, &info, &mut io));
        reply(&mut io, 200);
        event(
            &mut io,
            Event::Need {
                token: TOKEN,
                text: "choose".into(),
            },
        );
        let cmd = Command::Reply {
            cookie: COOKIE,
            token: TOKEN,
            deadline_ms: DEADLINE,
            text: "2",
        };
        state.control(NOW, true, false, &[cmd.encode().unwrap()], &mut io);
        send(&mut io, "INFO ");
        assert!(state.receive(
            NOW,
            &request(&invite, 2, "BYE", &xml::text("done").unwrap()),
            &mut io
        ));
        reply(&mut io, 200);
        event(
            &mut io,
            Event::Result {
                token: TOKEN,
                text: "done".into(),
            },
        );
        assert!(io.output.is_empty());
    }
    eprintln!(
        "synthetic_exchanges=4096 wall_us={} dialogs_inline_bytes={}",
        started.elapsed().as_micros(),
        std::mem::size_of::<Dialogs>()
    );
}

#[test]
fn operator_policy_only_advertises_an_unambiguous_registration() {
    let (mut state, mut io) = registered();
    state.control(NOW, true, false, &[start(TOKEN)], &mut io);
    send(&mut io, "INVITE ");
    let table = [
        ("alpha", "online"),
        ("beta", "exempt"),
        ("other", "unknown"),
    ];
    state.register_home(None, &table, &mut io).unwrap();
    error(&mut io, Reason::Lost);
    for home in ["none", "other"] {
        state.register_home(Some(home), &table, &mut io).unwrap();
    }
    state
        .register_home(
            Some("alpha"),
            &[("alpha", "online"), ("alpha", "exempt")],
            &mut io,
        )
        .unwrap();
    assert!(io.output.is_empty());
    state.register_home(Some("beta"), &table, &mut io).unwrap();
    let (_, line) = io.output.pop_front().unwrap();
    assert!(matches!(
        Event::decode(&line),
        Ok(Event::Ready {
            mode: Mode::Exempt,
            ..
        })
    ));
    state.control(NOW, true, false, &[start(TOKEN)], &mut io);
    error(&mut io, Reason::Lost);
    assert!(io.output.is_empty());
}
