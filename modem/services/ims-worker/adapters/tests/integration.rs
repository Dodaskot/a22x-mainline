use a22x_ims_adapters::{
    confirmation, control_plan, cp, incoming, incoming_sdp, multi, outgoing as mo, packet,
    reg_event, sip, ussi, voice,
    worker::{
        marker::{Bound, Store},
        registration::{Action, Loss},
        service::{Intent, Service, Voice},
        session::{Network, Session},
        wire::Commands,
        Binding, Clock, Error, Slot, SECOND,
    },
    Engines, Response,
};
use std::io;
use std::net::Ipv6Addr;
struct Memory;
impl Store for Memory {
    fn load(&self, _: Slot, _: u64) -> io::Result<Bound> {
        Ok(Bound::Clear)
    }
    fn write(&mut self, _: Slot, _: u64, _: Bound) -> io::Result<()> {
        Ok(())
    }
}
const LOCAL: &str = "2001:db8::1";
const PEER: &str = "2001:db8::2";
const CONTACT: &str = "<sip:test@[2001:db8::1]:5080>";
const AOR: &str = "sip:test@ims.invalid";
fn stamp(ns: u64) -> Clock {
    Clock {
        boot_ns: ns,
        mono_ns: ns,
    }
}
struct Io {
    owner: Binding,
    lines: Vec<String>,
    sent: usize,
}
impl reg_event::Transport for Io {
    fn binding(&self) -> Binding {
        self.owner
    }
    fn endpoint(&self) -> reg_event::Endpoint<'_> {
        reg_event::Endpoint {
            me: LOCAL,
            ps: 5080,
            routes: &[],
            server: "",
        }
    }
    fn entropy(&mut self, dest: &mut [u8]) -> Result<(), Error> {
        dest.fill(8);
        Ok(())
    }
    fn send(&mut self, packet: &str) -> Result<(), Error> {
        assert!(packet.starts_with("SUBSCRIBE "));
        self.sent += 1;
        Ok(())
    }
    fn answer(&mut self, _: &str) -> Result<(), Error> {
        Ok(())
    }
}
impl ussi::Transport for Io {
    fn event(&mut self, event: ussi::wire::Event) {
        self.lines.push(event.encode())
    }
}
impl multi::Control for Io {
    fn random(&mut self) -> u64 {
        8
    }
    fn answer_sdp(&mut self, me: Ipv6Addr, id: u64, offer: &str) -> Result<String, Error> {
        voice::answer_sdp(me, id, offer)
    }
    fn send(&mut self, _: &str) -> multi::Delivery {
        self.sent += 1;
        multi::Delivery::Sent
    }
    fn answer(&mut self, _: &str) -> multi::Delivery {
        multi::Delivery::Sent
    }
    fn replay(&mut self, _: &str) -> multi::Delivery {
        multi::Delivery::Sent
    }
    fn acquire(&mut self, _: multi::Media<'_>) -> bool {
        true
    }
    fn release(&mut self) -> bool {
        true
    }
    fn clear_call_list(&mut self) {}
    fn line(&mut self, line: &str) {
        self.lines.push(line.into())
    }
    fn idle_request(&mut self, _: &str) {}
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
fn registration(start: &str, seq: u32, fields: &str) -> String {
    format!("{start}\r\nVia: SIP/2.0/UDP [{LOCAL}]:5080;branch=z9hG4bK{seq}\r\nCall-ID: register@ims.invalid\r\nCSeq: {seq} REGISTER\r\n{fields}Content-Length: 0\r\n\r\n")
}
fn envelope(path: u64, message: &str) -> Response<'_> {
    Response {
        path,
        message,
        peer: PEER.parse().unwrap(),
        contact: CONTACT,
        desired: Some(3600),
    }
}
fn start(slot: Slot) -> (Service<Memory>, Engines, Io) {
    let owner = Binding {
        slot,
        generation: 5,
    };
    let now = stamp(0);
    let mut service = Service::new(owner, now, Memory).unwrap();
    let mut engines = Engines::new(owner).unwrap();
    let mut io = Io {
        owner,
        lines: vec![],
        sent: 0,
    };
    let mut out = Vec::new();
    service
        .sample(
            owner,
            now,
            Network {
                lte: true,
                session: Session::new(LOCAL.parse().unwrap(), PEER.parse().unwrap(), None),
            },
        )
        .unwrap();
    service.tick(owner, now, &mut out).unwrap();
    let action = match out.last() {
        Some(Intent::Registration(a)) => a,
        _ => panic!(),
    };
    let id = service.registration().pending().unwrap();
    let offer = |n| {
        registration(
            "REGISTER sip:ims.invalid SIP/2.0",
            n,
            &format!("Contact: {CONTACT}\r\nExpires: 7200\r\n"),
        )
    };
    assert!(matches!(
        engines.begin(action, 0, &[1], &offer(1)),
        Ok(sip::Step::Send { path: 1, .. })
    ));
    let challenge = registration("SIP/2.0 401 Challenge", 1, "");
    assert!(matches!(
        engines.observe(id, 0, envelope(1, &challenge)),
        Ok((sip::Step::Challenge, None))
    ));
    assert!(matches!(
        engines.protected(id, 0, 2, &offer(2)),
        Ok(sip::Step::Send { path: 2, .. })
    ));
    let success = registration(
        "SIP/2.0 200 OK",
        2,
        &format!("P-Associated-URI: <{AOR}>\r\nContact: {CONTACT};expires=600\r\n"),
    );
    let (step, result) = engines.observe(id, 0, envelope(2, &success)).unwrap();
    assert_eq!(
        step,
        sip::Step::Accepted {
            lifetime: 600,
            path: 2
        }
    );
    out.clear();
    service
        .complete(id, now, result.unwrap(), &mut out)
        .unwrap();
    assert!(matches!(
        out.as_slice(),
        [
            Intent::Registration(Action::Subscribe { .. }),
            Intent::Registration(Action::Confirm { .. })
        ]
    ));
    assert!(!service.registration().online());
    assert!(engines.subscription_tick(id.serial, 0, &mut io).unwrap());
    assert_eq!(io.sent, 1);
    let Intent::Registration(confirm) = &out[1] else {
        unreachable!()
    };
    assert!(control_plan(confirm, 0).unwrap().is_some());
    let mut report = cp::Report {
        receipts: Box::new([None; cp::MAX_STEPS]),
        failure: None,
    };
    let ticket = service.registration().pending().unwrap();
    report.receipts[0] = Some(cp::Receipt {
        token: cp::Token { serial: 3, step: 2 },
        command: cp::Command::Registration,
        verdict: cp::Verdict::Accepted,
    });

    assert!(matches!(
        confirmation(owner, ticket, 4, &report),
        Err(Error::Stale)
    ));
    service
        .complete(
            ticket,
            now,
            confirmation(owner, ticket, 3, &report).unwrap(),
            &mut out,
        )
        .unwrap();
    assert!(service.registration().usable());
    assert!(engines.rejected(Some(Loss::Rejected), AOR));
    assert!(!engines.rejected(None, AOR));
    assert!(!engines.rejected(Some(Loss::Rejected), "sip:other@ims.invalid"));
    (service, engines, io)
}
fn commands(s: &mut Service<Memory>, text: &str) -> Vec<Intent> {
    let mut q = Commands::default();
    q.feed(text.as_bytes()).unwrap();
    let mut out = Vec::new();
    s.commands(s.registration().owner(), stamp(0), q.take(), &mut out)
        .unwrap();
    out
}

#[test]
fn registration_and_ussi_ownership() {
    for slot in Slot::ALL {
        let (mut service, mut engines, mut io) = start(slot);
        let epoch = service.registration().epoch();
        engines
            .registered(epoch, 9, Some(ussi::wire::Mode::Online), &mut io)
            .unwrap();
        assert_eq!(io.lines, ["ussi ready 0000000000000009 online"]);
        let mut out = Vec::new();
        service
            .ussi_report(io.owner, epoch, &io.lines[0], &mut out)
            .unwrap();
        let cmd = ussi::wire::Command::Start {
            cookie: 9,
            token: 5,
            deadline_ms: 5000,
            text: "*99#",
        }
        .encode()
        .unwrap();
        let cancel = ussi::wire::Command::Cancel {
            cookie: 9,
            token: 5,
        }
        .encode()
        .unwrap();
        let batch = commands(&mut service, &format!("{cmd}\n{cancel}\n"));
        assert_eq!(batch.len(), 1);
        engines.ussi(0, &batch[0], &mut io).unwrap();
        assert_eq!(io.lines[1], "ussi 0000000000000005 cancelled -");
        assert_eq!(io.sent, 1);
        assert!(engines.deadline_ns(true).is_some());
        engines.close(epoch, &mut io).unwrap();
        assert_eq!(engines.ussi(0, &batch[0], &mut io), Err(Error::Stale));
        assert!(engines.deadline_ns(true).is_none());
    }
}

fn dial(service: &mut Service<Memory>) -> (mo::Outgoing, String) {
    let owner = service.registration().owner();
    let actions = commands(service, "multi enable\ncall @10 +12025550123\n");
    assert!(matches!(
        actions.last(),
        Some(Intent::Voice {
            serial: 1,
            action: Voice::Dial { multi: true, .. }
        })
    ));
    let (mut call, first) =
        voice::outgoing(0, Some("+12025550123"), sip::VoicePolicy::default(), true);
    assert!(first.is_empty());
    let session = mo::Session {
        me: LOCAL.parse().unwrap(),
        pcscf: PEER.parse().unwrap(),
        port: 5080,
        proxy_port: 5081,
        routes: vec![],
        identity: AOR.into(),
        contact: CONTACT.into(),
        server: "synthetic".into(),
        pani: None,
        rtp_port: cp::RTP,
        sdp_id: 1,
        call_id: 4,
        from_tag: 5,
        fresh_branch: || 7,
    };
    call.observe(0, mo::Event::Ready(session)).unwrap();
    call.observe(SECOND, mo::Event::Tick).unwrap();
    let ready = voice::prepared(service, owner, 1, &mut call, SECOND, true).unwrap();
    let mo::Intent::Send(invite) = &ready[0] else {
        panic!()
    };
    let offer = invite.split_once("\r\n\r\n").unwrap().1;
    let answer = voice::answer_sdp(PEER.parse().unwrap(), 10, offer).unwrap();
    let packet=format!("SIP/2.0 200 OK\r\nVia: {}\r\nFrom: {}\r\nTo: {};tag=remote\r\nCall-ID: {}\r\nCSeq: 1 INVITE\r\nContact: <sip:remote@[{PEER}]:5081>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{answer}",
        sip::header(invite,"Via"),sip::header(invite,"From"),sip::header(invite,"To"),sip::header(invite,"Call-ID"),answer.len());
    (call, packet)
}

#[test]
fn single_to_multi_handoff_preserves_controller_key() {
    for slot in Slot::ALL {
        let (mut service, _, mut io) = start(slot);
        let (mut call, packet) = dial(&mut service);
        let mut routes = Vec::new();
        let response = packet::response(&packet, &mut routes).unwrap();
        let actions = call.observe(SECOND, mo::Event::Response(response)).unwrap();
        assert!(actions
            .iter()
            .any(|a| matches!(a, mo::Intent::StartMedia { .. })));
        let actions = call.observe(SECOND, mo::Event::MediaStarted(true)).unwrap();
        let config = multi::Config {
            me: LOCAL.parse().unwrap(),
            pc: 5080,
            contact: CONTACT.into(),
            server: "synthetic".into(),
            ringing_ns: 120 * SECOND,
        };
        let mut group = multi::State::new(io.owner, config, 0).unwrap();
        let mut out = Vec::new();
        for action in actions {
            match action {
                mo::Intent::Report(report) => voice::report(
                    &mut service,
                    io.owner,
                    1,
                    voice::Report::Outgoing(report),
                    &mut out,
                )
                .unwrap(),
                mo::Intent::Handoff(data) => {
                    group
                        .start(io.owner, SECOND, voice::outgoing_handoff(*data), &mut io)
                        .unwrap();
                    call.observe(SECOND, mo::Event::Handoff(true)).unwrap();
                }
                mo::Intent::CallList(_) => {}
                _ => panic!(),
            }
        }
        assert_eq!(call.phase(), mo::Phase::Delegated);
        assert_eq!(io.lines, ["multi 1-1 active"]);
        voice::report(
            &mut service,
            io.owner,
            1,
            voice::Report::Multi(&io.lines[0]),
            &mut out,
        )
        .unwrap();
        assert!(matches!(&out[0],Intent::Line(v) if v=="out 10 active"));
        assert!(matches!(&out[1],Intent::Line(v) if v=="multi 1-1 active"));
        assert!(group.active());
        voice::multi_control(&mut group, io.owner, SECOND, &Voice::Quit, &mut io).unwrap();
        assert!(!group.active());
        assert_eq!(io.lines.last().unwrap(), "multi done");
    }
}
#[test]
fn detached_invite_repeated_answer_ack_only() {
    let (mut service, _, io) = start(Slot::Two);
    let (mut call, packet) = dial(&mut service);
    call.observe(SECOND, mo::Event::Hangup).unwrap();
    let epoch = service.registration().epoch();
    let mut late = voice::Late::new(io.owner, epoch).unwrap();
    late.retire(io.owner, epoch, SECOND, call).unwrap();
    for count in [2, 1] {
        let mut routes = Vec::new();
        let r = packet::response(&packet, &mut routes).unwrap();
        let out = late
            .receive(io.owner, epoch, SECOND, true, r)
            .unwrap()
            .unwrap();
        assert_eq!(out.len(), count);
        assert!(matches!(&out[0],mo::Intent::Send(p) if p.starts_with("ACK ")));
        if count == 2 {
            assert!(matches!(&out[1],mo::Intent::Send(p) if p.starts_with("BYE ")));
        }
    }
    late.expire(33 * SECOND);
    assert_eq!(late.deadline_ns(), None);
}

#[test]
fn rejected_offer_does_not_leave_phantom_dialog() {
    let (mut service, _, io) = start(Slot::One);
    let mut out = Vec::new();
    service
        .incoming(io.owner, service.registration().epoch(), &mut out)
        .unwrap();
    let config = incoming::Config {
        owner: io.owner,
        session: incoming_sdp::Session {
            me: LOCAL.parse().unwrap(),
            sdp_id: 1,
            sdp_ver: 1,
        },
        tag: "local".into(),
        contact: CONTACT.into(),
        ringing_secs: 120,
        multi: false,
    };
    let packet="INVITE sip:test@ims.invalid SIP/2.0\r\nVia: SIP/2.0/UDP host.invalid;branch=z9hG4bK8\r\nFrom: <sip:a@ims.invalid>;tag=peer\r\nTo: <sip:test@ims.invalid>\r\nCall-ID: mt@ims.invalid\r\nCSeq: 1 INVITE\r\nContent-Length: 0\r\n\r\n";
    let (call, _) = incoming::Incoming::new(config, 0, packet).unwrap();
    voice::release_unannounced(&mut service, io.owner, 1, &call).unwrap();
    assert!(service.voice().is_none());
    let mut vias = Vec::new();
    let req = packet::request(packet, &mut vias, None).unwrap();
    assert_eq!(req.from_tag, "peer");
    assert_eq!(req.method, "INVITE");
    assert!(
        matches!(voice::idle(packet,true,false),Ok(voice::Dispatch::Reply(p)) if p.starts_with("SIP/2.0 480 "))
    );
}
