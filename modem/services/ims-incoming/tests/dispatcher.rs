//! Drive the real dispatcher against both existing Python Service.incoming
//! implementations. Only the time, registration, entropy and receipts are fake.
#![cfg(target_os = "linux")]

#[path = "../../ims-dispatch/tests/support/mod.rs"]
#[allow(dead_code)]
mod support;

use a22x_ims_dispatch::{
    adapters::{sip, worker::wire::Control},
    client::{Event, EventKind, LegState, Loss, MediaFlow, Slot, Voice},
    cp, mt, ussi, Binding, Error, Feedback, Input, Outcome, Output, Ports, Source, Transmission,
    VoiceReport,
};
use a22x_ims_incoming::State;
use a22x_ims_ports::{Context, Entropy, Incoming};
use std::collections::VecDeque;
use std::process::Command;
use std::sync::Arc;
use support::Test;

const DIALOG: u64 = 11;

fn binding(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 7,
    }
}

struct Sample {
    owner: Binding,
    calls: usize,
    error: Option<Error>,
    bytes: [u8; 18],
}
impl Sample {
    fn new(owner: Binding) -> Self {
        let mut bytes = [0; 18];
        // Same deterministic tag, branch and CSeq as the Python fixture.
        for n in [3, 9, 17] {
            bytes[n] = 1;
        }
        Self {
            owner,
            calls: 0,
            error: None,
            bytes,
        }
    }
}
impl Entropy for Sample {
    fn fill(&mut self, binding: Binding, dest: &mut [u8]) -> Result<(), Error> {
        assert_eq!(binding, self.owner);
        self.calls += 1;
        if let Some(error) = self.error {
            return Err(error);
        }
        dest.copy_from_slice(&self.bytes);
        Ok(())
    }
}

fn context(owner: Binding, profile: &Arc<cp::Profile>) -> Context<'_> {
    let me = match owner.slot {
        Slot::One => "2001:db8::1",
        Slot::Two => "2001:db8::2",
    };
    Context {
        binding: owner,
        epoch: 1,
        dialog: DIALOG,
        now_ns: 0,
        registration: ussi::Registration {
            me,
            identity: support::AOR,
            domain: "ims.invalid",
            pcscf: "2001:db8::5",
            server: "example",
            contact: "<sip:local@example.invalid>",
            port: 5060,
            proxy_port: 5081,
            routes: &[],
        },
        ps: 5062,
        policy: sip::VoicePolicy::default(),
        profile,
        sdp_id: 42 + u64::from(owner.slot.number()),
        sdp_ver: 1,
    }
}

// This comparison fixes the origin and random values to the Python fixture.
// A registration starting at version 2 is exercised separately.
struct ReferencePort<'a> {
    context: Context<'a>,
    sample: Sample,
}
impl Ports for ReferencePort<'_> {
    fn incoming(
        &mut self,
        owner: Binding,
        epoch: u64,
        dialog: u64,
        invite: String,
        multi: bool,
    ) -> Result<mt::Config, Error> {
        assert_eq!(
            (owner, epoch, dialog),
            (
                self.context.binding,
                self.context.epoch,
                self.context.dialog
            )
        );
        State::new().incoming(self.context, invite, multi, &mut self.sample)
    }
}

fn profile(t: &mut Test) -> Arc<cp::Profile> {
    // Reuse the dispatcher's synthetic line-specific templates.
    t.port
        .incoming(t.binding, 1, DIALOG, String::new(), false)
        .unwrap()
        .profile
}

fn start(t: &mut Test, multi: bool) -> Vec<Output> {
    let line = profile(t);
    let mut port = ReferencePort {
        context: Context {
            now_ns: t.now,
            ..context(t.binding, &line)
        },
        sample: Sample::new(t.binding),
    };
    let event = support::event(
        t.binding,
        EventKind::Voice {
            dialog: DIALOG,
            action: Voice::Incoming { multi },
        },
    );
    let out = t.d.step(t.binding, t.now, 5000, event, &mut port).unwrap();
    assert_eq!(port.sample.calls, 1);
    out
}

fn decode(hex: &str) -> String {
    String::from_utf8(
        (0..hex.len())
            .step_by(2)
            .map(|n| u8::from_str_radix(&hex[n..n + 2], 16).unwrap())
            .collect(),
    )
    .unwrap()
}

fn oracle(slot: Slot) -> String {
    let dir = match slot {
        Slot::One => "a22x-volte",
        Slot::Two => "a22x-volte2",
    };
    let base = format!("../modem-userspace/root-usr/lib/a22x/lib/{dir}");
    let out = Command::new("python3")
        .args([
            "-I",
            "-B",
            "../ims-volte-in/tests/oracle.py",
            &base,
            &slot.number().to_string(),
            "dialog",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn packet(text: &str) -> Input<'_> {
    Input::Packet { epoch: 1, text }
}

fn offered(owner: Binding, invite: &str) -> Test {
    let mut t = Test::new(owner);
    t.online();
    assert!(matches!(t.take(packet(invite)).as_slice(),
              [Output::Observe { binding, value: Feedback::Incoming { epoch: 1 } }]
              if *binding == owner));
    t
}

fn receipt(t: &mut Test, i: cp::Intent, event: Option<&str>) -> Vec<Output> {
    assert_eq!(i.binding, t.binding);
    match event {
        Some("refused" | "failed") => {
            let token = i.token;
            assert!(t
                .take(Input::Cp(cp::Event::Sent {
                    token,
                    before_seq: t.seq
                }))
                .is_empty());
            t.seq += 1;
            return t.take(Input::Cp(cp::Event::Record {
                token,
                line: &support::record(&i, t.seq, false),
            }));
        }
        Some(v) if v.starts_with("sip:") => {
            let cancel = decode(&v[4..]);
            assert!(cancel.starts_with("CANCEL "));
            assert!(t.take(packet(&cancel)).is_empty());
        }
        Some("prepared" | "started") | None => {}
        _ => panic!("missing CP receipt"),
    }
    t.accept(i)
}

fn signal(t: &mut Test, action: &str, clock: &mut Option<u64>) -> Vec<Output> {
    let request = match action {
        "answer" => Voice::Control(Control::Answer),
        "busy" => Voice::Control(Control::Busy),
        "hangup" => Voice::Control(Control::Hangup),
        "rejected" => Voice::BindingRemoved(Loss::Rejected),
        s if s.starts_with("tick:") => {
            let at = s[5..].parse::<u64>().unwrap() * 1_000_000;
            t.now = *clock.get_or_insert(t.now) + at;
            return t.take(Input::Tick);
        }
        s if s.starts_with("sip:") => return t.take(packet(&decode(&s[4..]))),
        _ => panic!("unhandled event in synthetic scenario"),
    };
    t.worker(EventKind::Voice {
        dialog: DIALOG,
        action: request,
    })
}

fn compare(slot: Slot, line: &str) {
    let mut fields = line.split_ascii_whitespace();
    let name = fields.next().unwrap();
    let mut invite = decode(fields.next().unwrap());
    // Supply the synthetic registered identity for the binding-loss check.
    if name == "rejected" {
        invite = invite.replace(
            "Call-ID:",
            &format!("P-Called-Party-ID: <{}>\r\nCall-ID:", support::AOR),
        );
    }
    let mut actions = fields.next().unwrap().split(',').filter(|v| *v != "-");
    let mut expected = fields.next().unwrap().split(',').map(decode).peekable();
    let version = fields.next().unwrap().parse::<u64>().unwrap();
    let owner = binding(slot);
    let mut t = offered(owner, &invite);
    let mut work: VecDeque<_> = start(&mut t, false).into();
    let (mut clock, mut terminal, mut hidden) = (None, false, false);
    let (mut jobs, mut receipts) = (0, 0);
    let mut sound = Vec::new();
    for _ in 0..160 {
        let Some(output) = work.pop_front() else {
            if terminal {
                assert!(
                    expected.next().is_none() && actions.next().is_none(),
                    "{name}"
                );
                assert_eq!(jobs, receipts, "{name}");
                // Whatever the channel did, its end is told.
                assert!(
                    matches!(sound.last(), None | Some(MediaFlow::Stopped)),
                    "{name}"
                );
                assert_eq!(
                    hidden,
                    matches!(
                        name,
                        "codec" | "endpoint" | "refuse-prepare" | "cancel-prepare" | "qos-expired"
                    ),
                    "{name}"
                );
                return;
            }
            if t.d.deadline_ns().is_some_and(|at| at <= t.now) {
                work.extend(t.take(Input::Tick));
            } else {
                let action = actions
                    .next()
                    .unwrap_or_else(|| panic!("missing event in {name}"));
                work.extend(signal(&mut t, action, &mut clock));
            }
            continue;
        };
        match output {
            Output::ControlReceipt { key, .. } => {
                assert_eq!(key.binding, owner);
                receipts += 1;
            }
            Output::Cp(i) => {
                let mut event = None;
                if i.token.step == 0 {
                    jobs += 1;
                    let trace = expected.next().unwrap();
                    match trace.split_ascii_whitespace().next().unwrap() {
                        "start" | "prepare" => {
                            assert_eq!(i.command, cp::Command::CallInfo);
                            event = Some(actions.next().unwrap());
                        }
                        "list" | "clear" => assert_eq!(i.command, cp::Command::CallList),
                        "stop" => assert_eq!(i.command, cp::Command::Media),
                        "reset" => assert_eq!(i.command, cp::Command::Activity),
                        _ => panic!("unexpected plan for {name}"),
                    }
                }
                work.extend(receipt(&mut t, i, event));
            }
            Output::Send {
                key,
                source: Source::Voice(DIALOG),
                transmission:
                    Transmission::Packet {
                        epoch: 1,
                        answer,
                        text,
                    },
                ..
            } => {
                let direction = if answer { "sip" } else { "bye" };
                assert_eq!(
                    expected.next().unwrap(),
                    format!("{direction} {text}"),
                    "{name}"
                );
                work.extend(t.take(Input::Delivery {
                    key,
                    outcome: Outcome::Confirmed,
                }));
            }
            Output::Observe { binding, value } => {
                assert_eq!(binding, owner);
                let line = match value {
                    Feedback::Voice {
                        dialog: DIALOG,
                        report: VoiceReport::Incoming(n),
                    } => format!("say incoming {}", n.unwrap_or_default()),
                    Feedback::Voice {
                        dialog: DIALOG,
                        report: VoiceReport::Active,
                    } => "say active".to_string(),
                    Feedback::Voice {
                        dialog: DIALOG,
                        report: VoiceReport::Ended(end),
                    } => format!("say ended {end}"),
                    Feedback::Unannounced { dialog: DIALOG } => {
                        assert!(!hidden);
                        hidden = true;
                        // The dispatcher privately clears the unannounced
                        // dialog in place of publishing a terminal report.
                        if expected.peek().is_some_and(|s| s.starts_with("say ended ")) {
                            expected.next();
                        }
                        continue;
                    }
                    _ => panic!("unexpected report in {name}"),
                };
                assert_eq!(expected.next().unwrap(), line, "{name}");
            }
            Output::SdpVersion {
                binding,
                dialog: DIALOG,
                version: actual,
            } => {
                assert!(!terminal);
                terminal = true;
                assert_eq!((binding, actual), (owner, version), "{name}");
            }
            Output::Publish(Event {
                binding,
                serial: None,
                kind: EventKind::Media(flow),
            }) => {
                assert_eq!(binding, owner);
                sound.push(flow);
            }
            Output::Declined(f) => panic!("unexpected refusal in {name} {f:?}"),
            _ => panic!("unexpected output in {name}"),
        }
    }
    panic!("no completion for {name}");
}

#[test]
fn dispatcher_and_mt_driver_match_the_24_python_scenarios_on_each_slot() {
    for slot in Slot::ALL {
        let cases = oracle(slot);
        assert_eq!(cases.lines().count(), 24);
        for case in cases.lines() {
            compare(slot, case);
        }
    }
}

#[test]
fn slot_profile_live_port_and_origin_survive_context_transfer() {
    for slot in Slot::ALL {
        let owner = binding(slot);
        let line = profile(&mut Test::new(owner));
        let mut ctx = context(owner, &line);
        ctx.sdp_id = 0;
        ctx.sdp_ver = 79;
        ctx.policy.ringing = 89;
        ctx.registration.port = ctx.policy.client + 10;
        let mut sample = Sample::new(owner);
        sample.bytes[..10].fill(0xff);
        sample.bytes[10..].copy_from_slice(&900_u64.to_be_bytes());
        let mut port = State::new();
        let cfg = port
            .incoming(ctx, "verbatim".into(), true, &mut sample)
            .unwrap();
        assert_eq!(cfg.invite, "verbatim");
        assert_eq!(cfg.incoming.owner, owner);
        assert!(Arc::ptr_eq(&cfg.profile, &line));
        assert!(cfg.incoming.multi);
        assert_eq!(cfg.incoming.session.me.to_string(), ctx.registration.me);
        assert_eq!(cfg.incoming.session.sdp_id, 0);
        assert_eq!(cfg.incoming.session.sdp_ver, 79);
        assert_eq!(cfg.incoming.contact, ctx.registration.contact);
        assert_eq!(cfg.incoming.ringing_secs, 89);
        assert_eq!(cfg.incoming.tag, "a22xffffffff");
        assert_eq!(cfg.pc, ctx.registration.port);
        assert_eq!(cfg.security_verify, ctx.registration.server);
        assert_eq!(cfg.bye_branch, (1 << 48) - 1);
        assert_eq!(cfg.bye_cseq, 1000);
        assert_eq!(sample.calls, 1);
        ctx.dialog += 1;
        sample.bytes.fill(0);
        let cfg = port
            .incoming(ctx, String::new(), false, &mut sample)
            .unwrap();
        assert_eq!(cfg.bye_cseq, 100);
        assert_eq!(cfg.bye_branch, 0);
        assert_eq!(cfg.incoming.tag, "a22x0");
        assert_eq!(sample.calls, 2);
    }
}

#[test]
fn invalid_context_and_entropy_fail_closed_without_another_draw() {
    let owner = binding(Slot::Two);
    let line = profile(&mut Test::new(owner));
    let ctx = context(owner, &line);
    let mut sample = Sample::new(owner);
    let mut port = State::new();
    let mut check = |ctx, error| {
        assert_eq!(
            port.incoming(ctx, String::new(), false, &mut sample).err(),
            Some(error)
        );
    };
    check(Context { dialog: 0, ..ctx }, Error::Stale);
    check(Context { epoch: 0, ..ctx }, Error::Stale);
    check(
        Context {
            binding: Binding {
                generation: 0,
                ..owner
            },
            ..ctx
        },
        Error::Stale,
    );
    check(
        Context {
            sdp_ver: u64::MAX,
            ..ctx
        },
        Error::TooMany,
    );
    check(Context { sdp_ver: 0, ..ctx }, Error::InvalidArgs);
    for me in ["", "not-v6", "::", "::1", "ff02::1", "::ffff:0.0.0.0"] {
        let mut bad = ctx;
        bad.registration.me = me;
        check(bad, Error::InvalidArgs);
    }
    assert_eq!(sample.calls, 0);
    sample.error = Some(Error::Aborted);
    assert!(matches!(
        port.incoming(ctx, String::new(), false, &mut sample),
        Err(Error::Aborted)
    ));
    assert_eq!(sample.calls, 1);
    sample.error = None;
    sample.bytes.fill(0xff);
    let next = Context {
        dialog: ctx.dialog + 1,
        ..ctx
    };
    assert!(matches!(
        port.incoming(next, String::new(), false, &mut sample),
        Err(Error::Aborted)
    ));
    assert_eq!(sample.calls, 2);
}

mod registered;

mod parity;
