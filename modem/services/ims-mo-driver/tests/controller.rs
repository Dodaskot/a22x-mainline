mod common;
use a22x_ims_adapters::worker::{
    link::{self, Reply},
    marker::{Bound, Store},
    registration::{Grant, ResultOf},
    service::{Intent, Service, Voice},
    session::{Network, Session},
    wire::{Command, Control},
    Clock, Slot,
};
use a22x_ims_mo_driver::{Binding, Error, Input, Output};
use common::*;
use std::io;

struct Memory;

impl Store for Memory {
    fn load(&self, _: Slot, _: u64) -> io::Result<Bound> {
        Ok(Bound::Clear)
    }
    fn write(&mut self, _: Slot, _: u64, _: Bound) -> io::Result<()> {
        Ok(())
    }
}

fn online(binding: Binding) -> Service<Memory> {
    let now = Clock::default();
    let mut service = Service::new(binding, now, Memory).unwrap();
    let local = "2001:db8::1".parse().unwrap();
    let peer = "2001:db8::2".parse().unwrap();
    let net = Network {
        lte: true,
        session: Session::new(local, peer, None),
    };
    let mut actions = Vec::new();
    service.sample(binding, now, net).unwrap();
    service.tick(binding, now, &mut actions).unwrap();
    let grant = Grant {
        lifetime: 600,
        peer,
        sole_aor: true,
        subscribe: true,
    };
    for result in [ResultOf::Granted(grant), ResultOf::Confirmed] {
        let ticket = service.registration().pending().unwrap();
        service.complete(ticket, now, result, &mut actions).unwrap();
    }
    assert!(service.registration().usable());
    actions.clear();
    let input = Command::Call {
        id: Some(44),
        number: NUMBER.into(),
    };
    service
        .commands(binding, now, vec![input], &mut actions)
        .unwrap();
    assert!(
        matches!(&actions[..], [Intent::Voice { serial:DIALOG, action:Voice::Dial{number,multi:false} }] if number == NUMBER)
    );
    service
}

fn frame(service: &mut Service<Memory>, body: &str, out: &mut Vec<Intent>) -> Result<Reply, Error> {
    let binding = service.registration().owner();
    let line = format!("{} {} {body}", binding.slot.number(), binding.generation);
    link::observe(
        service,
        Clock {
            boot_ns: READY,
            mono_ns: READY,
        },
        &line,
        out,
    )
}

#[test]
fn first_invite_is_permitted_once_and_worker_preserves_command_key() {
    for binding in [ONE, TWO] {
        let mut service = online(binding);
        let mut owner = Owner::new(binding, false);
        owner.prepare();
        let mut lines = Vec::new();
        let permit = frame(&mut service, "inviting 1", &mut lines).unwrap();
        assert!(matches!(permit, Reply::Permit(DIALOG)));
        let invite = owner.step(Input::Permit(matches!(permit, Reply::Permit(DIALOG))));
        assert!(
            matches!(&invite[..], [Output::Packet { answer:false, text,.. }] if text.starts_with("INVITE "))
        );
        owner.confirm();
        assert!(matches!(
            frame(&mut service, "inviting 1", &mut lines),
            Ok(Reply::Deny(DIALOG))
        ));
        assert!(matches!(
            frame(&mut service, "voice 1 fallback not-registered", &mut lines),
            Err(Error::Protocol)
        ));
        let progress = owner.step(Input::Packet(&response(183, "", "")));
        for report in reports(&progress) {
            frame(&mut service, &format!("voice 1 {report}"), &mut lines).unwrap();
        }
        let busy = owner.step(Input::Packet(&response(486, "", "")));
        assert!(packet(&busy).starts_with("ACK "));
        let end = owner.confirm();
        for report in reports(&end) {
            frame(&mut service, &format!("voice 1 {report}"), &mut lines).unwrap();
        }
        assert!(
            matches!(&lines[..], [Intent::Line(a),Intent::Line(b)] if a == "out 44 progress" && b == "out 44 ended busy")
        );
        owner.finish();
        assert!(owner.driver.done());
        assert_eq!(service.voice(), None);
    }
}

#[test]
fn in_flight_hangup_denies_permission_at_authoritative_worker() {
    for binding in [ONE, TWO] {
        let mut service = online(binding);
        let mut owner = Owner::new(binding, false);
        owner.prepare();
        let mut lines = Vec::new();
        service
            .commands(
                binding,
                Clock::default(),
                vec![Command::Control(Control::Hangup)],
                &mut lines,
            )
            .unwrap();
        let reply = frame(&mut service, "inviting 1", &mut lines).unwrap();
        assert!(matches!(reply, Reply::Deny(DIALOG)));
        let cancelled = owner.step(Input::Permit(matches!(reply, Reply::Permit(DIALOG))));
        assert_eq!(reports(&cancelled), ["ended local"]);
        assert!(cancelled
            .iter()
            .all(|v| !matches!(v, Output::Packet { .. })));
        let line = reports(&cancelled).pop().unwrap();
        frame(&mut service, &format!("voice 1 {line}"), &mut lines).unwrap();
        assert!(matches!(lines.last(),Some(Intent::Line(v)) if v == "out 44 ended local"));
        assert!(matches!(
            owner
                .driver
                .step(binding, DIALOG, READY, Input::Permit(true)),
            Err(Error::Stale)
        ));
        owner.finish();
        assert!(owner.driver.done());
    }
}

#[test]
fn cleanup_precedes_one_worker_exception_for_the_original_registration() {
    use a22x_ims_adapters::outgoing::{End, Report};
    use a22x_ims_mo_driver::Outcome;
    let now = Clock {
        boot_ns: READY,
        mono_ns: READY,
    };
    for binding in [ONE, TWO] {
        for invalid in [false, true] {
            let mut service = online(binding);
            let epoch = service.registration().epoch();
            let mut owner = Owner::new(binding, false);
            let reason = if invalid {
                service.inviting(binding, DIALOG).unwrap();
                owner.invite();
                let answer = response(200, &SDP.replace("AMR/", "other/"), "");
                assert!(packet(&owner.step(Input::Packet(&answer))).starts_with("ACK "));
                assert!(packet(&owner.confirm()).starts_with("BYE "));
                owner.confirm();
                End::InvalidMedia
            } else {
                // The ACK of an answered call is refused. An INVITE which never
                // left the phone is no reason, see the reference below.
                service.inviting(binding, DIALOG).unwrap();
                owner.invite();
                let answer = response(200, SDP, "");
                assert!(packet(&owner.step(Input::Packet(&answer))).starts_with("ACK "));
                owner.complete(Outcome::Rejected);
                End::RuntimeError
            };
            let report = Report::Ended(reason);
            let mut intents = Vec::new();
            assert!(matches!(
                owner
                    .driver
                    .publish(&mut service, epoch, now, report, &mut intents),
                Err(Error::Stale)
            ));
            assert!(matches!(owner.confirm().as_slice(), [Output::Plan { .. }]));
            let last = owner.confirm();
            assert!(matches!(last.as_slice(),[Output::Report(r)] if *r==report));
            assert!(matches!(
                owner
                    .driver
                    .publish(&mut service, epoch + 1, now, report, &mut intents),
                Err(Error::Stale)
            ));
            assert!(intents.is_empty());
            owner
                .driver
                .publish(&mut service, epoch, now, report, &mut intents)
                .unwrap();
            let lines = intents
                .iter()
                .filter_map(|x| match x {
                    Intent::Line(s) => Some(s.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(
                lines,
                [format!("out 44 {report}"), "unregistered error".into()]
            );
            assert!(service.voice().is_none() && !service.registration().usable());
            let mut retry = Vec::new();
            assert!(matches!(
                owner
                    .driver
                    .publish(&mut service, epoch, now, report, &mut retry),
                Err(Error::Stale)
            ));
            assert!(retry.is_empty());
        }
    }
}

fn failure_trace(binding: Binding, stage: &str) -> Vec<String> {
    use a22x_ims_adapters::cp;
    use a22x_ims_mo_driver::Outcome;
    let mut service = online(binding);
    let epoch = service.registration().epoch();
    let mut owner = Owner::new(binding, false);
    let mut result = Vec::new();
    let mut outputs = owner.step(Input::Tick);
    for _ in 0..16 {
        let mut next = None;
        for output in outputs {
            let (serial, label) = match output {
                Output::Plan { serial, plan } => {
                    let cmd = cp::State::new(binding)
                        .prepare(binding, serial, READY, plan)
                        .unwrap();
                    let name = match cmd.command {
                        cp::Command::Status => "prepare".into(),
                        cp::Command::Activity if cmd.data.as_slice() == [0] => "disable".into(),
                        cp::Command::CallList => cmd
                            .data
                            .get(5)
                            .map_or_else(|| "list None".into(), |n| format!("list {n}")),
                        _ => panic!("unexpected command"),
                    };
                    (serial, name)
                }
                Output::Inviting => {
                    service.inviting(binding, DIALOG).unwrap();
                    next = Some(Input::Permit(true));
                    continue;
                }
                Output::Packet { serial, text, .. } => {
                    (serial, text.split_ascii_whitespace().next().unwrap().into())
                }
                Output::Report(report) => {
                    let mut lines = vec![];
                    let now = Clock {
                        boot_ns: READY,
                        mono_ns: READY,
                    };
                    owner
                        .driver
                        .publish(&mut service, epoch, now, report, &mut lines)
                        .unwrap();
                    result.extend(lines.into_iter().filter_map(|line| match line {
                        Intent::Line(text) => Some(text),
                        _ => None,
                    }));
                    continue;
                }
                Output::Failed {
                    error: Error::Rejected,
                    uncertain: false,
                    ..
                } => continue,
                _ => panic!("unexpected effect"),
            };
            let outcome = if label == stage {
                Outcome::Rejected
            } else {
                Outcome::Confirmed
            };
            result.push(label);
            next = Some(Input::Complete { serial, outcome });
        }
        if let Some(input) = next {
            outputs = owner.step(input);
        } else if owner.driver.done() {
            return result;
        } else {
            let msg = if stage == "PRACK" {
                response(183, "", "RSeq: 11\r\n")
            } else {
                ok()
            };
            outputs = owner.step(Input::Packet(&msg));
        }
    }
    panic!("no terminal report");
}

#[test]
#[cfg_attr(
    target_arch = "aarch64",
    ignore = "set A22X_MO_ERRORS to host output of tests/reference.py --errors"
)]
fn known_failures_match_the_original_worker_on_both_slots() {
    let source = if let Some(path) = std::env::var_os("A22X_MO_ERRORS") {
        std::fs::read_to_string(path).unwrap()
    } else {
        let output = std::process::Command::new("python3")
            .args(["-I", "-S", "-B", "tests/reference.py", "--errors"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let mut rows = source.lines();
    for (lane, binding) in [("a22x-volte", ONE), ("a22x-volte2", TWO)] {
        for stage in ["prepare", "INVITE", "ACK", "PRACK"] {
            let mut fields = rows.next().unwrap().split('\t');
            assert_eq!(fields.next(), Some(lane));
            assert_eq!(fields.next(), Some(stage));
            let mut expected = fields.collect::<Vec<_>>();
            if stage == "prepare" {
                // The reference gave up a sound registration here, and the
                // next call had to go without IMS (SIM1, 22.12.2026). Now the
                // modem is asked twice, and then only the call ends, after
                // the same cleanup.
                let lost = expected.split_off(expected.len() - 2);
                assert_eq!(
                    lost,
                    ["out 44 ended failed:RuntimeError", "unregistered error"]
                );
                expected.push("out 44 fallback not-registered");
                expected.splice(2..2, ["disable", "prepare"]);
            }
            if stage == "INVITE" {
                // The same loss for a request which never left the phone. Now
                // only this call ends.
                let lost = expected.split_off(expected.len() - 2);
                assert_eq!(
                    lost,
                    ["out 44 ended failed:RuntimeError", "unregistered error"]
                );
                expected.push("out 44 ended failed:not-sent");
            }
            assert_eq!(failure_trace(binding, stage), expected, "{lane} {stage}");
        }
    }
    assert!(rows.next().is_none());
}
