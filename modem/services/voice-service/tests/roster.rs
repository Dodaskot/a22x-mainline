//! Replay public D18 CS roster states. Every valid inventory reaches real
//! audio-core before the management observer. Rejected tables reach neither.
mod support;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use support::*;

fn table(outgoing: bool, state: u8, number: &str, other: Option<u8>) -> Vec<u8> {
    let mut row = vec![
        2,
        6,
        2,
        1 + u8::from(other.is_some()),
        0,
        0,
        1,
        u8::from(outgoing),
        state,
        0,
        number.len() as u8,
        0,
    ];
    row.extend_from_slice(number.as_bytes());
    if let Some(state) = other {
        row.extend_from_slice(&[0, 0, 2, 0, state, 0, 2, 0, b'5', b'5']);
    }
    row
}

fn start(owner: Binding, initial: &str, bits: u8) -> Option<Rig> {
    let (multi, managing, solicited) = (bits & 4 != 0, bits & 2 != 0, bits & 1 != 0);
    let primary = initial
        .split(';')
        .next()
        .unwrap()
        .split(',')
        .collect::<Vec<_>>();
    let pair = initial.contains(';');
    let outgoing = primary[1] == "2";
    let ringing = primary[0] == "-1" && primary[2] == "3";
    if (!multi && (pair || managing || solicited && !ringing))
        || (ringing && !solicited)
        || (managing && !matches!(primary[2], "4" | "5"))
    {
        return None;
    }
    let mut r = Rig::with_groups(owner, multi, false);
    if outgoing {
        let id = r.req(R::Create(primary[3])).unwrap().created.unwrap();
        let t = ticket(r.req(R::Start(id)).unwrap());
        let _ = r.cs_write(t);
        if primary[0] != "-1" {
            let _ = r
                .frame(
                    2,
                    &table(true, if primary[2] == "4" { 1 } else { 4 }, "", None),
                )
                .unwrap();
        }
    } else {
        let _ = r.frame(1, &[2, 2, 3]).unwrap();
        if !ringing {
            let _ = r
                .frame(
                    2,
                    &table(
                        false,
                        if primary[2] == "3" { 5 } else { 1 },
                        primary[3],
                        None,
                    ),
                )
                .unwrap();
        }
    }
    if pair {
        let _ = r.frame(3, &[2, 2, 3]).unwrap();
        let _ = r.frame(4, &table(outgoing, 1, "", Some(6))).unwrap();
        if primary[2] == "5" {
            let _ = r.frame(5, &table(outgoing, 2, "", Some(1))).unwrap();
        }
    }
    if managing {
        let Some(Intent::Cs(cs::Intent::Manage(c))) = r.req(R::HoldAndAccept).unwrap().intent
        else {
            panic!()
        };
        let _ = r
            .event(Event::Cs(cs::Event::Management {
                serial: c.serial,
                outcome: Outcome::Confirmed,
            }))
            .unwrap();
        if solicited {
            r.now += 800_000_000;
            assert!(matches!(
                r.event(Event::Tick).unwrap().intent,
                Some(Intent::Cs(cs::Intent::Read(_)))
            ));
        }
    } else if solicited && !ringing {
        assert!(matches!(
            r.frame(6, &[2, 2, 3]).unwrap().intent,
            Some(Intent::Cs(cs::Intent::Read(_)))
        ));
    }
    r.b.drain().for_each(drop);
    Some(r)
}

#[test]
fn apply_list_orders_the_real_media_batch_before_roster_management() {
    let mut generator = Command::new("python3")
        .args(["-I", "-B", "../voice-core/tests/python_oracle.py"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let trace = std::env::var_os("A22X_VOICE_TRACE").is_some();
    let (mut count, mut accepted, mut unchanged) = (0, 0, 0);
    for line in BufReader::new(generator.stdout.take().unwrap()).lines() {
        let line = line.unwrap();
        let f = line.split('|').collect::<Vec<_>>();
        if f[0] != "L" {
            continue;
        }
        for owner in [ONE, TWO] {
            let Some(mut r) = start(owner, f[1], f[2].parse().unwrap()) else {
                continue;
            };
            let data = (0..f[3].len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&f[3][i..i + 2], 16).unwrap())
                .collect::<Vec<_>>();
            let frame = cs::wire::Frame {
                sequence: 7,
                command: 0x0206,
                kind: 2,
                data: &data,
            };
            let mut observed = vec![];
            let mut audio = audio::State::new(owner);
            let result = r.s.observe_with_roster(
                &mut r.b,
                owner,
                r.now,
                Event::Cs(cs::Event::Frame(frame)),
                &mut |event| match event {
                    cs::RosterEvent::Audio(batch) => {
                        assert_eq!(batch.binding, owner);
                        let snapshot = AudioSnapshot::from_cs(batch).unwrap();
                        let calls = snapshot.calls();
                        let phases = calls
                            .list
                            .iter()
                            .map(|c| (c.phase as i32).to_string())
                            .collect::<String>();
                        let _audio_step = snapshot.apply(&mut audio, owner, r.now).unwrap();
                        observed.push(format!(
                            "audio:{phases}:{}:{}",
                            u8::from(calls.cs_action),
                            u8::from(calls.cs_closing)
                        ));
                    }
                    cs::RosterEvent::Changed {
                        binding,
                        switching,
                        closing,
                    } => {
                        assert_eq!(binding, owner);
                        observed.push(format!(
                            "changed:{}:{}",
                            u8::from(switching),
                            u8::from(closing)
                        ));
                    }
                },
            );
            let stages = observed.join(";");
            assert_eq!(stages, f[7], "{line}");
            assert_eq!(result.is_ok(), f[5] != "-", "{line}");
            if let Ok(u) = result {
                assert!(u.audio_changed);
                accepted += 1;
                if u.cs_transitions.iter().all(Option::is_none) {
                    unchanged += 1;
                }
            } else {
                assert_eq!(r.b.drain().count(), 0);
            }
            if trace {
                println!(
                    "VOICE|R|{}|{}|{}|{}|{}|{stages}",
                    owner.slot as u8, f[1], f[2], f[3], f[7]
                );
            }
            count += 1;
        }
    }
    assert!(generator.wait().unwrap().success());
    eprintln!(
        "paired complete roster steps={count} applied={accepted} no_state_changes={unchanged}"
    );
    assert_eq!(count, 20068);
    assert!(accepted > 0 && unchanged > 0);
}
