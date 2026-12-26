//! One line against a made-up network. Every number here is invented.
use a22x_ims_core::{body, header};
use a22x_ims_sms::{
    engine::{Engine, Event, Outcome, Transport},
    message::{centre, Registration},
    rp,
    submit::{Act, Line, Path},
    CONTENT_TYPE,
};

const S: u64 = 1_000_000_000;
const SC: [u8; 7] = [0x91, 0x94, 0x71, 0x00, 0x00, 0x00, 0xf0];
const SUBMIT: [u8; 12] = [0x01, 0, 4, 0x81, 0x21, 0x43, 0, 0, 1, 0xff, 0x80, 0xc3];
const DELIVER: [u8; 6] = [0x04, 0x0b, 0x91, 0xff, 0x80, 0x00];

#[derive(Default)]
struct Net {
    sent: Vec<String>,
    answers: Vec<String>,
    next: Option<Outcome>,
    offline: bool,
    count: u8,
}
impl Transport for Net {
    fn registration(&self) -> Option<Registration<'_>> {
        (!self.offline).then_some(Registration {
            identity: "sip:me@ims.example",
            me: "2001:db8::1",
            domain: "ims.example",
            pcscf: "2001:db8::2",
            server: "ipsec-3gpp;alg=x",
            port: 5062,
            proxy_port: 5064,
            routes: &[],
        })
    }
    fn random(&mut self, bytes: &mut [u8]) -> bool {
        self.count += 1;
        bytes.fill(self.count);
        true
    }
    fn send(&mut self, text: &str) -> Outcome {
        let outcome = self.next.unwrap_or(Outcome::Written);
        if outcome != Outcome::NotWritten {
            self.sent.push(text.into());
        }
        outcome
    }
    fn answer(&mut self, text: &str) -> Outcome {
        let outcome = self.next.unwrap_or(Outcome::Written);
        if outcome != Outcome::NotWritten {
            self.answers.push(text.into());
        }
        outcome
    }
}

fn line() -> Engine {
    let mut e = Engine::default();
    let line = Line {
        profile_enabled: true,
        registered_smsip: true,
    };
    e.set_line(true, line);
    e
}

fn from_network(id: &str, extra: &str, rp: &[u8]) -> String {
    format!(
        "MESSAGE sip:me@h SIP/2.0\r\nVia: SIP/2.0/UDP p;branch=z9hG4bK{id}\r\n\
         Via: SIP/2.0/UDP gw;branch=z9hG4bKgw\r\nFrom: <sip:from@h>;tag=1\r\nTo: <sip:me@h>\r\n\
         Call-ID: {id}\r\nCSeq: 1 MESSAGE\r\nP-Asserted-Identity: <sip:gw@ims.example>\r\n{extra}\
         Content-Type: {CONTENT_TYPE}\r\nContent-Length: {}\r\n\r\n{}",
        2 * rp.len(),
        body::hex(rp)
    )
}

fn data(reference: u8) -> Vec<u8> {
    let mut out = vec![1, reference, SC.len() as u8];
    out.extend(SC);
    out.extend([0, DELIVER.len() as u8]);
    out.extend(DELIVER);
    out
}

fn reply(request: &str, code: u16) -> String {
    format!(
        "SIP/2.0 {code} X\r\nVia: {}\r\nCall-ID: {}\r\nCSeq: 1 MESSAGE\r\n\r\n",
        header(request, "Via"),
        header(request, "Call-ID")
    )
}

fn rp_of(message: &str) -> Vec<u8> {
    body::octets(message.split_once("\r\n\r\n").unwrap().1).unwrap()
}

fn act(out: &mut Vec<Event>) -> Option<(u64, Act)> {
    let mut all = out.drain(..).map(|e| match e {
        Event::Settled { serial, act, .. } => (serial, act),
        _ => panic!("arrival"),
    });
    let first = all.next();
    assert!(all.next().is_none());
    first
}

#[test]
fn an_sms_is_acknowledged_only_after_it_was_stored() {
    let (mut e, mut net, mut out) = (line(), Net::default(), vec![]);
    let packet = from_network("a", "", &data(7));
    assert!(e.packet(0, &packet, &mut net, &mut out));
    let answer = net.answers.pop().unwrap();
    assert!(answer.starts_with("SIP/2.0 200 OK\r\nVia: SIP/2.0/UDP p;"));
    assert_eq!(answer.matches("Via: ").count(), 2);
    assert!(header(&answer, "To").contains(";tag="));
    assert!(net.sent.is_empty());
    let Some(Event::Arrived { token, frame }) = out.pop() else {
        panic!()
    };
    assert_eq!(&frame[7..], [&SC[..], &DELIVER].concat());
    // Time alone, or another token, says nothing to the network.
    e.tick(5 * S, &mut net, &mut out);
    e.stored(5 * S, token + 1, true, &mut net);
    assert!(net.sent.is_empty());
    e.stored(5 * S, token, true, &mut net);
    e.stored(5 * S, token, true, &mut net);
    assert_eq!(net.sent.len(), 1);
    let ack = net.sent[0].clone();
    assert!(ack.starts_with("MESSAGE sip:gw@ims.example SIP/2.0\r\n"));
    assert_eq!(header(&ack, "In-Reply-To"), "a");
    assert_eq!(rp_of(&ack), rp::ack(7));
    // A lost datagram is repeated as the same transaction, until the answer.
    e.tick(5 * S + S / 2, &mut net, &mut out);
    assert_eq!(net.sent.pop().unwrap(), ack);
    e.packet(6 * S, &reply(&ack, 202), &mut net, &mut out);
    let before = net.sent.len();
    e.tick(30 * S, &mut net, &mut out);
    assert_eq!((net.sent.len(), e.deadline_ns()), (before, None));
}

#[test]
fn what_was_not_stored_stays_with_the_network() {
    let (mut e, mut net, mut out) = (line(), Net::default(), vec![]);
    for (id, answer) in [("a", Some(false)), ("b", None)] {
        e.packet(0, &from_network(id, "", &data(1)), &mut net, &mut out);
        let Some(Event::Arrived { token, .. }) = out.pop() else {
            panic!()
        };
        if let Some(saved) = answer {
            e.stored(1, token, saved, &mut net);
        }
        e.tick(60 * S, &mut net, &mut out);
        // Too late: the network has already given up on this one.
        e.stored(61 * S, token, true, &mut net);
        assert!(net.sent.is_empty() && e.deadline_ns().is_none());
    }
}

#[test]
fn a_repeated_request_gets_its_answer_and_a_new_one_is_asked_again() {
    let (mut e, mut net, mut out) = (line(), Net::default(), vec![]);
    let packet = from_network("a", "", &data(7));
    e.packet(0, &packet, &mut net, &mut out);
    e.packet(1, &packet, &mut net, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(net.answers[0], net.answers[1]);
    // Another transaction with the same SMS: the inbox knows it.
    e.packet(2, &from_network("b", "", &data(8)), &mut net, &mut out);
    assert_eq!(out.len(), 2);
    // An answer which did not leave takes nothing over.
    net.next = Some(Outcome::NotWritten);
    e.packet(3, &from_network("c", "", &data(9)), &mut net, &mut out);
    assert_eq!(out.len(), 2);
    net.next = None;
    e.packet(4, &from_network("c", "", &data(9)), &mut net, &mut out);
    assert_eq!(out.len(), 3);
}

#[test]
fn a_report_which_the_transport_refused_is_tried_again() {
    let (mut e, mut net, mut out) = (line(), Net::default(), vec![]);
    e.packet(0, &from_network("a", "", &data(7)), &mut net, &mut out);
    let Some(Event::Arrived { token, .. }) = out.pop() else {
        panic!()
    };
    net.offline = true;
    e.stored(S, token, true, &mut net);
    e.tick(3 * S, &mut net, &mut out);
    assert!(net.sent.is_empty());
    net.offline = false;
    e.tick(5 * S, &mut net, &mut out);
    assert_eq!(net.sent.len(), 1);
}

#[test]
fn a_line_which_never_offered_sms_leaves_the_request_to_the_others() {
    let (mut net, mut out) = (Net::default(), vec![]);
    let packet = from_network("a", "", &data(7));
    assert!(!Engine::default().packet(0, &packet, &mut net, &mut out));
    let mut e = line();
    for other in [
        packet.replace(CONTENT_TYPE, "text/plain"),
        packet.replacen("MESSAGE", "INVITE", 1),
        "SIP/2.0 200 OK\r\nCSeq: 1 INVITE\r\n\r\n".into(),
    ] {
        assert!(!e.packet(0, &other, &mut net, &mut out));
    }
    assert!(net.answers.is_empty() && out.is_empty());
    // Broken contents are refused aloud and never reach the inbox.
    let cut = packet.replace(&body::hex(&DELIVER), "04");
    let own = from_network("d", "", &rp::ack(1));
    for bad in [cut, own] {
        assert!(e.packet(0, &bad, &mut net, &mut out));
        assert!(net.answers.pop().unwrap().starts_with("SIP/2.0 400 "));
    }
    assert!(out.is_empty());
}

#[test]
fn a_full_line_refuses_before_it_takes_anything() {
    let (mut e, mut net, mut out) = (line(), Net::default(), vec![]);
    for n in 0..9 {
        let packet = from_network(&n.to_string(), "", &data(n));
        e.packet(0, &packet, &mut net, &mut out);
    }
    assert_eq!(out.len(), 8);
    assert!(net.answers[8].starts_with("SIP/2.0 480 "));
}

fn send(e: &mut Engine, net: &mut Net, out: &mut Vec<Event>) {
    e.submit(0, 5, &SC, &SUBMIT, net, out);
}

#[test]
fn one_part_goes_once_and_ends_with_the_word_of_the_centre() {
    let (mut e, mut net, mut out) = (line(), Net::default(), vec![]);
    send(&mut e, &mut net, &mut out);
    let request = net.sent[0].clone();
    assert!(request.starts_with("MESSAGE sip:+49170000000@ims.example;user=phone SIP/2.0\r\n"));
    assert_eq!(header(&request, "Request-Disposition"), "no-fork");
    let sent = rp_of(&request);
    // One reference in both layers, and the rest as it was written.
    assert_eq!(sent[1], sent[SC.len() + 6]);
    assert_eq!(&sent[SC.len() + 7..], &SUBMIT[2..]);
    // The same transaction again is no second message.
    e.tick(S / 2, &mut net, &mut out);
    e.tick(2 * S, &mut net, &mut out);
    assert!(net.sent.len() == 3 && net.sent.iter().all(|s| *s == request));
    e.packet(3 * S, &reply(&request, 202), &mut net, &mut out);
    e.tick(20 * S, &mut net, &mut out);
    assert!(out.is_empty() && net.sent.len() == 3);
    // Reports for something else change nothing.
    for (extra, reference) in [
        ("", sent[1].wrapping_add(1)),
        ("In-Reply-To: x\r\n", sent[1]),
    ] {
        let id = format!("n{reference}");
        e.packet(
            21 * S,
            &from_network(&id, extra, &[3, reference]),
            &mut net,
            &mut out,
        );
        assert!(out.is_empty());
    }
    let ours = format!("In-Reply-To: {}\r\n", header(&request, "Call-ID"));
    e.packet(
        22 * S,
        &from_network("y", &ours, &[3, sent[1]]),
        &mut net,
        &mut out,
    );
    assert_eq!(act(&mut out), Some((5, Act::Done)));
    // The next one has the next reference.
    send(&mut e, &mut net, &mut out);
    assert_eq!(rp_of(net.sent.last().unwrap())[1], sent[1].wrapping_add(1));
}

#[test]
fn the_other_path_is_open_only_with_a_proof() {
    let (mut net, mut out) = (Net::default(), vec![]);
    let mut run = |step: &dyn Fn(&mut Engine, &mut Net, &mut Vec<Event>)| {
        let mut e = line();
        send(&mut e, &mut net, &mut out);
        step(&mut e, &mut net, &mut out);
        let result = act(&mut out).map(|(_, a)| a);
        // Nothing of this part can come afterwards.
        e.tick(500 * S, &mut net, &mut out);
        e.close(&mut out);
        assert!(result.is_none() || out.is_empty());
        out.clear();
        result
    };
    for (code, expected) in [
        (403, Act::FallbackNas),
        (404, Act::FallbackNas),
        (408, Act::Unknown),
        (500, Act::Unknown),
        (503, Act::Unknown),
    ] {
        let got = run(&|e, net, out| {
            let r = reply(net.sent.last().unwrap(), code);
            e.packet(S, &r, net, out);
        });
        assert_eq!(got, Some(expected), "{code}");
    }
    assert_eq!(
        run(&|e, net, out| e.tick(32 * S, net, out)),
        Some(Act::Unknown)
    );
    assert_eq!(run(&|e, _, out| e.close(out)), Some(Act::Unknown));
    assert_eq!(
        run(&|e, net, out| {
            let ok = reply(net.sent.last().unwrap(), 200);
            e.packet(S, &ok, net, out);
            e.tick(32 * S, net, out);
            assert!(out.is_empty());
            e.tick(46 * S, net, out);
        }),
        Some(Act::Unknown)
    );
    assert_eq!(
        run(&|e, net, out| {
            let reference = rp_of(net.sent.last().unwrap())[1];
            e.packet(S, &from_network("e", "", &[5, reference, 1, 38]), net, out);
        }),
        Some(Act::FallbackNas)
    );
}

#[test]
fn nothing_leaves_without_a_ready_line_a_known_centre_and_a_free_place() {
    let refused = |e: &mut Engine, net: &mut Net, sc: &[u8], tpdu: &[u8]| {
        let (mut out, before) = (vec![], net.sent.len());
        e.submit(0, 9, sc, tpdu, net, &mut out);
        assert_eq!(net.sent.len(), before);
        assert_eq!(act(&mut out), Some((9, Act::FallbackNas)));
    };
    let mut net = Net::default();
    refused(&mut Engine::default(), &mut net, &SC, &SUBMIT);
    let mut e = line();
    // The registrar did not keep the tag.
    let line = Line {
        profile_enabled: true,
        registered_smsip: false,
    };
    e.set_line(true, line);
    assert_eq!(e.path(), Path::Nas);
    refused(&mut e, &mut net, &SC, &SUBMIT);
    let mut e = self::line();
    refused(&mut e, &mut net, &[0x81, 0x21, 0x43], &SUBMIT);
    refused(&mut e, &mut net, &SC, &DELIVER);
    net.offline = true;
    refused(&mut e, &mut net, &SC, &SUBMIT);
    net.offline = false;
    net.next = Some(Outcome::NotWritten);
    refused(&mut e, &mut net, &SC, &SUBMIT);
    // An uncertain write is a possible message.
    net.next = Some(Outcome::Unknown);
    let mut out = vec![];
    send(&mut e, &mut net, &mut out);
    assert_eq!(act(&mut out), Some((5, Act::Unknown)));
    net.next = None;
    send(&mut e, &mut net, &mut out);
    refused(&mut e, &mut net, &SC, &SUBMIT);
}

#[test]
fn a_long_request_names_a_stream_and_is_not_repeated() {
    let (mut e, mut net, mut out) = (line(), Net::default(), vec![]);
    let gateway = format!("sip:{}@ims.example", "g".repeat(400));
    let id = "c".repeat(700);
    let packet = from_network("a", "", &data(7))
        .replace("sip:gw@ims.example", &gateway)
        .replace("Call-ID: a", &format!("Call-ID: {id}"));
    e.packet(0, &packet, &mut net, &mut out);
    let Some(Event::Arrived { token, .. }) = out.pop() else {
        panic!()
    };
    e.stored(0, token, true, &mut net);
    assert!(header(&net.sent[0], "Via").starts_with("SIP/2.0/TCP "));
    e.tick(20 * S, &mut net, &mut out);
    assert_eq!(net.sent.len(), 1);
}

#[test]
fn the_centre_is_one_public_identity_or_none() {
    let of = |a: &[u8]| centre(a, "ims.example");
    assert_eq!(of(&SC).unwrap(), "sip:+49170000000@ims.example;user=phone");
    for bad in [
        &[][..],
        &[0x91],
        &[0x81, 0x21, 0x43, 0x65],
        &[0x91, 0x21],
        &[0x91, 0x2a, 0x43, 0x65],
        &[0x91, 0x21, 0xf3, 0x65],
        &[0xd0, 0x21, 0x43, 0x65],
    ] {
        assert_eq!(of(bad), None);
    }
    assert_eq!(centre(&SC, "bad domain"), None);
}
