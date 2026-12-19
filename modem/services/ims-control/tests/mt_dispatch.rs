//! Exercise the real dispatcher and CP drivers with a synthetic peer.
//! Keep raw packets and private protocol contents out of test diagnostics.
mod common;
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../ims-dispatch/tests/support/mod.rs"]
mod fixture;

use a22x_ims_control::*;
use client::{Action, Kind, ResultOf, Voice, SECOND};
use common::*;
use dispatch::{adapters::sip::status, Feedback, Source, Transmission, VoiceReport};
use service::EventKind as Event;

fn request(method: &str) -> String {
    let (body, content) = if method == "INVITE" {
        ("v=0\r\no=- 100 1 IN IP6 2001:db8::8\r\ns=-\r\nc=IN IP6 2001:db8::8\r\nt=0 0\r\nm=audio 2304 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\na=sendrecv\r\n", "Content-Type: application/sdp\r\n")
    } else {
        ("", "")
    };
    format!("{method} sip:test@ims.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bK1\r\nFrom: <sip:000@example.invalid>;tag=peer\r\nTo: <sip:test@ims.invalid>\r\nContact: <sip:contact@example.invalid>\r\nCall-ID: mt@ims.invalid\r\nCSeq: 1 {method}\r\n{content}Content-Length: {}\r\n\r\n{body}",body.len())
}

fn confirmed(owner: Binding) -> (fixture::Test, Control) {
    let mut t = fixture::Test::new(owner);
    let mut c = Control::new(owner).unwrap();
    t.ready();
    t.grant();
    let ticket = t.ticket(2, Kind::Confirm);
    assert!(t
        .action(Action::Confirm {
            ticket,
            deadline_ns: t.now + 10 * SECOND
        })
        .is_empty());
    let mut effects = t.take(Input::Tick);
    for command in [
        cp::Command::Access,
        cp::Command::Status,
        cp::Command::Registration,
    ] {
        assert_eq!(effects.len(), 1);
        let step = reserve(&mut c, t.now, action(owner, effects.pop().unwrap()));
        let intent = c.authorize(step, t.now, 5000, t.seq).unwrap().intent;
        assert_eq!(intent.command, command);
        assert!(t
            .take(c.submitted(step, t.now, Outcome::Confirmed).unwrap())
            .is_empty());
        effects = match intent.wait {
            cp::Wait::Verdict { .. } => {
                t.seq += 1;
                let reply = ack(&intent, t.seq, true);
                t.take(c.record(step, t.now, &reply).unwrap())
            }
            cp::Wait::Delay => {
                t.now += 50_000_000;
                assert_eq!(c.timer(t.now), Ok(Some(Timer::Pump(owner))));
                t.take(Input::Tick)
            }
            _ => panic!("invalid registration wait"),
        };
    }
    let mut feedback = false;
    for o in effects {
        match o {
            Output::ControlReceipt { .. } => {
                assert!(matches!(
                    c.accept(t.now, action(owner, o)),
                    Ok(Effect::Receipt(_))
                ));
            }
            Output::Observe {
                value:
                    Feedback::Complete {
                        ticket: got,
                        result: ResultOf::Confirmed,
                    },
                ..
            } => {
                assert_eq!(ticket, got);
                feedback = true;
            }
            _ => panic!("unexpected confirmation output"),
        }
    }
    assert!(feedback && c.confirmed() && !c.published() && !t.d.online());
    (t, c)
}

#[test]
fn positive_cp_receipt_is_not_private_registration() {
    for owner in [ONE, TWO] {
        for public_first in [false, true] {
            let (mut t, mut c) = confirmed(owner);
            if public_first {
                c.observe(&public(owner, NoticeKind::Publish(Event::Registered)))
                    .unwrap();
            }
            assert_eq!(c.registered(), public_first);
            assert!(!t.d.online());
            // Diagnostic: an early packet handed directly to the offline
            // dispatcher elicits 480. The service reader owns this gap.
            let v = t.take(Input::Packet {
                epoch: 1,
                text: &request("INVITE"),
            });
            let [Output::Send {
                source: Source::Idle,
                transmission:
                    Transmission::Packet {
                        text, answer: true, ..
                    },
                ..
            }] = v.as_slice()
            else {
                panic!("unexpected early packet disposition");
            };
            assert_eq!(status(text), 480);
            println!("CP confirmed, public={public_first}, private=false, direct offline dispatcher 480, slot {}",owner.slot.number());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Ring,
    Cancel(cp::Command),
    Refused(cp::Command),
    Unknown(cp::Command),
}

fn collision(owner: Binding, public_first: bool, case: Case) {
    use cp::Command::{Activity, CallInfo, CallList};
    let (mut t, mut c) = confirmed(owner);
    if public_first {
        c.observe(&public(owner, NoticeKind::Publish(Event::Registered)))
            .unwrap();
    }
    t.action(Action::Registered { epoch: 1 });
    assert!(t.d.online());
    // The two registration notifications may arrive in either order. Once
    // the private one is in, the incoming path itself does not require the
    // user's public registration notification to be processed first.
    let offer = voice(
        owner,
        7,
        client::CallEvent::Fallback(client::Fallback::IncomingCollision),
    );
    c.observe(&offer).unwrap();
    let candidate = candidate(owner, 7, client::Fallback::IncomingCollision);
    let initial = t.take(Input::Packet {
        epoch: 1,
        text: &request("INVITE"),
    });
    assert!(matches!(
        initial.as_slice(),
        [Output::Observe {
            value: Feedback::Incoming { epoch: 1 },
            ..
        }]
    ));
    let mut pending: std::collections::VecDeque<_> = t
        .worker(Event::Voice {
            dialog: 1,
            action: Voice::Incoming { multi: false },
        })
        .into();
    let mut codes = vec![];
    let mut commands = vec![];
    let mut steps = vec![];
    let mut incoming = 0;
    let mut terminate = false;
    let mut unknown = None;
    let mut released = false;
    let mut unannounced = false;
    for _ in 0..64 {
        let Some(o) = pending.pop_front() else {
            if terminate {
                break;
            }
            t.now = t.d.deadline_ns().expect("expected CP progress");
            pending.extend(t.take(Input::Tick));
            continue;
        };
        match o {
            Output::Cp(i) => {
                let cmd = i.command;
                commands.push(cmd);
                let step = reserve(&mut c, t.now, action(owner, Output::Cp(i)));
                assert!(!steps.contains(&step));
                steps.push(step);
                assert!(matches!(
                    c.fallback(candidate, route(candidate)),
                    Err(Error::Stale)
                ));
                let intent = c.authorize(step, t.now, 5000, t.seq).unwrap().intent;
                if case == Case::Unknown(cmd) {
                    unknown = Some(step);
                    pending.extend(t.take(c.submitted(step, t.now, Outcome::Unknown).unwrap()));
                    continue;
                }
                let sent = c.submitted(step, t.now, Outcome::Confirmed).unwrap();
                pending.extend(t.take(sent));
                match intent.wait {
                    cp::Wait::Verdict { quick } => {
                        if case == Case::Cancel(cmd) && quick {
                            let queued = t.take(Input::Packet {
                                epoch: 1,
                                text: &request("CANCEL"),
                            });
                            assert!(queued.is_empty());
                        }
                        let due = c.deadline_ns().unwrap();
                        assert!(matches!(c.timer(due),Ok(Some(Timer::Read{step:r,..})) if step==r));
                        let old = ack(&intent, t.seq, false);
                        assert!(t.take(c.record(step, t.now, &old).unwrap()).is_empty());
                        t.seq += 1;
                        let reply = ack(&intent, t.seq, !quick || case != Case::Refused(cmd));
                        pending.extend(t.take(c.record(step, t.now, &reply).unwrap()));
                    }
                    cp::Wait::Delay => {
                        t.now += 50_000_000;
                        assert_eq!(c.timer(t.now), Ok(Some(Timer::Pump(owner))));
                        pending.extend(t.take(Input::Tick));
                    }
                    cp::Wait::Immediate => assert_eq!(cmd, CallList),
                }
            }
            Output::ControlReceipt { .. } => {
                let Effect::Receipt(r) = c.accept(t.now, action(owner, o)).unwrap() else {
                    panic!()
                };
                if let Some(f) = r.report.failure {
                    assert!(case == Case::Refused(f.command));
                    assert_eq!(f.verdict, cp::Verdict::Refused);
                } else {
                    assert!(r.report.all_ok());
                }
            }
            Output::Send {
                key,
                transmission:
                    Transmission::Packet {
                        text, answer: true, ..
                    },
                ..
            } => {
                codes.push(status(&text));
                pending.extend(t.take(Input::Delivery {
                    key,
                    outcome: Outcome::Confirmed,
                }));
            }
            Output::Observe {
                value:
                    Feedback::Voice {
                        dialog: 1,
                        report: VoiceReport::Incoming(number),
                    },
                ..
            } => {
                let v = t.worker(Event::Incoming(number));
                assert_eq!(v.len(), 1);
                let Output::Publish(event) = v.into_iter().next().unwrap() else {
                    panic!()
                };
                let n = public(event.binding, NoticeKind::Voice(event.kind));
                assert!(matches!(c.accept(t.now,n),Ok(Effect::Forward(Notice{
                    binding,kind:NoticeKind::Voice(Event::Incoming(_)),..
                })) if binding==owner));
                incoming += 1;
                terminate = true;
            }
            Output::Observe {
                value: Feedback::Unannounced { dialog: 1 },
                ..
            } => unannounced = true,
            Output::SdpVersion { .. } => {
                assert!(matches!(
                    c.accept(t.now, action(owner, o)),
                    Ok(Effect::Forward(_))
                ));
                released = true;
                terminate = true;
            }
            Output::Declined(f) if f.uncertain => {
                assert_eq!(f.source, Source::Control);
                assert_eq!(unknown.unwrap().key, f.key);
                assert!(matches!(
                    c.accept(t.now, action(owner, o)),
                    Ok(Effect::Forward(_))
                ));
                terminate = true;
            }
            _ => panic!("unexpected MT output"),
        }
    }
    assert!(pending.is_empty() && terminate);
    assert_eq!(incoming, usize::from(case == Case::Ring));
    assert_eq!(commands.first(), Some(&CallInfo));
    assert!(!codes.contains(&486));
    match case {
        Case::Ring => {
            assert_eq!(codes, [100, 180]);
            assert_eq!(commands, [CallInfo, Activity, CallList]);
            assert!(!unannounced && !released);
            assert!(c.drained());
            if !public_first {
                c.observe(&public(owner, NoticeKind::Publish(Event::Registered)))
                    .unwrap();
            }
            assert!(c.registered());
        }
        Case::Cancel(_) | Case::Refused(_) => {
            assert_eq!(
                codes,
                if matches!(case, Case::Cancel(_)) {
                    vec![100, 200, 487]
                } else {
                    vec![100, 480]
                }
            );
            assert!(unannounced && released && c.drained());
            let next = common::candidate(owner, 8, client::Fallback::NotRegistered);
            c.observe(&voice(owner, 8, client::CallEvent::Fallback(next.reason)))
                .unwrap();
            assert!(matches!(
                c.fallback(next, route(next)),
                Ok(fallback::Decision::Allow(_))
            ));
        }
        Case::Unknown(_) => {
            let step = unknown.unwrap();
            assert_eq!(codes, [100]);
            assert_eq!(c.uncertain(), Some(step));
            assert_eq!(t.d.uncertain(), Some((owner, step.key.serial)));
            assert!(matches!(
                c.authorize(step, t.now, 0, t.seq),
                Err(Error::Stale)
            ));
            assert!(t.d.stopped());
            t.d.reconcile(owner, step.key.serial, Outcome::Rejected)
                .unwrap();
            c.reconcile(step, Outcome::Rejected).unwrap();
            assert!(matches!(
                t.d.step(owner, t.now, 0, Input::Tick, &mut t.port),
                Err(Error::WrongState)
            ));
            assert!(!c.registered());
        }
    }
    c.observe(&offer).unwrap();
    assert!(matches!(
        c.fallback(candidate, route(candidate)),
        Err(Error::Stale)
    ));
}

#[test]
fn registered_incoming_reaches_ringing_once_or_stops_at_real_failure() {
    use cp::Command::{Activity, CallInfo};
    let mut cases = 0;
    for owner in [ONE, TWO] {
        for public_first in [true, false] {
            for case in [
                Case::Ring,
                Case::Cancel(CallInfo),
                Case::Cancel(Activity),
                Case::Refused(CallInfo),
                Case::Refused(Activity),
                Case::Unknown(CallInfo),
                Case::Unknown(Activity),
            ] {
                collision(owner, public_first, case);
                cases += 1;
            }
        }
    }
    assert_eq!(cases, 28);
    println!("MT dispatcher traces passed {cases}");
}
