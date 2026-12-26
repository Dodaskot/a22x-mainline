//! Compare ordered driver reports, SIP bytes and all CP plan steps derived
//! from the Python controller's media actions, using only private fixtures.
mod support;
use a22x_ims_media::{
    cp,
    group::{worker::wire, Driver, Input, Output, Voice},
    multi::{self, Control, Delivery, Handoff, Media},
    Error, Group, Local, Ports, Route,
};
use cp::Slot;
use std::net::Ipv6Addr;
use std::process::Command;
use support::{config, plans, Effect, Inject, Log, Synthetic};

// Observe the SDP builder, the sole internal callback that the Python
// harness can force to fail. All other operations use the real Group.
struct Observe<'a> {
    io: &'a mut dyn Control,
    log: &'a Log,
}
impl Control for Observe<'_> {
    fn random(&mut self) -> u64 {
        self.io.random()
    }
    fn answer_sdp(&mut self, me: Ipv6Addr, id: u64, offer: &str) -> Result<String, Error> {
        let mut log = self.log.borrow_mut();
        log.effects
            .push(Effect::Sdp(me.to_string(), id, offer.into()));
        if log.fail == Inject::Sdp {
            log.fail = Inject::None;
            return Err(Error::Unsupported);
        }
        self.io.answer_sdp(me, id, offer)
    }
    fn send(&mut self, packet: &str) -> Delivery {
        self.io.send(packet)
    }
    fn answer(&mut self, packet: &str) -> Delivery {
        self.io.answer(packet)
    }
    fn replay(&mut self, packet: &str) -> Delivery {
        self.io.replay(packet)
    }
    fn acquire(&mut self, media: Media<'_>) -> bool {
        self.io.acquire(media)
    }
    fn release(&mut self) -> bool {
        self.io.release()
    }
    fn clear_call_list(&mut self) {
        self.io.clear_call_list()
    }
    fn line(&mut self, _: &str) {
        panic!("driver owns private lines")
    }
    fn idle_request(&mut self, _: &str) {
        panic!("driver owns idle packets")
    }
    fn binding_loss(&self) -> bool {
        self.io.binding_loss()
    }
    fn dialog_rejected(&self, identity: &str) -> bool {
        self.io.dialog_rejected(identity)
    }
    fn queued_cancel(&mut self, invite: &str) -> Option<String> {
        self.io.queued_cancel(invite)
    }
    fn now_ns(&self) -> Option<u64> {
        self.io.now_ns()
    }
}

fn decode(raw: &str) -> String {
    if raw == "-" {
        return String::new();
    }
    let bytes = (0..raw.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&raw[i..i + 2], 16).unwrap())
        .collect();
    String::from_utf8(bytes).unwrap()
}

fn transfer(op: &str, values: Vec<String>) -> multi::Handoff {
    let mut args = values.into_iter();
    let invite = args.next().unwrap();
    let answer = args.next().unwrap();
    let number = args.next().unwrap();
    let local_identity = args.next().unwrap();
    let local_sdp = args.next().unwrap();
    let peer_body = args.next().unwrap();
    if op == "mo" {
        Handoff::Outgoing {
            invite,
            answer,
            number,
            local_identity,
            local_sdp,
            peer_body,
            cseq: args.next().unwrap().parse().unwrap(),
            ack: args.next().unwrap(),
            local_routes: args.collect(),
        }
    } else {
        let tag = args.next().unwrap();
        let mut early_replies = Vec::new();
        while let Some(request) = args.next() {
            early_replies.push((request, args.next().unwrap()));
        }
        Handoff::Incoming {
            invite,
            primary_final: answer,
            number,
            local_identity,
            local_sdp,
            peer_body,
            tag,
            early_replies,
        }
    }
}

fn evidence(driver: &mut plans::Driver, plan: cp::Plan, refuse: bool) -> Effect {
    let mut bytes = vec![];
    driver.drive(plan, |intent| {
        bytes.push((intent.command, intent.data.clone()));
        if refuse && intent.command == cp::Command::Channel {
            cp::Verdict::Refused
        } else {
            cp::Verdict::Accepted
        }
    });
    Effect::Plan(bytes)
}

fn run(slot: Slot) {
    let output = Command::new("python3")
        .args([
            "-I",
            "-B",
            "../ims-multi/tests/oracle.py",
            &slot.number().to_string(),
        ])
        .output()
        .expect("offline group reference");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let owner = plans::owner(slot);
    let epoch = 5;
    let profile = plans::profile(slot, 3);
    let mut cases = 0;
    let mut steps = 0;
    let mut effects = 0;
    let mut packets = 0;
    let mut media = 0;
    for trace in String::from_utf8(output.stdout)
        .unwrap()
        .split("CASE ")
        .skip(1)
    {
        cases += 1;
        let mut rows = trace.lines();
        let (name, last) = rows.next().unwrap().split_once(' ').unwrap();
        let (mut owner_io, log) = Synthetic::new(owner, epoch, cases);
        let mut port = Local::new(owner, epoch, &mut owner_io).unwrap();
        let mut group = Group::pending(owner, epoch, config(), &profile, &mut port).unwrap();
        let cfg =
            Ports::group_config(&mut group, owner, epoch, cases, last.parse().unwrap()).unwrap();
        let mut cfg = Some(cfg);
        let mut driver: Option<Driver> = None;
        let mut reference_cp = plans::Driver::new(slot);
        let mut start_refused = false;
        let mut reports = vec![];
        let mut actual = vec![];
        let mut calls = vec![];
        for row in rows {
            let mut fields = row.split_ascii_whitespace();
            match fields.next().unwrap() {
                "DO" => {
                    let now = fields.next().unwrap().parse().unwrap();
                    let op = fields.next().unwrap();
                    let args: Vec<_> = fields.map(decode).collect();
                    steps += 1;
                    log.borrow_mut().now = now;
                    let mut io = Observe {
                        io: Ports::group(&mut group, owner, epoch, cases).unwrap(),
                        log: &log,
                    };
                    let output = match op {
                        "mo" | "mt" => {
                            let (mut d, out) = Driver::new(
                                owner,
                                cases,
                                now,
                                cfg.take().unwrap(),
                                transfer(op, args),
                                &mut io,
                            )
                            .unwrap();
                            // The reference returns to a held call by its old rules.
                            d.legacy_rules();
                            driver = Some(d);
                            out
                        }
                        "fail" => {
                            log.borrow_mut().fail = match args[0].as_str() {
                                "sdp" => Inject::Sdp,
                                "answer" => Inject::Answer,
                                "send" => Inject::Send,
                                "acquire" => {
                                    start_refused = true;
                                    Inject::Start
                                }
                                _ => panic!("unknown injection"),
                            };
                            vec![]
                        }
                        "queue" => {
                            log.borrow_mut().queued =
                                Some((args[0].parse().unwrap(), args[1].clone()));
                            vec![]
                        }
                        "loss" => {
                            let mut t = log.borrow_mut();
                            t.lost = args[0] == "1";
                            t.rejected = args[1].clone();
                            vec![]
                        }
                        _ => {
                            let action;
                            let event = match op {
                                "recv" => Input::Packet(&args[0]),
                                "tick" => Input::Tick,
                                other => {
                                    action = match other {
                                        "cmd" => Voice::Multi(args[0].clone()),
                                        "hangup" => Voice::Control(wire::Control::Hangup),
                                        "stop" => Voice::Quit,
                                        "lost" => Voice::SessionLost,
                                        _ => panic!("unknown event"),
                                    };
                                    Input::Control {
                                        action: &action,
                                        rejected: false,
                                    }
                                }
                            };
                            driver
                                .as_mut()
                                .unwrap()
                                .step(owner, cases, now, event, &mut io)
                                .unwrap()
                        }
                    };
                    for event in output {
                        match event {
                            Output::Line(line) => actual.push(("line".to_string(), line)),
                            Output::Idle(packet) => actual.push(("idle".to_string(), packet)),
                            Output::Failed { error, .. } => {
                                panic!("{name} step {steps} failed {error:?}")
                            }
                        }
                    }
                }
                "OUT" => {
                    effects += 1;
                    let v: Vec<_> = fields.map(decode).collect();
                    let kind = v[0].as_str();
                    let effect = match kind {
                        "idle" | "line" => {
                            reports.push((v[0].clone(), v[1].clone()));
                            continue;
                        }
                        "send" | "answer" => {
                            packets += 1;
                            Effect::Packet(
                                if kind == "send" {
                                    Route::Send
                                } else {
                                    Route::Answer
                                },
                                v[1].clone(),
                            )
                        }
                        "sdp" => Effect::Sdp(v[1].clone(), v[2].parse().unwrap(), v[3].clone()),
                        "release" => {
                            evidence(&mut reference_cp, cp::media_stop(&profile, true), false)
                        }
                        "acquire" => {
                            calls.push(evidence(
                                &mut reference_cp,
                                cp::incoming_prepare(&profile, plans::LOCAL, true),
                                false,
                            ));
                            media += 1;
                            let peer = (v[1].parse().unwrap(), v[2].parse().unwrap());
                            let start = cp::media_start(
                                &profile,
                                plans::LOCAL,
                                peer,
                                Some(&v[3]),
                                v[4] == "1",
                                true,
                            )
                            .unwrap();
                            evidence(&mut reference_cp, start, std::mem::take(&mut start_refused))
                        }
                        "call" => evidence(
                            &mut reference_cp,
                            cp::call_list(&v[1], Some(1), v[2] == "1").unwrap(),
                            false,
                        ),
                        "clear" => evidence(
                            &mut reference_cp,
                            cp::call_list("", None, false).unwrap(),
                            false,
                        ),
                        _ => panic!("unknown reference effect"),
                    };
                    media += usize::from(matches!(effect, Effect::Plan(_)));
                    calls.push(effect);
                }
                "END" => {
                    let active = fields.next() == Some("1");
                    let serial = fields.next().unwrap().parse::<u64>().unwrap();
                    let d = driver.as_ref().unwrap();
                    assert_eq!(
                        (!d.done(), d.serial()),
                        (active, serial),
                        "{name} step {steps}"
                    );
                    assert_eq!(actual, reports, "{name} reports {steps}");
                    assert_eq!(log.borrow().effects, calls, "{name} callbacks {steps}");
                    assert!(!group.blocked(), "{name} blocked {steps}");
                    reports.clear();
                    calls.clear();
                    actual.clear();
                    log.borrow_mut().effects.clear();
                }
                _ => panic!("unexpected row"),
            }
        }
        let t = log.borrow();
        assert_eq!(t.next, t.keys.len() as u64);
        assert!(t
            .keys
            .windows(2)
            .all(|pair| pair[0].serial < pair[1].serial));
        assert!(t.keys.iter().all(|k| k.scope == group.scope()));
    }
    assert!(cases >= 48 && steps >= 392 && effects >= 911);
    println!("SIM {} group {cases} cases, {steps} transitions, {effects} Python effects, {packets} packets, {media} CP plans",slot.number());
}

#[test]
fn first_slot() {
    run(Slot::One);
}

#[test]
fn second_slot() {
    run(Slot::Two);
}
