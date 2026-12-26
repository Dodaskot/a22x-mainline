//! Host differential probe. Input is a synthetic test language, never an
//! actual bus or file source. Cargo does not link this into the library.
#[path = "../tests/support/mod.rs"]
mod support;

use a22x_network_core::{
    nm::{Value::*, *},
    *,
};
use std::io::{self, BufRead, Write};
use support::*;

fn label(value: Option<Slot>) -> &'static str {
    match value {
        Some(Slot::One) => "1",
        Some(Slot::Two) => "2",
        None => "-",
    }
}

fn choice(a: u8, b: u8, fault: &str, wire: Option<(&str, &str, &str)>) -> String {
    // Feed the same abstract slot assignments through each profile scheme.
    let devices = ["", DEVICE_IDS[0], DEVICE_IDS[1], "unknown"];
    let ports = ["", PORTS[0], PORTS[1], "unknown"];
    let rows = [a, b];
    let mut con = rows.map(|r| {
        [
            ("type", Text("gsm")),
            ("autoconnect", Bool(r & 4 != 0)),
            ("interface-name", Text(ports[(r & 3) as usize])),
        ]
    });
    let mut gsm = rows.map(|r| {
        [
            ("device-id", Text(devices[(r & 3) as usize])),
            ("sim-id", Text("")),
        ]
    });
    if let Some((device, port, id)) = wire {
        con[0][2].1 = Text(port);
        gsm[0] = [("device-id", Text(device)), ("sim-id", Text(id))];
    }
    let ip = rows.map(|r| {
        [
            ("method", Text("auto")),
            ("route-metric", I64(if r & 8 != 0 { 1040 } else { 1050 })),
        ]
    });
    let sections = [0, 1].map(|i| {
        [
            ("connection", &con[i][..]),
            ("gsm", &gsm[i][..]),
            ("ipv4", &ip[i][..]),
        ]
    });
    let paths = [PROFILE, "/org/freedesktop/NetworkManager/Settings/12"];
    let mut connections = [0, 1].map(|i| Connection {
        path: paths[i],
        version: 5,
        rechecked: Some(5),
        sections: &sections[i],
    });
    let mut owner = OWNER;
    match fault {
        "owner" => owner = ":1.31",
        "duplicate" => connections[1].path = PROFILE,
        "edit" => connections[0].rechecked = Some(6),
        "path" => connections[0].path = "/unexpected",
        "ok" => (),
        _ => panic!(),
    }
    let Ok(result) = nm_choice(OWNER, &connections, owner) else {
        return "error".into();
    };
    let [a, b] = result.enabled().map(|b| match b {
        Some(true) => "1",
        Some(false) => "0",
        None => "-",
    });
    let [x, y] = result
        .paths()
        .map(|p| p.and_then(|s| s.rsplit('/').next()).unwrap_or("-"));
    format!("{} {a} {b} {x} {y}", label(result.selected()))
}

fn edit(mut f: Fixture, field: &str) -> Fixture {
    match field {
        "ok" => (),
        "wwan" => f.online = false,
        "managed" => f.managed = false,
        "auto" => f.auto = false,
        "owner" => f.owner = ":1.99",
        "version" => {
            f.version = 3;
            f.rechecked = 3;
        }
        "zero" => {
            f.version = 0;
            f.rechecked = 0;
        }
        "during" => f.rechecked = 3,
        "ip" => f.ip = "other",
        "type" => f.state = 20,
        "stage" => f.stage = 3,
        "uuid" => f.uuid = "bad",
        "other" => f.sim = "other",
        "none" => f.profile_device = "",
        "both" => f.second = true,
        "unpinned" => {
            f.profile_device = "";
            f.profile_port = "";
            f.second = true;
        }
        "home" => f.home_only = true,
        "id" => f.id = "test-different",
        "port" => f.port = "other",
        "udi" => f.udi = "other",
        _ => panic!(),
    }
    f
}

fn prepare(field: &str, home: bool, last: bool) -> Result<u64, Error> {
    let mut p = Preparation::default();
    let f = Fixture::new(Slot::Two);
    let op = p.begin(TWO, 9, 0, OWNER, OWNER, home)?;
    f.checked(&mut p, op, 1)?;
    p.repeat(op, 2)?;
    let changed = edit(f, field);
    if last { f } else { changed }.checked(&mut p, op, 3)?;
    p.start_recheck(op, 4)?;
    changed.finish(&mut p, op, 5)
}

fn recover(mode: &str, field: &str, reason: u32, resumed: bool) -> Result<&'static str, Error> {
    let mut r = Recovery::default();
    let mut f = Fixture::new(Slot::One);
    if mode == "watch" {
        f.reason = reason;
        return edit(f, field).recover(&mut r, 1, 1, Mode::Watch, 10);
    }
    f.recover(&mut r, 1, 1, Mode::Watch, 10)?;
    if resumed {
        f.recover(&mut r, 2, 2, Mode::Down, 11)?;
        r.observe(
            ONE,
            3,
            Event {
                serial: 2,
                outcome: Outcome::Confirmed,
            },
        )?;
    }
    if mode == "up" {
        f.state = 30;
        f.ip = "";
    }
    f.reason = reason;
    edit(f, field).recover(
        &mut r,
        3,
        4,
        if mode == "down" { Mode::Down } else { Mode::Up },
        11,
    )
}

fn poll(raw: &str) -> String {
    let mut state = State::default();
    let mut result = String::new();
    for (i, tick) in raw.split(',').enumerate() {
        let v: Vec<u64> = tick.split('/').map(|x| x.parse().unwrap()).collect();
        let now = v[0] * 1_000_000;
        let serial = i as u64 + 1;
        let binding = if v[1] == 2 {
            Binding {
                generation: v[3],
                ..TWO
            }
        } else {
            ONE
        };
        let lane = Lane {
            slot: if v[2] == 2 { Slot::Two } else { Slot::One },
            phase: 5,
            want: v[6],
            step: 0,
            fail: v[7],
            switches: 0,
        };
        let secondary = (v[4] != 0).then_some(Secondary {
            card: binding,
            ready: true,
            packet_state: 2,
            rat: PacketRat::Other(0),
            profile: ProfileWork::Submitted(binding),
        });
        let view = View {
            lane: Some(lane),
            selected: Some(binding.slot),
            present: true,
            blocked: v[5] != 0,
            secondary,
        };
        let req = Request {
            current: view,
            confirmed: Some(view),
            session: true,
            apn: Some(Apn::new(6, "example", "", "").unwrap()),
            ..Request::default()
        };
        let intent = state.prepare(binding, serial, now, req).unwrap();
        let code = match intent {
            Intent::Idle => '.',
            Intent::Switch { op, .. } => {
                if op.binding.slot == Slot::One {
                    '1'
                } else {
                    '2'
                }
            }
            Intent::Connect { .. } => 'c',
        };
        if code != '.' {
            state
                .observe(
                    binding,
                    now,
                    Event {
                        serial,
                        outcome: Outcome::Confirmed,
                    },
                )
                .unwrap();
        }
        result.push(code);
    }
    result
}

fn dispatch(line: &str) -> String {
    let args: Vec<_> = line.split('\t').collect();
    match args.as_slice() {
        ["lane", s, raw] => {
            let input = match *s {
                "missing" => Setting::Missing,
                "fault" => Setting::Invalid,
                _ => Setting::Text(s),
            };
            let selected = data_choice(input);
            let lane = Lane::parse(raw);
            format!(
                "{} {} {}",
                label(selected),
                label(lane.map(|l| l.slot)),
                label(data_owner(lane, selected))
            )
        }
        ["primary", a, b, c, d] => {
            primary_state(*a == "1", *b == "1", *c == "1", *d == "1").to_string()
        }
        ["fresh", removed, now, raw] => {
            let mut p = Primary::default();
            p.removed(removed.parse().unwrap());
            u8::from(p.fresh(
                now.parse().unwrap(),
                false,
                false,
                true,
                Status::parse(raw).unwrap(),
            ))
            .to_string()
        }
        ["choice", a, b, fault] => choice(a.parse().unwrap(), b.parse().unwrap(), fault, None),
        ["wire", device, port, id] => choice(12, 0, "ok", Some((device, port, id))),
        ["prepare", name, home, last] => {
            u8::from(prepare(name, *home == "1", *last == "1").is_ok()).to_string()
        }
        ["recover", mode, name, reason, resumed] => {
            recover(mode, name, reason.parse().unwrap(), *resumed == "1")
                .unwrap_or("error")
                .into()
        }
        ["poll", raw] => poll(raw),
        _ => panic!("unexpected synthetic case"),
    }
}

fn main() {
    let stdout = io::stdout();
    let mut output = io::BufWriter::new(stdout.lock());
    for line in io::stdin().lock().lines() {
        writeln!(output, "{}", dispatch(&line.unwrap())).unwrap();
    }
}
