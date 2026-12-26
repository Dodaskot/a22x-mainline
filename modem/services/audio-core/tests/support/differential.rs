//! Only this test loads the isolated Python oracle. For QEMU, generate the same
//! rows on the host first and pass their path in A22X_AUDIO_TEST_ROWS.
use super::*;
use std::fmt::Write;

fn rows() -> String {
    if let Some(path) = std::env::var_os("A22X_AUDIO_TEST_ROWS") {
        return std::fs::read_to_string(path).unwrap();
    }
    let output = std::process::Command::new("python3")
        .args(["-I", "-B", "tests/support/reference.py"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn parse_batch(state: &mut State, now: u64, ids: [Id; 2], arg: &str) -> Update {
    let (layout, flags) = arg.split_once('/').unwrap_or((arg, ""));
    let list: Vec<_> = layout
        .split(',')
        .filter(|s| !s.is_empty())
        .enumerate()
        .map(|(i, value)| {
            let bearer = match value.as_bytes()[0] {
                b'c' => Bearer::Cs,
                b'i' => Bearer::Ims,
                b'm' => Bearer::MultiIms,
                _ => panic!("bad test input"),
            };
            let phase = Phase::try_from(i32::from(value.as_bytes()[1] - b'0')).unwrap();
            Call {
                closing: i == 0 && flags.contains('x'),
                ..call(ids[i], bearer, phase)
            }
        })
        .collect();
    state
        .observe(
            OWNER,
            now,
            Event::Calls(Calls {
                list: &list,
                volte_path: list.iter().find(|c| c.bearer != Bearer::Cs).map(|c| c.id),
                cs_action: flags.contains('s'),
                cs_closing: flags.contains('c'),
                multi_closing: flags.contains('x'),
                multi_draining: flags.contains('d'),
                multi_pending: flags.contains('p').then_some(ids[0]),
                peer_hold: false,
            }),
        )
        .unwrap()
}

fn helper_name(helper: Helper) -> char {
    match helper {
        Helper::Voice => 'v',
        Helper::Inhibit => 'w',
    }
}

#[test]
fn pinned_python_audio_methods() {
    let mut state = State::new(OWNER);
    let mut token = 0;
    let mut body = None;
    let mut ringback = false;
    let mut cases = 0;
    let mut events = 0;
    let mut terminal_stops = 0;
    let ids = ids(OWNER);
    for line in rows().lines() {
        if line == "reset" {
            cases += 1;
            state = State::new(OWNER);
            body = None;
            ringback = false;
            token = 0;
            continue;
        }
        events += 1;
        let f: Vec<_> = line.split('\t').collect();
        assert_eq!(f.len(), 11);
        let now = f[0].parse().unwrap();
        let arg = f[2];
        let on = arg.starts_with('1');
        let mut update = match f[1] {
            "calls" => parse_batch(&mut state, now, ids, arg),
            "tick" => state.observe(OWNER, now, Event::Tick).unwrap(),
            "auto" => {
                state
                    .should_probe(now, true)
                    .map_or_else(Update::default, |(session, call)| {
                        state
                            .observe(
                                OWNER,
                                now,
                                Event::Headset {
                                    session,
                                    call,
                                    connected: on,
                                    monotonic_ns: now,
                                },
                            )
                            .unwrap()
                    })
            }
            "poll" => {
                let session = state.session(Helper::Voice).unwrap();
                let text = match arg {
                    "-" => None,
                    "stale" => Some("1 reverted".to_owned()),
                    status => Some(format!("{token} {status}")),
                };
                state
                    .observe(
                        OWNER,
                        now,
                        Event::BluetoothPoll {
                            session,
                            status: text.as_deref(),
                        },
                    )
                    .unwrap()
            }
            method => {
                let request = match method {
                    "SetSpeaker" => Request::SetSpeaker(on),
                    "SetMute" => Request::SetMute(on),
                    "SetBluetooth" => bluetooth(if on { now } else { 0 }),
                    "keys" => Request::SendDtmf {
                        call: ids[0],
                        tones: arg,
                    },
                    _ => panic!("bad test method"),
                };
                state.prepare(OWNER, events, now, request).unwrap()
            }
        };
        let mut wire = String::new();
        let mut ops = String::new();
        let mut reply = None;
        loop {
            if let Some(r) = update.reply {
                assert_eq!(r.binding, OWNER);
                assert_eq!(r.serial, events);
                assert!(reply.replace(r.accepted).is_none());
            }
            let Some(effect) = update.effect else { break };
            let mut outcome = Outcome::Confirmed;
            match effect.command {
                Command::Control(c) => {
                    // Removing an already absent control is successful.
                    if arg.ends_with('!') && (body.is_some() || c.is_some()) {
                        outcome = Outcome::Rejected;
                    } else {
                        body = c;
                        if let Some(bt) = c.and_then(|ctl| ctl.bt) {
                            token = bt;
                        }
                    }
                }
                Command::Ringback(on) => ringback = on,
                Command::Start(session) => write!(ops, "+{}", helper_name(session.helper)).unwrap(),
                Command::PrepareReceive { .. } | Command::ActivateReceive(_) => {
                    panic!("legacy traces cannot authorize staged speech")
                }
                Command::Stop { session, grace_ms } => {
                    write!(ops, "-{}{grace_ms}", helper_name(session.helper)).unwrap()
                }
                Command::Dtmf { signal, .. } => {
                    for byte in signal.encode(&mut [0; 7]) {
                        write!(wire, "{byte:02x}").unwrap();
                    }
                }
            }
            update = result(&mut state, now, effect.ticket, outcome);
        }
        let p = state.properties();
        let props: String = [
            p.speaker,
            p.mute,
            p.bluetooth_requested,
            p.bluetooth_active,
            p.bluetooth_blocked,
        ]
        .iter()
        .map(|b| if *b { '1' } else { '0' })
        .collect();
        let publication =
            body.map_or_else(|| "-".to_owned(), |ctl| ctl.to_string().replace('\n', "/"));
        let accepted = match reply {
            Some(true) => "1",
            Some(false) => "0",
            None => "-",
        };
        assert_eq!(accepted, f[3], "reply at event {events}");
        assert_eq!(props, f[4], "properties at event {events}");
        assert_eq!(publication, f[5], "control at event {events}");
        assert_eq!(ringback, f[6] == "1", "ringback at event {events}");
        assert_eq!(state.tone_on(), f[7] == "1", "tone at event {events}");
        assert!(
            wire == f[8].trim_start_matches('-'),
            "wrong tone at event {events}"
        );
        if f[1] == "poll" && arg == "blocked" {
            // B requires immediate shutdown of a terminal media graph.
            assert_eq!(f[9], "-");
            assert_eq!(ops, "-v7500");
            terminal_stops += 1;
        } else {
            assert_eq!(
                if ops.is_empty() { "-" } else { &ops },
                f[9],
                "helpers at event {events}"
            );
        }
        assert_eq!(
            state.local_audio_ready(),
            f[10] == "1",
            "local at event {events}"
        );
    }
    println!("cases={cases} events={events} terminal_stops={terminal_stops}");
    assert_eq!((cases, events, terminal_stops), (417, 1096, 2));
}
