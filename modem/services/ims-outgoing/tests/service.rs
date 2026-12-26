//! Exercise the real two-worker service loop, replacing only the external
//! ports with the sibling projects' non-routable synthetic fixtures.
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../ims-service/tests/synthetic/mod.rs"]
mod synthetic;
#[rustfmt::skip]
#[path = "../../ims-media/tests/support/mod.rs"]
mod media;
mod common;

use a22x_ims_media::Local;
use a22x_ims_outgoing::Calls;
use a22x_ims_ports::{Availability, Ports as Shared, ProfileView};
use a22x_ims_service::*;
use common::{fixture::NUMBER, formatting, seed};
use dispatch::{
    adapters::{sip, voice},
    cp, Transmission,
};
use media::{Effect, Synthetic};
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use synthetic::{boot, Pair};

fn answer(invite: &str) -> String {
    let offer = invite.split_once("\r\n\r\n").unwrap().1;
    let audio = voice::answer_sdp(media::plans::PEER.0, 10, offer).unwrap();
    let [via, from, to, id] =
        ["Via", "From", "To", "Call-ID"].map(|field| sip::header(invite, field));
    format!("SIP/2.0 200 OK\r\nVia: {via}\r\nFrom: {from}\r\nTo: {to};tag=peer\r\nCall-ID: {id}\r\nCSeq: 1 INVITE\r\nContact: <sip:remote@[{}]:5081>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{audio}",media::plans::PEER.0,audio.len())
}

#[derive(Default, Debug)]
struct Trace {
    seq: u64,
    invite: usize,
    ack: usize,
    start: usize,
    active: bool,
    ceiling: Option<u64>,
    group: bool,
    done: bool,
    sound: Vec<client::MediaFlow>,
}

#[test]
#[ignore = "explicit offline A22X_TEST_WORKER"]
fn paired_registered_calls_transfer_media_once_and_both_groups_release() {
    let mut pair = Pair::new();
    pair.online();
    let [one, two] = pair.owners;
    let [e1, e2] = pair.owners.map(|b| pair.service.epoch(b).unwrap());
    let (mut a, first) = Synthetic::new(one, e1, 0);
    let (mut b, second) = Synthetic::new(two, e2, 0);
    let logs = [first, second];
    let mut local_a = Local::new(one, e1, &mut a).unwrap();
    let mut local_b = Local::new(two, e2, &mut b).unwrap();
    let calls = logs.clone().map(|log| {
        Calls::new(std::sync::Arc::default(), formatting, || 0x123).with_access(
            move |binding, epoch, dialog, now| {
                let mut trace = log.borrow_mut();
                assert_eq!(
                    (trace.scope.binding, trace.scope.epoch, trace.scope.dialog),
                    (binding, epoch, 0)
                );
                trace.scope.dialog = dialog;
                trace.now = now;
                None
            },
        )
    });
    let entropy = |binding: Binding, bytes: &mut [u8]| {
        seed(binding, bytes)?;
        if bytes.len() == 12 {
            bytes[7] += binding.slot as u8;
        }
        Ok(())
    };
    let mut background = [0; 2];
    let inline = move |key: Key, _: u64, source: dispatch::Source, _: bool, packet: &str| {
        assert_eq!(source, dispatch::Source::Subscription);
        let last = &mut background[key.binding.slot as usize];
        assert!(!packet.is_empty() && key.serial > *last);
        *last = key.serial;
        Outcome::Confirmed
    };
    let mut ports = Shared::with_calls(entropy, inline, calls, [(); 2]);
    let paths = pair.owners.map(|binding| {
        let epoch = pair.service.epoch(binding).unwrap();
        let now = boot();
        let view = ProfileView {
            binding,
            epoch,
            ps: 5080 + binding.slot as u16,
            home: "00101",
            until_ns: now + 600 * client::SECOND,
            registration: common::registration(&[]),
            policy: sip::VoicePolicy::default(),
        };
        let availability = Availability {
            network: client::Network {
                lte: true,
                session: client::Session::new(media::plans::LOCAL, media::plans::PEER.0, None),
            },
            registered: true,
            cs_return_until_ns: None,
        };
        ports.grant(view, now, availability, &[]).unwrap();
        view.multi_config().unwrap()
    });
    let profiles = pair.owners.map(|owner| {
        let epoch = pair.service.epoch(owner).unwrap();
        ports
            .set_voice(owner, epoch, media::plans::TEMPLATES, &[])
            .unwrap()
    });
    let mut ports = ports.with_groups();
    for (i, (path, local)) in paths
        .into_iter()
        .zip([&mut local_a, &mut local_b])
        .enumerate()
    {
        let owner = pair.owners[i];
        let epoch = pair.service.epoch(owner).unwrap();
        let group = local.attach(path, profiles[i].as_ref()).unwrap();
        ports.set_group(owner, epoch, group).unwrap();
        pair.send(i, Command::EnableMulti);
        pair.send(i, Command::Dial(NUMBER));
    }

    // Start beyond the registration fixture's CP sequence watermark.
    let mut pending_answer = None;
    let mut traces = pair.owners.map(|_| Trace {
        seq: 1000,
        ..Trace::default()
    });
    let mut queue = VecDeque::new();
    let limit = Instant::now() + Duration::from_secs(12);
    let mut dropping = false;
    while !traces.iter().all(|t| t.done) {
        assert!(Instant::now() < limit, "timeout {traces:?}");
        let now = boot();
        ports.advance(now).unwrap();
        for log in &logs {
            log.borrow_mut().now = now;
        }
        queue.extend(pair.service.step(now, 5000, &mut ports));
        while let Some(notice) = queue.pop_front() {
            let binding = notice.binding;
            let i = binding.slot as usize;
            assert_eq!(binding, pair.owners[i]);
            let trace = &mut traces[i];
            let action = match notice.kind {
                NoticeKind::Action(a) => a,
                NoticeKind::Publish(EventKind::MultiReady) => continue,
                // One start for the call. The transfer to the group and its
                // end belong to the synchronous group port of this test.
                NoticeKind::Publish(EventKind::Media(flow)) => {
                    assert!(!trace.group, "the group keeps the channel");
                    trace.sound.push(flow);
                    continue;
                }
                NoticeKind::Receipt(r) => {
                    assert_eq!(r.delivery, Delivery::Written);
                    continue;
                }
                NoticeKind::Voice(EventKind::Outgoing { event, dial }) => {
                    assert_eq!(Some(dial), notice.serial);
                    match event {
                        client::CallEvent::Active => trace.active = true,
                        client::CallEvent::Progress | client::CallEvent::Ringing => (),
                        _ => panic!("unexpected outgoing report"),
                    }
                    continue;
                }
                NoticeKind::Voice(EventKind::Leg { state, .. }) => {
                    if state == client::LegState::Active {
                        trace.group = true;
                    }
                    continue;
                }
                NoticeKind::Voice(EventKind::MultiDone) => {
                    trace.done = true;
                    continue;
                }
                NoticeKind::Failed { stage, error } => panic!("service failed {stage:?} {error:?}"),
                _ => panic!("unexpected notice"),
            };
            ports.observe(&action).unwrap();
            let mut feed = |input: Input<'_>| {
                queue.extend(
                    pair.service
                        .input(binding, boot(), 5000, input, &mut ports)
                        .unwrap(),
                );
            };
            match action {
                Output::Cp(intent) => {
                    assert_eq!(intent.binding, binding);
                    if intent.command == cp::Command::Media {
                        assert_eq!(intent.data.first(), Some(&1));
                        trace.start += 1;
                    }
                    let token = intent.token;
                    feed(Input::Cp(cp::Event::Sent {
                        token,
                        before_seq: trace.seq,
                    }));
                    if matches!(intent.wait, cp::Wait::Verdict { .. }) {
                        trace.seq += 1;
                        let line = media::plans::record(&intent, trace.seq, true);
                        feed(Input::Cp(cp::Event::Record { token, line: &line }));
                    }
                }
                Output::ControlReceipt { report, .. } => assert!(report.all_ok()),
                Output::Send {
                    key,
                    transmission: Transmission::Packet { epoch, text, .. },
                    ..
                } => {
                    feed(Input::Delivery {
                        key,
                        outcome: Outcome::Confirmed,
                    });
                    assert_eq!(sip::header(&text, "Call-ID"), ["ab@a22x", "ac@a22x"][i]);
                    if text.starts_with("INVITE ") {
                        let via = sip::header(&text, "Via");
                        assert!(via.starts_with("SIP/2.0/TCP "));
                        assert!(!via.contains(";rport"));
                        assert!(via
                            .split(';')
                            .next()
                            .unwrap()
                            .ends_with(&format!("]:{}", 5080 + i)));
                        trace.invite += 1;
                        assert_eq!(trace.invite, 1);
                        let response = answer(&text);
                        if binding == one {
                            let body = response.split_once("\r\n\r\n").unwrap().1;
                            let update = common::fixture::request(
                                "UPDATE",
                                3,
                                body,
                                "Content-Type: application/sdp\r\n",
                            )
                            .replace("tag=ef", "tag=peer");
                            pending_answer = Some(response);
                            feed(Input::Packet {
                                epoch,
                                text: &update,
                            });
                        } else {
                            feed(Input::Packet {
                                epoch,
                                text: &response,
                            });
                        }
                    } else if text.starts_with("SIP/2.0 200 ") {
                        assert_eq!(binding, one);
                        assert_eq!(sip::header(&text, "CSeq"), "3 UPDATE");
                        assert!(text.contains("o=- 7 2 IN IP6"));
                        let response = pending_answer.take().unwrap();
                        feed(Input::Packet {
                            epoch,
                            text: &response,
                        });
                    } else {
                        assert!(text.starts_with("ACK "));
                        trace.ack += 1;
                    }
                }
                Output::Lease { binding: owner, .. } => assert_eq!(owner, binding),
                Output::InlineReceipt { outcome, .. } => assert_eq!(outcome, Outcome::Confirmed),
                Output::Cancel { .. } => panic!("cancelled registration"),
                Output::Prepare { .. } | Output::Protected { .. } => {
                    panic!("unexpected registration")
                }
                Output::SdpVersion {
                    version, dialog, ..
                } => {
                    assert_eq!(logs[i].borrow().scope.dialog, dialog);
                    assert!(trace.ceiling.replace(version).is_none());
                }
                Output::Declined(f) => panic!("dispatch declined {f:?}"),
                _ => panic!("unexpected effect"),
            }
        }
        if !dropping && traces.iter().all(|t| t.group) {
            for i in [0, 1] {
                assert!(pair.service.owns_voice(pair.owners[i]));
                pair.send(i, Command::DropAll);
            }
            dropping = true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    for (i, trace) in traces.iter().enumerate() {
        assert!(trace.active && trace.group && trace.done);
        assert!(pending_answer.is_none());
        assert_eq!(trace.ceiling, Some([3, 2][i]));
        assert_eq!((trace.invite, trace.ack, trace.start), (1, 1, 1));
        assert!(matches!(
            trace.sound[..],
            [
                client::MediaFlow::Changing,
                client::MediaFlow::Running(Some(_))
            ]
        ));
        assert!(pair.service.uncertain(pair.owners[i].slot).is_none());
        let log = logs[i].borrow();
        let (mut bye, mut stop) = (0, 0);
        for effect in &log.effects {
            match effect {
                Effect::Packet(_, text) if text.starts_with("BYE ") => bye += 1,
                Effect::Packet(_, _) => panic!("extra group packet"),
                Effect::Plan(steps) => {
                    for (command, data) in steps {
                        if *command == cp::Command::Media {
                            assert_eq!(data.first(), Some(&2));
                            stop += 1;
                        }
                    }
                }
                _ => (),
            }
        }
        assert_eq!((bye, stop), (1, 1));
        assert!(log.keys.windows(2).all(|p| p[0].serial < p[1].serial));
    }
    pair.finish();
}
