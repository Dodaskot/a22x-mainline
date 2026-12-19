//! Exercise the real service, MM backend and worker command types. The
//! unchanged Python source supplies decisions only, offline on the host.
mod support;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use support::*;

fn command(r: &mut Rig, action: &str) -> (String, Update<'static>) {
    use LegState::*;
    let (key, state, detail) = match action {
        "w" => (B, Waiting, Some("+555")),
        "m" => (A, Held, Some("manual")),
        "h" => (A, Held, None),
        "a" => (A, Active, None),
        "b" => (B, Active, None),
        "j" => (B, Held, None),
        "v" => (B, Held, Some("manual")),
        "e" => (A, Ended, None),
        "f" => (B, Ended, None),
        "k" => (A, Failed, None),
        "l" => (B, Failed, None),
        "t" => (LegKey { serial: 49, ..B }, Waiting, Some("+555")),
        "x" => (LegKey { serial: 52, ..A }, Waiting, Some("+555")),
        "n" => (B, Waiting, Some("invalid")),
        "z" => (B, Waiting, Some("555555555555555555555555555555555")),
        "y" => (B, Ended, Some("failed-remote")),
        "i" => (B, Waiting, None),
        "g" => (LegKey { serial: 52, ..A }, Active, None),
        "p" => (LegKey { serial: 52, ..B }, Waiting, Some("+555")),
        "q" => return ("-".into(), r.send(E::MultiDone)),
        _ => return request(r, action),
    };
    ("-".into(), r.leg(key, state, detail))
}

fn request(r: &mut Rig, action: &str) -> (String, Update<'static>) {
    let req = match action {
        "switch" => R::HoldAndAccept,
        "replace" => R::HangupAndAccept,
        "all" => R::HangupAll,
        _ => {
            let ids = r.s.list(&r.b, r.owner).unwrap();
            let Some(&id) = ids.get(usize::from(action.as_bytes()[1] - b'1')) else {
                return ("error".into(), Update::default());
            };
            match action.as_bytes()[0] {
                b's' => R::Start(id),
                b'd' => R::Hangup(id),
                b'a' => R::Answer(id),
                b'h' => R::SetHeld(id, true),
                b'r' => R::SetHeld(id, false),
                _ => panic!(),
            }
        }
    };
    let Ok(u) = r.req(req) else {
        return ("error".into(), Update::default());
    };
    let Some(i) = u.intent else {
        return ("-".into(), u);
    };
    let Intent::Ims(t) = i else {
        panic!("unexpected bearer")
    };
    let op = match r.start(t) {
        ims::Command::Dial(_) => "dial".into(),
        ims::Command::Answer => "answer".into(),
        ims::Command::Hangup => "hangup".into(),
        ims::Command::Multi { action, key } => {
            format!("multi:{action:?}:{}-{}", key.position, key.serial).to_lowercase()
        }
        ims::Command::DropAll => "multi:drop-all".into(),
        _ => panic!("unexpected worker command"),
    };
    (op, r.finish(t, Outcome::Confirmed))
}

fn group(line: Binding, f: &[&str]) -> (String, String) {
    let mut r = Rig::new(line, true);
    r.group();
    for op in f[1].split(',').filter(|v| !v.is_empty()) {
        assert_ne!(command(&mut r, op).0, "error", "setup {}", f[1])
    }
    let mask: u8 = f[3].parse().unwrap();
    r.s.registration(line, true, mask & 1 == 0, true).unwrap();
    r.s.set_gate(Gate {
        local_audio_ready: mask & 2 == 0,
        ..gate()
    });
    let active = r.s.active(&r.b).map(|p| p.1);
    let (result, u) = command(&mut r, f[2]);
    let ids = r.s.list(&r.b, line).unwrap();
    let path = |id: Option<Id>| id.map_or(0, |id| ids.iter().position(|i| *i == id).unwrap() + 1);
    let snap = r.s.audio_snapshot(&r.b).unwrap();
    let a = snap.calls();
    let states = ids
        .iter()
        .map(|&id| {
            let closing = a.list.iter().any(|c| c.id == id && c.closing);
            format!(
                "{}:{}:{}:{}:{}",
                r.state(id).mm(),
                r.why(id) as u32,
                r.b.object(id).unwrap().number,
                u8::from(r.s.can_hold(&r.b, id)),
                u8::from(closing)
            )
        })
        .collect::<Vec<_>>()
        .join(";");
    let summary = format!(
        "{states},{},{},{},{},{},{},{},{}",
        path(a.multi_pending),
        u8::from(a.multi_closing),
        u8::from(a.multi_draining),
        path(r.s.current_call(&r.b, line).unwrap()),
        path(r.s.active(&r.b).map(|p| p.1)),
        u8::from(r.s.owns_ims()),
        path(u.announce[0]),
        u8::from(active.is_some() && active == u.cancel_tones)
    );
    (result, summary)
}

fn single(line: Binding, f: &[&str]) -> (String, String, String) {
    let mut r = Rig::new(line, false);
    r.online();
    let id = match f[1] {
        "incoming" | "answer" | "live" => {
            let id = r.incoming();
            if f[1] != "incoming" {
                assert_eq!(request(&mut r, "a1").0, "answer");
                if f[1] == "live" {
                    let _ = r.send(E::Active);
                }
            }
            id
        }
        "draft" => r.draft(),
        stage => {
            let (id, dial) = r.dial();
            let _ = match stage {
                "dial" => Update::default(),
                "ring" => r.out(dial, CallEvent::Ringing),
                "active" => r.out(dial, CallEvent::Active),
                "ended" => r.out(dial, CallEvent::Ended("busy".into())),
                _ => panic!(),
            };
            id
        }
    };
    r.now += f[3].parse::<u64>().unwrap() * SECOND;
    let mask: u8 = f[4].parse().unwrap();
    r.s.set_gate(Gate {
        owns_bus_name: mask & 1 == 0,
        present: mask & 2 == 0,
        blocked: mask & 4 != 0,
        ..gate()
    });
    let before = r.b.unresolved();
    let result = request(&mut r, f[2]).0;
    let change = if f[1] == "answer" && f[2] == "d1" && mask == 0 {
        let answer = before.unwrap();
        assert_eq!(answer.action(), a22x_telephony::backend::Action::Answer);
        assert_eq!(answer.object(), id);
        assert_eq!(f[7], "Accept>Hangup");
        if r.now >= answer.deadline() {
            assert_eq!(result, "error");
            assert_eq!(r.b.unresolved(), Some(answer));
            assert!(r.s.action_pending(id));
            "Accept>Accept"
        } else {
            assert_eq!(result, "hangup");
            assert_eq!(r.b.unresolved(), None);
            assert_eq!(r.state(id), Phase::Ended);
            "Accept>Hangup"
        }
    } else {
        "-"
    };
    (result, r.state(id).mm().to_string(), change.into())
}

fn poll(f: &[&str]) -> String {
    let owner = if f[1] == "0" { ONE } else { TWO };
    let mut r = Rig::new(owner, false);
    let records: Vec<_> = f[2]
        .bytes()
        .enumerate()
        .map(|(i, code)| {
            let bytes: &[u8] = match code {
                b'r' => &[2, 2, 3],
                b'a' => &[2, 5, 3, 0, 0, 1, 3],
                b'e' => &[2, 5, 3, 0, 0, 1, 4],
                b'u' => &[4, 10, 2],
                _ => panic!(),
            };
            Row {
                sequence: i as u64 + 1,
                bytes,
            }
        })
        .collect();
    for count in [records.len(), 0] {
        assert_eq!(
            r.s.call_poll(&mut r.b, owner, r.now, Poll::Rows(&records), |u| {
                let _ = u.unwrap();
            })
            .unwrap(),
            count
        );
    }
    assert!(r
        .s
        .list(&r.b, if owner == ONE { TWO } else { ONE })
        .unwrap()
        .is_empty());
    let states: String =
        r.s.list(&r.b, owner)
            .unwrap()
            .into_iter()
            .map(|id| r.state(id).mm().to_string())
            .collect();
    format!("{},{states}", r.s.cursor(owner).unwrap().unwrap())
}

#[test]
fn unchanged_daemon_matches_synthetic_decisions() {
    let mut generator = Command::new("python3")
        .args(["-I", "-B", "tests/python_oracle.py"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let output = BufReader::new(generator.stdout.take().unwrap());
    let mut counts = [0usize; 3];
    let mut diffs = [0usize; 3];
    let mut stricter = 0;
    let trace = std::env::var_os("A22X_VOICE_TRACE").is_some();
    for line in output.lines() {
        let line = line.unwrap();
        let f: Vec<_> = line.split('|').collect();
        let owner = if f.last() == Some(&"0") { ONE } else { TWO };
        let mut change = None;
        let (kind, actual, expected) = match f[0] {
            "G" => (0, group(owner, &f), (f[4], f[5])),
            "S" => {
                let (op, phase, claim) = single(owner, &f);
                change = Some(claim);
                (1, (op, phase), (f[5], f[6]))
            }
            "P" => (2, (String::new(), poll(&f)), ("", f[3])),
            _ => panic!("invalid fixture"),
        };
        counts[kind] += 1;
        if trace {
            if let Some(claim) = &change {
                println!("VOICE|{line}|{}|{}|{claim}", actual.0, actual.1);
            } else {
                println!("VOICE|{line}|{}|{}", actual.0, actual.1);
            }
        }
        // The native API intentionally forbids replacing a timed out
        // Answer. Keep both outcomes under test, including the boundary.
        if kind == 1
            && f[1] == "answer"
            && f[2] == "d1"
            && matches!(f[3], "30" | "31")
            && f[4] == "0"
        {
            assert_eq!(expected, ("hangup", "7"));
            assert_eq!((actual.0.as_str(), actual.1.as_str()), ("error", "3"));
            assert_eq!(change.as_deref(), Some("Accept>Accept"));
            stricter += 1;
        } else if (actual.0.as_str(), actual.1.as_str()) != expected
            || change.as_deref().is_some_and(|s| s != f[7])
        {
            diffs[kind] += 1;
            if diffs[kind] <= 40 {
                eprintln!("delta {line} {actual:?}")
            }
        }
    }
    assert!(generator.wait().unwrap().success());
    eprintln!(
        "Python group={} single={} poll={} native_deadline_refusals={stricter} unexplained={diffs:?}",
        counts[0], counts[1], counts[2]
    );
    assert_eq!(counts, [6944, 1536, 2048]);
    assert_eq!(stricter, 4);
    assert_eq!(diffs, [0, 0, 0]);
}
