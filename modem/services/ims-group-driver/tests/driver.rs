#[path = "../../ims-call-out/tests/common/mod.rs"]
mod plans;
#[path = "../../ims-multi/tests/support/mod.rs"]
mod support;

use a22x_ims_adapters::{incoming as mt, incoming_sdp::Session, outgoing as mo, packet, sip};
use a22x_ims_group_driver::{
    cp,
    multi::{self, Control},
    voice,
    worker::{registration::Loss, Slot},
    Binding, Completion, Config, Driver, Error, Input, Output, PlanControl, Port, Route, Ticket,
    Voice,
};
use std::cell::RefCell;
use std::rc::Rc;
use support::{config, Fake, OWNER, SECOND};

const DIALOG: u64 = 72;
const IDENTITY: &str = "sip:local@example.invalid";

fn cfg() -> Config {
    Config {
        path: config(),
        last_serial: 40,
    }
}

fn remote(body: &str, version: u8, direction: &str) -> String {
    body.replace(" 1 IN IP6", &format!(" {version} IN IP6"))
        .replace("a=sendrecv", &format!("a={direction}"))
}

fn response(request: &str, body: &str, tag: &str) -> String {
    let get = |name| sip::header(request, name);
    format!("SIP/2.0 200 OK\r\nVia: {}\r\nFrom: {}\r\nTo: {}{tag}\r\nCall-ID: {}\r\nCSeq: {}\r\nContact: <sip:remote@[2001:db8::8]:5081>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}",
        get("Via"),get("From"),get("To"),get("Call-ID"),get("CSeq"),body.len())
}

fn outgoing() -> (mo::Outgoing, multi::Handoff, String) {
    let (mut original, first) =
        voice::outgoing(0, Some("+12025550123"), sip::VoicePolicy::default(), true);
    assert!(first.is_empty());
    let session = mo::Session {
        me: config().me,
        pcscf: "2001:db8::8".parse().unwrap(),
        port: 5060,
        proxy_port: 5081,
        routes: vec![],
        identity: IDENTITY.into(),
        contact: config().contact,
        server: config().server,
        pani: None,
        rtp_port: cp::RTP,
        sdp_id: 1,
        call_id: 4,
        from_tag: 5,
        fresh_branch: || 8,
    };
    original.observe(0, mo::Event::Ready(session)).unwrap();
    original.observe(SECOND, mo::Event::Tick).unwrap();
    let actions = original.observe(SECOND, mo::Event::Prepared(true)).unwrap();
    let mo::Intent::Send(invite) = &actions[0] else {
        panic!("no primary INVITE")
    };
    let offer = invite.split_once("\r\n\r\n").unwrap().1;
    let answer = voice::answer_sdp("2001:db8::8".parse().unwrap(), 10, offer).unwrap();
    let packet = response(invite, &answer, ";tag=peer");
    let mut routes = Vec::new();
    let wire = packet::response(&packet, &mut routes).unwrap();
    original.observe(SECOND, mo::Event::Response(wire)).unwrap();
    let mut started = original
        .observe(SECOND, mo::Event::MediaStarted(true))
        .unwrap();
    let Some(mo::Intent::Handoff(handoff)) = started.pop() else {
        panic!("no primary handoff")
    };
    (original, voice::outgoing_handoff(*handoff), answer)
}

fn request(cid: u8, method: &str, seq: u8, tag: &str, extra: &str, body: &str) -> String {
    let ct = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/sdp\r\n"
    };
    format!("{method} sip:local@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bK{cid}x{seq}\r\nFrom: <sip:000{cid}@example.invalid>;tag=peer{cid}\r\nTo: <sip:local@example.invalid>{tag}\r\nContact: <sip:peer{cid}@example.invalid>\r\nCall-ID: example{cid}\r\nCSeq: {seq} {method}\r\n{extra}{ct}Content-Length: {}\r\n\r\n{body}",body.len())
}

fn media(id: u8) -> String {
    format!("v=0\r\no=- {id} 1 IN IP6 2001:db8::{id}\r\ns=-\r\nc=IN IP6 2001:db8::{id}\r\nt=0 0\r\nm=audio 2304 RTP/AVP 116 111\r\na=rtpmap:116 AMR-WB/16000/1\r\na=rtpmap:111 telephone-event/16000\r\na=sendrecv\r\n")
}

fn incoming(owner: Binding) -> (mt::Incoming, multi::Handoff, String) {
    let current = mt::Config {
        owner,
        session: Session {
            me: config().me,
            sdp_id: 9,
            sdp_ver: 1,
        },
        tag: "local".into(),
        contact: config().contact,
        ringing_secs: 120,
        multi: true,
    };
    let opening = request(8, "INVITE", 1, "", "Supported: 100rel\r\n", &media(8));
    let (mut original, _) = mt::Incoming::new(current, 0, &opening).unwrap();
    for event in [
        mt::Event::Prepared(true),
        mt::Event::Answer,
        mt::Event::MediaStarted(true),
    ] {
        original.observe(owner, 0, event).unwrap();
    }
    let ack = request(8, "ACK", 1, ";tag=local", "", "");
    assert!(original
        .observe(owner, 0, mt::Event::Request(&ack))
        .unwrap()
        .is_empty());
    let prack = request(8, "PRACK", 3, ";tag=local", "RAck: 1 1 INVITE\r\n", "");
    let mut actions = original
        .observe(owner, 1, mt::Event::Request(&prack))
        .unwrap();
    let Some(mt::Intent::Handoff(handoff)) = actions.pop() else {
        panic!("no incoming handoff")
    };
    (original, voice::incoming_handoff(*handoff), prack)
}

fn control(action: &Voice) -> Input<'_> {
    Input::Control {
        action,
        rejected: false,
    }
}
fn lines(outputs: &[Output]) -> Vec<&str> {
    outputs
        .iter()
        .filter_map(|out| match out {
            Output::Line(line) => Some(line.as_str()),
            _ => None,
        })
        .collect()
}

#[derive(Clone, Copy, Debug)]
enum FaultMode {
    StaleOwner,
    StaleStep,
    StaleSerial,
    Empty,
    Truncated,
    WrongCommand,
    QueuedOnly,
    Unknown,
    TimedOut,
    Pending,
    Refused,
    SendFailed,
    DuplicateSerial,
}
#[derive(Default)]
struct Trace {
    packets: Vec<(Route, String)>,
    plans: Vec<Vec<cp::Command>>,
    tickets: Vec<Ticket>,
    failure: Option<(u64, FaultMode)>,
    unknown_signal: bool,
    next: u64,
}

impl Trace {
    fn invite(&self) -> String {
        self.packets
            .iter()
            .rev()
            .find(|(kind, p)| *kind == Route::Send && p.starts_with("INVITE "))
            .unwrap()
            .1
            .clone()
    }
    fn count(&self, route: Route) -> usize {
        self.packets
            .iter()
            .filter(|(kind, _)| *kind == route)
            .count()
    }
}

struct Synthetic {
    inner: plans::Driver,
    trace: Rc<RefCell<Trace>>,
    rng: u64,
}
impl Synthetic {
    fn new(slot: Slot) -> (Self, Rc<RefCell<Trace>>) {
        let trace = Rc::new(RefCell::new(Trace::default()));
        (
            Self {
                inner: plans::Driver::new(slot),
                trace: trace.clone(),
                rng: 50,
            },
            trace,
        )
    }
}
impl Port for Synthetic {
    fn owner(&self) -> (Binding, u64) {
        (self.inner.owner, DIALOG)
    }
    fn now_ns(&self) -> u64 {
        self.inner.now
    }
    fn random(&mut self) -> u64 {
        self.rng += 1;
        self.rng
    }
    fn packet(&mut self, route: Route, packet: &str) -> multi::Delivery {
        let mut trace = self.trace.borrow_mut();
        trace.packets.push((route, packet.to_owned()));
        if trace.unknown_signal {
            multi::Delivery::Unknown
        } else {
            multi::Delivery::Sent
        }
    }
    fn reserve(&mut self) -> Result<u64, Error> {
        let mut trace = self.trace.borrow_mut();
        trace.next += 1;
        if matches!(trace.failure, Some((n,FaultMode::DuplicateSerial)) if n==trace.next) {
            return Ok(trace.next - 1);
        }
        Ok(trace.next)
    }
    fn submit(&mut self, mut ticket: Ticket, plan: cp::Plan) -> Completion {
        let mut trace = self.trace.borrow_mut();
        assert_eq!(ticket.binding, self.inner.owner);
        assert_eq!(ticket.dialog, DIALOG);
        assert_eq!(ticket.serial, self.inner.serial + 1);
        trace.tickets.push(ticket);
        let mode = trace
            .failure
            .filter(|(n, _)| *n == ticket.serial)
            .map(|(_, m)| m);
        let mut commands = Vec::new();
        let mut report = self.inner.drive(plan, |intent| {
            assert_eq!(intent.token.serial, ticket.serial);
            assert_eq!(usize::from(intent.token.step), commands.len());
            commands.push(intent.command);
            match mode {
                Some(FaultMode::Unknown) => cp::Verdict::SendUnknown,
                Some(FaultMode::TimedOut) => cp::Verdict::Timeout,
                Some(FaultMode::Refused) => cp::Verdict::Refused,
                Some(FaultMode::SendFailed) => cp::Verdict::SendFailed,
                _ => cp::Verdict::Accepted,
            }
        });
        trace.plans.push(commands);
        match mode {
            Some(FaultMode::StaleOwner) => ticket.binding.generation += 1,
            Some(FaultMode::StaleSerial) => report.receipts[0].as_mut().unwrap().token.serial += 1,
            Some(FaultMode::StaleStep) => report.receipts[0].as_mut().unwrap().token.step += 1,
            Some(FaultMode::WrongCommand) => {
                report.receipts[0].as_mut().unwrap().command = cp::Command::Status
            }
            Some(FaultMode::QueuedOnly) => {
                report.receipts[0].as_mut().unwrap().verdict = cp::Verdict::Queued
            }
            Some(FaultMode::Empty) => report.receipts = Box::new([None; cp::MAX_STEPS]),
            Some(FaultMode::Truncated) => report.receipts[1] = None,
            Some(FaultMode::Pending) => {
                return Completion::Failed {
                    ticket,
                    error: Error::InProgress,
                    uncertain: false,
                }
            }
            _ => {}
        }
        Completion::Complete { ticket, report }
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
fn outgoing_handoff_manual_hold_resume_and_final_cleanup_once() {
    use cp::Command::*;
    for slot in Slot::ALL {
        let owner = plans::owner(slot);
        let profile = plans::profile(slot, 0);
        let (mut port, trace) = Synthetic::new(slot);
        let mut io = PlanControl::new(owner, DIALOG, config().me, &profile, &mut port).unwrap();
        let (mut single, first, answer) = outgoing();
        let (mut group, batch) =
            Driver::new_planned(owner, DIALOG, SECOND, cfg(), first, &mut io).unwrap();
        assert_eq!(lines(&batch), ["multi 1-41 active"]);
        assert_eq!(group.local_identity(), Some(IDENTITY));
        assert_eq!(group.serial(), 41);
        assert!(trace.borrow().plans.is_empty());
        single.observe(SECOND, mo::Event::Handoff(true)).unwrap();
        assert_eq!(single.phase(), mo::Phase::Delegated);
        let hold = Voice::Multi("hold 1-41".into());
        let out = group
            .step_planned(owner, DIALOG, SECOND, control(&hold), &mut io)
            .unwrap();
        assert!(out.is_empty());
        assert_eq!(group.deadline_ns(), Some(SECOND + SECOND / 2));
        let req = trace.borrow().invite();
        let held = response(&req, &remote(&answer, 2, "recvonly"), "");
        let out = group
            .step_planned(owner, DIALOG, SECOND, Input::Packet(&held), &mut io)
            .unwrap();
        assert_eq!(lines(&out), ["multi 1-41 held manual"]);
        assert!(group
            .step_planned(owner, DIALOG, SECOND, Input::Packet(&held), &mut io)
            .unwrap()
            .is_empty());
        assert_eq!(trace.borrow().plans.len(), 1);
        let resume = Voice::Multi("accept 1-41".into());
        group
            .step_planned(owner, DIALOG, SECOND, control(&resume), &mut io)
            .unwrap();
        let req = trace.borrow().invite();
        let resumed = response(&req, &remote(&answer, 3, "sendrecv"), "");
        let out = group
            .step_planned(owner, DIALOG, SECOND, Input::Packet(&resumed), &mut io)
            .unwrap();
        assert_eq!(lines(&out), ["multi 1-41 active"]);
        assert!(group
            .step_planned(owner, DIALOG, SECOND, Input::Packet(&resumed), &mut io)
            .unwrap()
            .is_empty());
        let out = group
            .step_planned(owner, DIALOG, SECOND, control(&Voice::Quit), &mut io)
            .unwrap();
        assert_eq!(lines(&out), ["multi 1-41 ended local", "multi done"]);
        assert!(group.done() && group.local_identity().is_none());
        assert!(matches!(
            group.step_planned(owner, DIALOG, SECOND, control(&Voice::Quit), &mut io),
            Err(Error::WrongState)
        ));
        assert!(io.take_outputs().is_empty() && io.fault().is_none());
        assert_eq!(
            trace.borrow().plans,
            [
                vec![Media, Channel, Activity],
                vec![CallInfo, Activity],
                vec![CallInfo, Channel, Channel, Codec, Dtmf, Rtcp, Media],
                vec![CallList],
                vec![Media, Channel, Activity],
                vec![CallList],
            ]
        );
    }
}

#[test]
fn incoming_transfer_replays_early_pairs_and_restores_held_owner() {
    for slot in Slot::ALL {
        let owner = plans::owner(slot);
        let profile = plans::profile(slot, 0);
        let (mut port, trace) = Synthetic::new(slot);
        let mut io = PlanControl::new(owner, DIALOG, config().me, &profile, &mut port).unwrap();
        let (mut single, first, prack) = incoming(owner);
        let (mut group, batch) =
            Driver::new_planned(owner, DIALOG, SECOND, cfg(), first, &mut io).unwrap();
        // This sequence is the reference's return after a remote end. The
        // new default is covered by tests/queued.rs.
        group.legacy_rules();
        assert_eq!(lines(&batch), ["multi 1-41 active"]);
        single
            .observe(owner, SECOND, mt::Event::Handoff(true))
            .unwrap();
        assert!(single.is_done());
        assert!(single
            .observe(owner, SECOND, mt::Event::Handoff(true))
            .is_err());
        let mut deliver = |group: &mut Driver, input: Input<'_>| {
            group
                .step_planned(owner, DIALOG, SECOND, input, &mut io)
                .unwrap()
        };
        assert!(deliver(&mut group, Input::Packet(&prack)).is_empty());
        assert_eq!(trace.borrow().count(Route::Replay), 1);
        let waiting = request(9, "INVITE", 1, "", "", &media(9));
        let out = deliver(&mut group, Input::Packet(&waiting));
        assert_eq!(lines(&out), ["multi 2-42 waiting 0009"]);
        let tag = trace
            .borrow()
            .packets
            .iter()
            .find(|(_, p)| p.starts_with("SIP/2.0 180"))
            .map(|(_, p)| {
                let tag = sip::header(p, "To").split_once(";tag=").unwrap().1;
                format!(";tag={tag}")
            })
            .unwrap();
        let accept = Voice::Multi("accept 2-42".into());
        deliver(&mut group, control(&accept));
        let req = trace.borrow().invite();
        let held = response(&req, &remote(&media(8), 2, "recvonly"), "");
        assert_eq!(
            lines(&deliver(&mut group, Input::Packet(&held))),
            ["multi 1-41 held"]
        );
        let ack = request(9, "ACK", 1, &tag, "", "");
        assert_eq!(
            lines(&deliver(&mut group, Input::Packet(&ack))),
            ["multi 2-42 active"]
        );
        let bye = request(9, "BYE", 2, &tag, "", "");
        assert_eq!(
            lines(&deliver(&mut group, Input::Packet(&bye))),
            ["multi 2-42 ended remote"]
        );
        let req = trace.borrow().invite();
        let resumed = response(&req, &remote(&media(8), 3, "sendrecv"), "");
        assert_eq!(
            lines(&deliver(&mut group, Input::Packet(&resumed))),
            ["multi 1-41 active"]
        );
        assert_eq!(
            lines(&deliver(&mut group, control(&Voice::SessionLost))),
            ["multi 1-41 ended failed-session", "multi done"]
        );
        assert_eq!(trace.borrow().plans.len(), 10);
        assert_eq!(trace.borrow().tickets.last().unwrap().serial, 10);
        assert!(io.fault().is_none());
    }
}

#[test]
fn incomplete_or_unbound_receipts_do_not_transfer_ownership_or_retry() {
    for mode in [
        FaultMode::Unknown,
        FaultMode::TimedOut,
        FaultMode::Pending,
        FaultMode::Empty,
        FaultMode::Truncated,
        FaultMode::WrongCommand,
        FaultMode::StaleStep,
        FaultMode::StaleSerial,
        FaultMode::StaleOwner,
        FaultMode::QueuedOnly,
        FaultMode::Refused,
    ] {
        let profile = plans::profile(OWNER.slot, 0);
        let (mut port, trace) = Synthetic::new(OWNER.slot);
        trace.borrow_mut().failure = Some((1, mode));
        let mut io = PlanControl::new(OWNER, DIALOG, config().me, &profile, &mut port).unwrap();
        let (_, first, _) = outgoing();
        let (mut group, _) =
            Driver::new_planned(OWNER, DIALOG, SECOND, cfg(), first, &mut io).unwrap();
        let quit = control(&Voice::Quit);
        let out = group
            .step_planned(OWNER, DIALOG, SECOND, quit, &mut io)
            .unwrap();
        assert!(
            matches!(
                out.last(),
                Some(Output::Failed {
                    serial: DIALOG,
                    uncertain: true,
                    ..
                })
            ),
            "mode {mode:?}"
        );
        assert!(io.blocked() && group.done());
        assert!(!io.release());
        assert!(group
            .step_planned(OWNER, DIALOG, SECOND, Input::Tick, &mut io)
            .is_err());
        assert_eq!(trace.borrow().plans.len(), 1);
    }
}

#[test]
fn erased_dispatch_port_preserves_the_terminal_plan_receipt_once() {
    for slot in Slot::ALL {
        let owner = plans::owner(slot);
        let profile = plans::profile(slot, 0);
        for (index, mode, expected, uncertain) in [
            (1, FaultMode::TimedOut, Error::Timeout, true),
            (2, FaultMode::Unknown, Error::Aborted, true),
            (2, FaultMode::Pending, Error::InProgress, true),
            (2, FaultMode::Empty, Error::Protocol, true),
            (2, FaultMode::SendFailed, Error::Rejected, false),
        ] {
            let (mut port, trace) = Synthetic::new(slot);
            trace.borrow_mut().failure = Some((index, mode));
            let mut plans =
                PlanControl::new(owner, DIALOG, config().me, &profile, &mut port).unwrap();
            let io: &mut dyn multi::Control = &mut plans;
            let (mut group, _) =
                Driver::new(owner, DIALOG, SECOND, cfg(), outgoing().1, io).unwrap();
            let out = group
                .step(owner, DIALOG, SECOND, control(&Voice::Quit), io)
                .unwrap();
            assert_eq!(
                lines(&out),
                [
                    if index == 1 {
                        "multi 1-41 ended failed-media"
                    } else {
                        "multi 1-41 ended local"
                    },
                    "multi done",
                ]
            );
            assert!(
                matches!(out.as_slice(), [
                Output::Line(_), Output::Line(_),
                Output::Failed { serial: DIALOG, error, uncertain: flag }
            ] if *error == expected && *flag == uncertain),
                "{mode:?}"
            );
            assert!(group.done());
            assert_eq!(group.deadline_ns(), None);
            assert!(matches!(
                group.step(owner, DIALOG, SECOND, Input::Tick, io),
                Err(Error::WrongState)
            ));
            assert_eq!(trace.borrow().plans.len(), index as usize);
            assert_eq!(trace.borrow().count(Route::Send), 1);
            assert_eq!(plans.fault().unwrap().error, expected);
        }
    }
}

#[test]
fn session_loss_precedes_due_timer_and_has_no_peer_notification() {
    for slot in Slot::ALL {
        let owner = plans::owner(slot);
        for first in [outgoing().1, incoming(owner).1] {
            let mut io = Fake::new();
            let (mut group, _) = Driver::new(owner, DIALOG, SECOND, cfg(), first, &mut io).unwrap();
            let hold = Voice::Multi("hold 1-41".into());
            group
                .step(owner, DIALOG, SECOND, control(&hold), &mut io)
                .unwrap();
            io.events.clear();
            let out = group
                .step(
                    owner,
                    DIALOG,
                    33 * SECOND,
                    control(&Voice::SessionLost),
                    &mut io,
                )
                .unwrap();
            assert_eq!(
                lines(&out),
                ["multi 1-41 ended failed-session", "multi done"]
            );
            assert_eq!(out.len(), 2);
            assert_eq!(
                io.events.iter().map(|e| e[0].as_str()).collect::<Vec<_>>(),
                ["release", "clear"]
            );
            assert!(group.done());
            assert_eq!(group.deadline_ns(), None);
        }
    }
}

#[test]
fn final_clear_failure_and_reused_ticket_are_explicit() {
    for mode in [
        FaultMode::Unknown,
        FaultMode::DuplicateSerial,
        FaultMode::Empty,
    ] {
        let profile = plans::profile(OWNER.slot, 0);
        let (mut port, trace) = Synthetic::new(OWNER.slot);
        trace.borrow_mut().failure = Some((2, mode));
        let mut io = PlanControl::new(OWNER, DIALOG, config().me, &profile, &mut port).unwrap();
        let (_, first, _) = outgoing();
        let (mut group, _) =
            Driver::new_planned(OWNER, DIALOG, SECOND, cfg(), first, &mut io).unwrap();
        let out = group
            .step_planned(OWNER, DIALOG, SECOND, control(&Voice::Quit), &mut io)
            .unwrap();
        assert!(matches!(
            out.last(),
            Some(Output::Failed {
                serial: DIALOG,
                uncertain: true,
                ..
            })
        ));
        let submitted = trace.borrow().plans.len();
        assert_eq!(
            submitted,
            if matches!(mode, FaultMode::DuplicateSerial) {
                1
            } else {
                2
            }
        );
        io.clear_call_list();
        assert_eq!(trace.borrow().plans.len(), submitted);
    }
}

#[test]
fn malformed_status_is_observed_but_cannot_control_a_dialog() {
    for slot in Slot::ALL {
        let owner = plans::owner(slot);
        for first in [outgoing().1, incoming(owner).1] {
            let mut io = Fake::new();
            let (mut driver, _) =
                Driver::new(owner, DIALOG, SECOND, cfg(), first, &mut io).unwrap();
            let deadline = driver.deadline_ns();
            for packet in [
                "SIP/2.0 invalid",
                "SIP/2.0",
                "SIP/2.0 099 fake",
                "SIP/2.0 700 fake",
                "SIP/2.0 999 fake",
                "SIP/2.0 x\r\nCSeq: 1 BYE\r\n\r\n",
            ] {
                let out = driver
                    .step(owner, DIALOG, SECOND, Input::Packet(packet), &mut io)
                    .unwrap();
                assert!(matches!(out.as_slice(), [Output::Idle(s)] if s == packet));
                assert!(matches!(
                    voice::idle(packet, false, true).unwrap(),
                    voice::Dispatch::Ignore
                ));
            }
            for packet in [
                "",
                "SIP/2.00 invalid",
                "SIP/2.0 \nBYE",
                "SIP/2.0 \0",
                "SIP/2.0 200 OK",
            ] {
                assert!(driver
                    .step(owner, DIALOG, SECOND, Input::Packet(packet), &mut io)
                    .unwrap()
                    .is_empty());
            }
            assert!(io.events.is_empty() && !driver.done());
            assert_eq!(driver.deadline_ns(), deadline);
            assert_eq!(driver.serial(), 41);
            let out = driver
                .step(owner, DIALOG, SECOND, control(&Voice::Quit), &mut io)
                .unwrap();
            assert_eq!(lines(&out), ["multi 1-41 ended local", "multi done"]);
        }
    }
}

#[test]
fn uncertain_release_retires_the_owner_without_a_second_bye() {
    for slot in Slot::ALL {
        let owner = plans::owner(slot);
        for first in [outgoing().1, incoming(owner).1] {
            let mut io = Fake::new();
            let (mut driver, _) =
                Driver::new(owner, DIALOG, SECOND, cfg(), first, &mut io).unwrap();
            io.fail = "release".into();
            let drop = Voice::Multi("drop 1-41".into());
            let out = driver
                .step(owner, DIALOG, SECOND, control(&drop), &mut io)
                .unwrap();
            assert_eq!(lines(&out), ["multi 1-41 ended failed-media", "multi done"]);
            assert!(matches!(
                out.last(),
                Some(Output::Failed {
                    serial: DIALOG,
                    error: Error::Rejected,
                    uncertain: true
                })
            ));
            assert!(io.fence && driver.done() && driver.local_identity().is_none());
            assert_eq!(driver.deadline_ns(), None);
            for next in [Input::Tick, control(&drop), control(&Voice::Quit)] {
                assert!(matches!(
                    driver.step(owner, DIALOG, 90 * SECOND, next, &mut io),
                    Err(Error::WrongState)
                ));
            }
            assert_eq!(driver.serial(), 41);
            assert_eq!(
                io.events
                    .iter()
                    .map(|ev| ev[0].as_str())
                    .collect::<Vec<_>>(),
                ["send", "release", "clear"]
            );
            assert!(io.events[0][1].starts_with("BYE "));
        }
    }
}

#[test]
fn unknown_signaling_fences_driver_without_repeating_dispatch() {
    let (_, first, _) = outgoing();
    let mut io = Fake::new();
    let (mut group, _) = Driver::new(OWNER, DIALOG, SECOND, cfg(), first, &mut io).unwrap();
    io.fail = "unknown".into();
    let hold = Voice::Multi("hold 1-41".into());
    let out = group
        .step(OWNER, DIALOG, SECOND, control(&hold), &mut io)
        .unwrap();
    assert!(matches!(
        out.last(),
        Some(Output::Failed {
            serial: DIALOG,
            error: Error::Aborted,
            uncertain: true
        })
    ));
    assert_eq!(
        lines(&out),
        ["multi 1-41 ended failed-transport", "multi done"]
    );
    assert!(group.done() && group.deadline_ns().is_none());
    assert!(matches!(
        group.step(OWNER, DIALOG, SECOND, control(&hold), &mut io),
        Err(Error::WrongState)
    ));
    assert_eq!(
        io.events
            .iter()
            .map(|event| event[0].as_str())
            .collect::<Vec<_>>(),
        ["send", "release", "clear"]
    );
}

#[test]
fn stale_and_failed_handoffs_preserve_primary_and_never_announce() {
    let mut io = Fake::new();
    let (mut original, mut bad, _) = outgoing();
    if let multi::Handoff::Outgoing { peer_body, .. } = &mut bad {
        peer_body.clear();
    }
    assert!(Driver::new(OWNER, DIALOG, SECOND, cfg(), bad, &mut io).is_err());
    original.observe(SECOND, mo::Event::Handoff(false)).unwrap();
    assert_eq!(original.phase(), mo::Phase::Active);
    let (_, first, _) = outgoing();
    assert!(matches!(
        Driver::new(OWNER, 0, SECOND, cfg(), first, &mut io),
        Err(Error::Stale)
    ));
    assert!(io.events.is_empty());
    let (_, first, _) = outgoing();
    let (mut group, _) = Driver::new(OWNER, DIALOG, SECOND, cfg(), first, &mut io).unwrap();
    let wrong = Binding {
        slot: Slot::Two,
        ..OWNER
    };
    let rejected = Voice::BindingRemoved(Loss::Rejected);
    for (owner, dialog, now) in [
        (wrong, DIALOG, SECOND),
        (OWNER, DIALOG + 1, SECOND),
        (OWNER, DIALOG, 0),
    ] {
        let input = Input::Control {
            action: &rejected,
            rejected: true,
        };
        assert!(matches!(
            group.step(owner, dialog, now, input, &mut io),
            Err(Error::Stale)
        ));
    }
    let options = request(8, "OPTIONS", 5, "", "", "");
    let out = group
        .step(OWNER, DIALOG, SECOND, Input::Packet(&options), &mut io)
        .unwrap();
    assert!(matches!(out.as_slice(),[Output::Idle(value)] if value==&options));
    assert!(io.events.is_empty());
    let out = group
        .step(
            OWNER,
            DIALOG,
            SECOND,
            Input::Control {
                action: &rejected,
                rejected: true,
            },
            &mut io,
        )
        .unwrap();
    assert_eq!(
        lines(&out),
        ["multi 1-41 ended failed-registration", "multi done"]
    );
    assert!(group.local_identity().is_none());
}

#[test]
fn typed_handoff_claims_only_after_success_and_cannot_repeat() {
    let profile = plans::profile(OWNER.slot, 0);
    let (mut port, trace) = Synthetic::new(OWNER.slot);
    let mut io = PlanControl::new(OWNER, DIALOG, config().me, &profile, &mut port).unwrap();
    let (_, mut invalid, _) = outgoing();
    if let multi::Handoff::Outgoing { peer_body, .. } = &mut invalid {
        peer_body.clear();
    }
    assert!(Driver::new_planned(OWNER, DIALOG, SECOND, cfg(), invalid, &mut io).is_err());
    let (_, first, _) = outgoing();
    let (mut group, batch) =
        Driver::new_planned(OWNER, DIALOG, SECOND, cfg(), first, &mut io).unwrap();
    assert_eq!(lines(&batch), ["multi 1-41 active"]);
    let (_, duplicate, _) = outgoing();
    assert!(matches!(
        Driver::new_planned(OWNER, DIALOG, SECOND, cfg(), duplicate, &mut io),
        Err(Error::InProgress)
    ));
    assert!(trace.borrow().plans.is_empty() && trace.borrow().packets.is_empty());
    let out = group
        .step_planned(OWNER, DIALOG, SECOND, control(&Voice::SessionLost), &mut io)
        .unwrap();
    assert_eq!(
        lines(&out),
        ["multi 1-41 ended failed-session", "multi done"]
    );
    assert_eq!(trace.borrow().plans.len(), 2);
}

#[test]
fn failed_signaling_cannot_repeat_even_on_direct_callback() {
    let profile = plans::profile(OWNER.slot, 0);
    let (mut port, trace) = Synthetic::new(OWNER.slot);
    trace.borrow_mut().unknown_signal = true;
    let mut io = PlanControl::new(OWNER, DIALOG, config().me, &profile, &mut port).unwrap();
    assert_eq!(io.send("synthetic"), multi::Delivery::Unknown);
    assert_eq!(io.send("synthetic"), multi::Delivery::Unknown);
    assert_eq!(io.replay("synthetic"), multi::Delivery::Unknown);
    assert_eq!(trace.borrow().packets.len(), 1);
    assert!(io.blocked());
    // Release of the pre-existing media owner remains possible once.
    assert!(io.release());
    assert!(!io.acquire(multi::Media {
        number: "",
        incoming: false,
        remote: plans::PEER.0,
        port: plans::PEER.1,
        body: &media(8),
    }));
    assert_eq!(trace.borrow().plans.len(), 1);
}

#[test]
fn unknown_partial_start_never_issues_follow_up_plans() {
    for serial in [2, 3, 4] {
        let profile = plans::profile(OWNER.slot, 0);
        let (mut port, trace) = Synthetic::new(OWNER.slot);
        trace.borrow_mut().failure = Some((serial, FaultMode::Unknown));
        let mut io = PlanControl::new(OWNER, DIALOG, config().me, &profile, &mut port).unwrap();
        let (_, first, answer) = outgoing();
        let (mut group, _) =
            Driver::new_planned(OWNER, DIALOG, SECOND, cfg(), first, &mut io).unwrap();
        for (command, direction, version) in
            [("hold 1-41", "recvonly", 2), ("accept 1-41", "sendrecv", 3)]
        {
            let action = Voice::Multi(command.into());
            group
                .step_planned(OWNER, DIALOG, SECOND, control(&action), &mut io)
                .unwrap();
            let req = trace.borrow().invite();
            let packet = response(&req, &remote(&answer, version, direction), "");
            let out = group
                .step_planned(OWNER, DIALOG, SECOND, Input::Packet(&packet), &mut io)
                .unwrap();
            if version == 3 {
                assert!(matches!(
                    out.last(),
                    Some(Output::Failed {
                        serial: DIALOG,
                        error: Error::Aborted,
                        uncertain: true
                    })
                ));
            }
        }
        assert!(group.done() && io.blocked());
        assert_eq!(io.fault().unwrap().ticket.unwrap().serial, serial);
        assert_eq!(trace.borrow().plans.len() as u64, serial);
    }
}

#[test]
fn known_prepare_refusal_gets_one_cleanup_and_no_false_active_event() {
    let profile = plans::profile(OWNER.slot, 0);
    let (mut port, trace) = Synthetic::new(OWNER.slot);
    trace.borrow_mut().failure = Some((2, FaultMode::Refused));
    let mut io = PlanControl::new(OWNER, DIALOG, config().me, &profile, &mut port).unwrap();
    let (_, first, answer) = outgoing();
    let (mut group, _) = Driver::new_planned(OWNER, DIALOG, SECOND, cfg(), first, &mut io).unwrap();
    for (command, direction, version) in
        [("hold 1-41", "recvonly", 2), ("accept 1-41", "sendrecv", 3)]
    {
        let action = Voice::Multi(command.into());
        group
            .step_planned(OWNER, DIALOG, SECOND, control(&action), &mut io)
            .unwrap();
        let req = trace.borrow().invite();
        let packet = response(&req, &remote(&answer, version, direction), "");
        let out = group
            .step_planned(OWNER, DIALOG, SECOND, Input::Packet(&packet), &mut io)
            .unwrap();
        if version == 3 {
            assert_eq!(out.len(), 2);
            assert_eq!(lines(&out), ["multi 1-41 ended failed-media", "multi done"]);
        }
    }
    assert!(group.done() && !io.blocked());
    assert_eq!(io.fault().unwrap().error, Error::Rejected);
    assert_eq!(trace.borrow().plans.len(), 4);
    assert_eq!(trace.borrow().plans[1], [cp::Command::CallInfo]);
    assert_eq!(
        trace.borrow().plans[2],
        [
            cp::Command::Media,
            cp::Command::Channel,
            cp::Command::Activity
        ]
    );
}

fn waiting_offer() -> String {
    request(9,"INVITE",1,"","","v=0\r\no=- 9 1 IN IP6 2001:db8::9\r\ns=-\r\nc=IN IP6 2001:db8::9\r\nt=0 0\r\nm=audio 2304 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\na=sendrecv\r\n")
}

#[test]
fn loss_while_draining_finishes_only_the_surviving_leg() {
    for slot in Slot::ALL {
        let owner = Binding { slot, ..OWNER };
        for (reason, rejected) in [
            (Loss::Deactivated, true),
            (Loss::Unregistered, true),
            (Loss::Rejected, false),
            (Loss::Rejected, true),
        ] {
            let mut io = Fake::new();
            let (mut group, _) =
                Driver::new(owner, DIALOG, SECOND, cfg(), outgoing().1, &mut io).unwrap();
            let mut step = |input| group.step(owner, DIALOG, SECOND, input, &mut io).unwrap();
            let offer = waiting_offer();
            let accept = Voice::Multi("accept 2-42".into());
            let close = Voice::Multi("drop-all".into());
            let removed = Voice::BindingRemoved(reason);
            assert_eq!(
                lines(&step(Input::Packet(&offer))),
                ["multi 2-42 waiting 0009"]
            );
            assert!(step(control(&accept)).is_empty());
            assert_eq!(lines(&step(control(&close))), ["multi 2-42 ended local"]);
            let output = step(Input::Control {
                action: &removed,
                rejected,
            });
            let matched = reason == Loss::Rejected && rejected;
            let (output, cause) = if matched {
                (output, "multi 1-41 ended failed-registration")
            } else {
                assert!(output.is_empty());
                (
                    step(control(&Voice::SessionLost)),
                    "multi 1-41 ended failed-session",
                )
            };
            assert_eq!(lines(&output), [cause, "multi done"]);
            assert_eq!(output.len(), 2);
            assert!(group.done() && group.deadline_ns().is_none());
            assert!(group.local_identity().is_none() && !io.playing);
            let count = |op| io.events.iter().filter(|e| e[0] == op).count();
            assert_eq!(count("release"), 1);
            assert_eq!(count("clear"), 1);
            assert_eq!(count("send"), 1 + usize::from(matched));
            let before = io.events.len();
            assert!(matches!(
                group.step(owner, DIALOG, SECOND, control(&removed), &mut io),
                Err(Error::WrongState)
            ));
            assert_eq!(io.events.len(), before);
        }
    }
}

#[test]
fn primary_identity_retires_when_replaced_and_rejection_is_scoped() {
    let mut io = Fake::new();
    let (_, first, _) = outgoing();
    let (mut group, _) = Driver::new(OWNER, DIALOG, SECOND, cfg(), first, &mut io).unwrap();
    let waiting = waiting_offer();
    let out = group
        .step(OWNER, DIALOG, SECOND, Input::Packet(&waiting), &mut io)
        .unwrap();
    assert_eq!(lines(&out), ["multi 2-42 waiting 0009"]);
    let replace = Voice::Multi("replace 2-42".into());
    let out = group
        .step(OWNER, DIALOG, SECOND, control(&replace), &mut io)
        .unwrap();
    assert_eq!(lines(&out), ["multi 1-41 ended local"]);
    assert!(group.local_identity().is_none() && !group.done());
    let gone = Voice::BindingRemoved(Loss::Rejected);
    let out = group
        .step(
            OWNER,
            DIALOG,
            SECOND,
            Input::Control {
                action: &gone,
                rejected: true,
            },
            &mut io,
        )
        .unwrap();
    assert!(out.is_empty() && !group.done());
    group
        .step(OWNER, DIALOG, SECOND, control(&Voice::SessionLost), &mut io)
        .unwrap();
    assert!(group.done());
}
