//! Independent synthetic reference, generated in memory by host Python.
mod support;
use a22x_telephony::backend::Direction;
use a22x_voice_core::{
    roster::{self, Call, Proof},
    wire,
};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use support::*;

fn decode(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn call<'a>(s: &'a str, id: Id) -> Call<'a> {
    let v: Vec<_> = s.split(',').collect();
    let phase = match v[2] {
        "1" => Phase::Dialing,
        "2" => Phase::Alerting,
        "3" => Phase::Incoming,
        "4" => Phase::Active,
        "5" => Phase::Held,
        "6" => Phase::Waiting,
        _ => panic!("invalid state"),
    };
    Call {
        id,
        ident: v[0].parse().ok(),
        direction: if v[1] == "1" {
            Direction::Incoming
        } else {
            Direction::Outgoing
        },
        phase,
        number: v[3],
    }
}

fn check_table(fields: &[&str], ids: &[Id; 2]) -> (String, String) {
    let live: Vec<_> = fields[1]
        .split(';')
        .enumerate()
        .map(|(i, s)| call(s, ids[i]))
        .collect();
    let p: u8 = fields[2].parse().unwrap();
    let proof = Proof {
        solicited: p & 1 != 0,
        managing: p & 2 != 0,
        multi: p & 4 != 0,
    };
    let packet = decode(fields[3]);
    let parsed = wire::parse_list(&packet);
    assert_eq!(parsed.is_ok(), fields[4] == "1");
    let Ok(rows) = parsed else {
        return ("-".into(), String::new());
    };
    let Ok(plan) = roster::plan(&live, &rows, proof) else {
        return ("-".into(), String::new());
    };
    let mut effects = Vec::new();
    let mut snapshot: Vec<_> = fields[1].split(';').map(str::to_owned).collect();
    for edit in plan.edits() {
        let ident = edit.ident.map_or(-1, i32::from);
        let mut number = edit.number.into_string();
        let phase = edit.phase.mm();
        let path = if let Some(id) = edit.id {
            let index = live.iter().position(|c| c.id == id).unwrap();
            let c = live[index];
            if number.is_empty() {
                number = c.number.to_owned();
            } else {
                effects.push(format!("number:{index}:{number}"));
            }
            let direction = if c.direction == Direction::Incoming {
                1
            } else {
                2
            };
            snapshot[index] = format!("{ident},{direction},{phase},{number}");
            index
        } else {
            let index = snapshot.len();
            effects.push(format!("add:{index}:1:{number}"));
            snapshot.push(format!("{ident},1,{phase},{number}"));
            index
        };
        effects.push(format!("state:{path}:{phase}:{}", edit.reason as u32));
        if edit.phase != Phase::Ended {
            effects.push(format!("announce:{path}"));
        }
    }
    (snapshot.join(";"), effects.join(";"))
}

// Replay every reachable starting combination using only public dispatch
// methods. The planner comparison above also covers deliberately impossible
// combinations, such as a management action with management disabled.
fn check_backend(fields: &[&str], ids: &[Id; 2], slot: Slot) -> bool {
    let calls: Vec<_> = fields[1]
        .split(';')
        .enumerate()
        .map(|(i, s)| call(s, ids[i]))
        .collect();
    let c = calls[0];
    let bits: u8 = fields[2].parse().unwrap();
    let multi = bits & 4 != 0;
    let managing = bits & 2 != 0;
    let solicited = bits & 1 != 0;
    let initial_ring = c.phase == Phase::Incoming && c.ident.is_none();
    if (!multi && (calls.len() > 1 || managing || solicited && !initial_ring))
        || (initial_ring && !solicited)
        || (managing && !matches!(c.phase, Phase::Active | Phase::Held))
    {
        return false;
    }
    let mut r = Rig::new(slot, multi);
    if c.direction == Direction::Outgoing {
        let Intent::Created(id) = r.request(Request::Create(c.number)).unwrap() else {
            panic!()
        };
        let t = ticket(r.request(Request::Start(id)).unwrap());
        let _ = r.receipt(t, Outcome::Confirmed);
        if c.ident.is_some() {
            let code = if c.phase == Phase::Active { 1 } else { 4 };
            let _ = r.list(&[row(1, 1, code, b"")]).unwrap();
        }
    } else {
        r.ring();
        if !initial_ring {
            let code = if c.phase == Phase::Incoming { 5 } else { 1 };
            let _ = r.list(&[row(1, 0, code, c.number.as_bytes())]).unwrap();
        }
    }
    if calls.len() == 2 {
        let _ = r.frame(0x0202, 3, &[]).unwrap();
        let d = u8::from(c.direction == Direction::Outgoing);
        let _ = r.list(&[row(1, d, 1, b""), row(2, 0, 6, b"55")]).unwrap();
        if c.phase == Phase::Held {
            let _ = r.list(&[row(1, d, 2, b""), row(2, 0, 1, b"55")]).unwrap();
        }
    }
    if managing {
        let Intent::Manage(op) = r.request(Request::HoldAndAccept).unwrap() else {
            panic!()
        };
        let _ = r
            .event(Event::Management {
                serial: op.serial,
                outcome: Outcome::Confirmed,
            })
            .unwrap();
        if solicited {
            r.now += 800 * MS;
            assert!(matches!(
                r.event(Event::Tick).unwrap().intent,
                Some(Intent::Read(_))
            ));
        }
    } else if solicited && !initial_ring {
        assert!(matches!(
            r.frame(0x0202, 3, &[]).unwrap().intent,
            Some(Intent::Read(_))
        ));
    }
    r.b.drain().for_each(drop);
    let outcome = r.frame(0x0206, 2, &decode(fields[3]));
    let expected = if fields[5] == "-" {
        assert!(outcome.is_err(), "unexpected commit for {fields:?}");
        assert_eq!(r.b.drain().count(), 0);
        fields[1]
    } else {
        assert!(
            outcome.is_ok(),
            "unexpected rejection for {fields:?} {outcome:?}"
        );
        fields[5]
    };
    assert_eq!(r.b.objects().count(), expected.split(';').count());
    for (spec, o) in expected.split(';').zip(r.b.objects()) {
        let mut v = spec.split(',');
        let _ident = v.next().unwrap();
        let direction = v.next().unwrap();
        let mm = v.next().unwrap().parse::<i32>().unwrap();
        let number = v.next().unwrap();
        let ObjectState::Call(state, _) = o.state else {
            panic!()
        };
        assert_eq!(o.owner, r.line);
        assert_eq!(o.direction == Direction::Incoming, direction == "1");
        assert_eq!(state.mm(), mm);
        assert_eq!(o.number, number);
    }
    true
}

fn compare_attempt(fields: &[&str], slot: Slot) -> &'static str {
    let mut r = Rig::new(slot, false);
    let req = match fields[1] {
        "Accept" => Request::Answer(r.ring().0),
        "Start" => Request::Start(r.create()),
        "Hangup" => Request::Hangup(r.ring().0),
        _ => panic!(),
    };
    let t = ticket(r.request(req).unwrap());
    let _ = r.receipt(t, Outcome::Unknown);
    r.now = fields[2].parse::<u64>().unwrap() * 1000 * MS;
    let result = r.request(req).unwrap_err().mm();
    assert_eq!(result, fields[3]);
    result
}

#[test]
fn unchanged_python_decisions_match_synthetic_rust() {
    let mut r = Rig::new(Slot::One, true);
    let (a, b) = r.pair();
    let mut generator = Command::new("python3")
        .args(["-I", "-B", "tests/python_oracle.py"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let output = BufReader::new(generator.stdout.take().unwrap());
    let mut counts = [0usize; 4];
    let trace = std::env::var_os("A22X_VOICE_TRACE").is_some();
    for (i, line) in output.lines().enumerate() {
        let line = line.unwrap();
        let fields: Vec<_> = line.split('|').collect();
        match fields[0] {
            "D" => {
                let number = String::from_utf8(decode(fields[1])).unwrap();
                let actual = wire::normalize(&number).unwrap_or_else(|e| format!("!{}", e.mm()));
                assert_eq!(actual, fields[2], "destination case {i}");
                counts[0] += 1;
            }
            "A" => {
                for slot in Slot::ALL {
                    let result = compare_attempt(&fields, slot);
                    if trace {
                        println!(
                            "VOICE|A|{}|{}|{}|{}|{}",
                            slot as u8, fields[1], fields[2], fields[3], result
                        );
                    }
                }
                counts[1] += 1;
            }
            "L" => {
                let (actual, effects) = check_table(&fields, &[a, b]);
                assert_eq!(actual, fields[5], "roster case {i}");
                // Field 7 is compared by the service's roster test.
                let expected = fields[6];
                assert_eq!(effects, expected, "ordered effects {i}");
                counts[2] += 1;
                let slot = Slot::ALL[i % 2];
                let submitted = check_backend(&fields, &[a, b], slot);
                counts[3] += usize::from(submitted);
                if trace {
                    println!(
                        "VOICE|L|{}|{}|{}|{}|{}|{}|{}|{}|{}",
                        slot as u8,
                        u8::from(submitted),
                        fields[1],
                        fields[2],
                        fields[3],
                        fields[5],
                        expected,
                        actual,
                        effects
                    );
                }
            }
            _ => panic!("bad fixture"),
        }
    }
    assert!(generator.wait().unwrap().success());
    assert!(counts[0] >= 1000 && counts[1] == 12 && counts[2] >= 18000 && counts[3] >= 8000);
    eprintln!(
        "matched Python outcomes: destinations={} attempts={} tables={} backend={}",
        counts[0], counts[1], counts[2], counts[3]
    );
}
