//! The oracle extracts only policy ASTs. It never imports or starts the daemon.
use a22x_radio_core::{
    events::{Mode, Pending, Probe},
    flight::{airplane, port_ready},
    *,
};
use std::process::Command;

const MS: u64 = 1_000_000;
const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 2,
};

fn bit(text: &str) -> bool {
    match text {
        "1" => true,
        "0" => false,
        _ => panic!("invalid bit"),
    }
}

fn power(off: bool) -> Power {
    if off {
        Power::Off
    } else {
        Power::On
    }
}

fn active(text: &str) -> Pending {
    let mask: u8 = text.parse().unwrap();
    Pending {
        ussd: mask & 1 != 0,
        ussi_probe: mask & 2 != 0,
        ussi: mask & 4 != 0,
        cell_broadcast: mask & 8 != 0,
        cs_action: mask & 16 != 0,
    }
}

fn events(reader: &mut RadioEvents, v: &[&str]) {
    let current = reader.mode() == Mode::Watching;
    {
        let scan = match v[1] {
            "ok" | "invalid" | "no_watch" if current => reader.check(Probe::Current),
            "ok" | "invalid" | "no_watch" | "replace" if !current => reader.check(Probe::Opened {
                token: if v[1] == "invalid" { b"v2\n" } else { b"v1\n" },
                installed: v[1] != "no_watch",
            }),
            "failure" | "replace" => reader.check(Probe::Fault),
            "missing" => reader.check(Probe::Missing),
            "stop" => {
                reader.stop();
                None
            }
            "arm" => {
                reader.arm();
                None
            }
            "tick" => reader.tick(active(v[2])),
            "ready" => reader.ready(true, false, b"v1\n"),
            "bad" => reader.ready(true, false, b"v2\n"),
            "other" => reader.ready(false, false, b"v1\n"),
            "err" | "hup" | "nval" => reader.ready(true, true, b"v1\n"),
            _ => panic!("unknown event {v:?}"),
        };
        assert_eq!(scan.is_some(), bit(v[5]), "{v:?}");
        if let Some(scan) = scan {
            scan.finish(active(v[3]), v[4] != "0");
        }
    }
    let mode = match reader.mode() {
        Mode::Probing => "probe",
        Mode::Polling => "poll",
        Mode::Watching => "watch",
        Mode::Stopped => "stopped",
    };
    assert_eq!(mode, v[6], "{v:?}");
    assert_eq!(reader.timer_armed(), bit(v[7]), "{v:?}");
}

fn sample(time_ms: u64, disabled: bool, blocked: bool, off: bool, change: DataChange) -> Event {
    Event::Sample(Snapshot {
        monotonic_ns: time_ms * MS,
        idle: true,
        data_off: disabled,
        change,
        blocked,
        radio: power(off),
    })
}

fn flight(v: &[&str]) {
    let delta: i64 = v[1].parse().unwrap();
    let blocked_at = (20000 + delta) as u64;
    let (disabled, blocked, off) = (bit(v[2]), bit(v[3]), bit(v[4]));
    let mut state = State::default();
    for at in [10_000, 20_000.min(blocked_at), 20_000.max(blocked_at)] {
        let data = disabled && at >= 20_000;
        let change = if data && at == 20_000 {
            DataChange::Disable
        } else {
            DataChange::None
        };
        state
            .observe(
                ONE,
                at * MS,
                sample(at, data, blocked && at >= blocked_at, off, change),
            )
            .unwrap();
    }
    let now = 30_000 * MS;
    let observed = state
        .observe(
            ONE,
            now,
            sample(30_000, disabled, blocked, off, DataChange::None),
        )
        .unwrap();
    assert_eq!(
        observed,
        Update::Observed {
            awake: bit(v[6]),
            resumed: false
        },
        "{v:?}"
    );
    let ims = match v[5] {
        "-1" => Ims::Down,
        "-2" => Ims::Running,
        s => Ims::Stopping {
            since_monotonic_ns: now - s.parse::<u64>().unwrap() * MS,
        },
    };
    let intent = state
        .prepare(
            ONE,
            1,
            now,
            Request::Flight {
                ims,
                automatic_second: true,
            },
        )
        .unwrap();
    let result = match intent {
        Intent::Switch {
            power: Power::Off, ..
        } => "1",
        Intent::Switch {
            power: Power::On, ..
        } => "0",
        _ => "-1",
    };
    assert_eq!(result, v[7], "{v:?}");
}

fn follow(v: &[&str]) {
    let off = bit(v[1]);
    let mut state = State::default();
    let start = 30_000 * MS;
    let change = if off {
        DataChange::Disable
    } else {
        DataChange::None
    };
    state
        .observe(ONE, start, sample(30_000, off, off, !off, change))
        .unwrap();
    let action = state
        .prepare(
            ONE,
            1,
            start,
            Request::Flight {
                ims: Ims::Down,
                automatic_second: true,
            },
        )
        .unwrap();
    assert!(matches!(action, Intent::Switch { .. }));
    state
        .observe(
            ONE,
            start,
            Event::Result {
                serial: 1,
                outcome: Outcome::Confirmed,
            },
        )
        .unwrap();
    let at_ms = 30_000 + v[3].parse::<u64>().unwrap();
    let at = at_ms * MS;
    let asleep = !bit(v[6]);
    if !off && asleep {
        let next = Binding {
            slot: Slot::One,
            generation: 2,
        };
        state
            .observe(
                next,
                at,
                sample(at_ms, true, true, false, DataChange::Disable),
            )
            .unwrap();
    }
    state
        .observe(
            TWO,
            at,
            sample(at_ms, asleep, asleep, bit(v[2]), DataChange::None),
        )
        .unwrap();
    let request = Request::Follow {
        edge: 1,
        owns_name: bit(v[4]),
        port_ready: bit(v[5]),
    };
    let sent = state.prepare(TWO, 2, at, request);
    assert_eq!(
        matches!(
            sent,
            Ok(Intent::Switch {
                reason: Reason::Follow,
                ..
            })
        ),
        bit(v[7]),
        "{v:?}"
    );
    assert!(state.prepare(TWO, 3, at, request).is_err());
}

#[test]
fn matches_python_policy() {
    let data = Command::new("python3")
        .args(["-IB", "tests/oracle.py"])
        .output()
        .unwrap();
    assert!(
        data.status.success(),
        "{}",
        String::from_utf8_lossy(&data.stderr)
    );
    let mut reader = RadioEvents::default();
    let mut count = 0;
    for line in std::str::from_utf8(&data.stdout).unwrap().lines() {
        let v: Vec<_> = line.split_ascii_whitespace().collect();
        match v[0] {
            "RESET" => {
                reader = RadioEvents::default();
                continue;
            }
            "E" => events(&mut reader, &v),
            "F" => flight(&v),
            "S" => follow(&v),
            "D" => {
                let change = DataChange::requested(bit(v[1]), bit(v[2]));
                assert_eq!(
                    match change {
                        DataChange::None => "0",
                        DataChange::Enable => "1",
                        DataChange::Disable => "2",
                    },
                    v[3]
                );
            }
            "A" => assert_eq!(
                airplane(v[1..4].iter().map(|x| match *x {
                    "2" => None,
                    s => Some(bit(s)),
                })),
                bit(v[4])
            ),
            "P" => assert_eq!(
                port_ready(|name| if name == v[1] {
                    v[2].parse().ok()
                } else {
                    Some(match name {
                        "d17c_ready" => 1,
                        "sms_seen" | "sms_acked" => 5,
                        _ => 0,
                    })
                }),
                // The script refused SIM2 for good after the first deep sleep of
                // the phone. That is the one difference, see `port_ready`.
                bit(v[3]) || v[1] == "dpm_lost",
                "{v:?}"
            ),
            _ => panic!("bad oracle {line}"),
        }
        count += 1;
    }
    assert_eq!(count, 24953);
    println!("matched {count} Python policy observations");
}
