//! Test-only replay against generated fixtures. Output contains only verdicts.
#[path = "../tests/support/mod.rs"]
mod support;
use a22x_data_files::*;
use std::io::{self, BufRead};
use support::*;

const A: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const B: Binding = Binding {
    slot: Slot::Two,
    generation: 2,
};

fn unpack(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2));
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn decoded(s: &str) -> String {
    String::from_utf8(unpack(s)).unwrap()
}

fn configure(f: &Fixture) -> Files {
    let mut files = Files::open(Config {
        sms: f.dir("sms"),
        interface: Some(f.dir("interface")),
        settings: f.dir("settings"),
        markers: f.dir("markers"),
    })
    .unwrap();
    files.bind(A).unwrap();
    files.bind(B).unwrap();
    files
}

fn slot(s: Option<Slot>) -> u8 {
    s.map_or(0, Slot::number)
}

fn read(f: &Fixture, args: &[&str]) -> bool {
    for (name, data) in [
        "settings/data-sim",
        "sms/data_lane",
        "sms/state",
        "interface/ifalias",
        "settings/dns64",
    ]
    .into_iter()
    .zip(&args[..5])
    {
        if *data == "-" {
            if f.0.join(name).exists() {
                std::fs::remove_file(f.0.join(name)).unwrap()
            }
        } else {
            f.write(name, unpack(data));
        }
    }
    let mono: u64 = args[5].parse().unwrap();
    let flags: u32 = args[6].parse().unwrap();
    if flags & 1 != 0 {
        f.write("markers/a22x-data-off", "")
    }
    if flags & 2 != 0 {
        f.write("markers/a22x-radio-off", "")
    }
    let mut files = configure(f);
    let mut primary = Primary::default();
    if args[7] != "-" {
        primary.removed(args[7].parse().unwrap())
    }
    let result = files.snapshot((mono + 1000) * 1_000_000, mono * 1_000_000);
    let s = match result {
        Err(Error::Protocol) => return args[8] == "invalid",
        Err(_) => return false,
        Ok(s) => s,
    };
    let fresh = s.fresh(
        &mut primary,
        flags & 4 != 0,
        flags & 8 != 0,
        flags & 16 != 0,
    );
    let lane = match s.lane {
        Some(lane) => format!(
            "{},{},{},{},{},{}",
            lane.slot.number(),
            lane.phase,
            lane.want,
            lane.step,
            lane.fail,
            lane.switches
        ),
        None => "-".into(),
    };
    let session = match s.session {
        None => "-".to_owned(),
        Some(v) => format!(
            "{}/{}/{}",
            v.ipv6.map(|ip| ip.to_string()).unwrap_or_default(),
            v.ipv4.map(|ip| ip.to_string()).unwrap_or_default(),
            v.dns4
                .iter()
                .flatten()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
        ),
    };
    let dns = s
        .dns64
        .servers()
        .map(|ip| ip.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let result = format!(
        "{}|{}|{}|{}|{}|{}|{}|{}|{}",
        lane,
        slot(s.selected),
        slot(s.explicit),
        slot(s.owner),
        u8::from(s.mobile_enabled),
        u8::from(s.radio_on),
        session,
        dns,
        u8::from(fresh)
    );
    result == args[8]
}

fn store(f: &Fixture, args: &[&str]) -> bool {
    if args[0] != "-" {
        f.write("settings/data-sim", unpack(args[0]))
    }
    let selected = Slot::try_from(args[1].parse::<u8>().unwrap()).unwrap();
    let mut files = configure(f);
    let s = files.snapshot(1, 1).unwrap();
    let effect = Effect::Store(Store {
        op: Operation {
            binding: A,
            serial: 1,
        },
        selected,
    });
    files.apply(A, 1, 1, 1, effect, &s) == Ok(Outcome::Confirmed)
        && std::fs::read(f.0.join("settings/data-sim")).unwrap() == unpack(args[2])
        && !f.0.join("settings/data-sim.new").exists()
}

fn switch(f: &Fixture, args: &[&str]) -> bool {
    let binding = if args[0] == "1" { A } else { B };
    f.write("settings/data-sim", args[0]);
    if binding == A {
        f.write("sms/data_lane", LANE.replace("lane=0", "lane=1"))
    }
    let mut files = configure(f);
    let s = files.snapshot(1, 1).unwrap();
    let (name, user, password) = (decoded(args[2]), decoded(args[3]), decoded(args[4]));
    let apn = if binding == A {
        None
    } else {
        Apn::new(args[1].parse().unwrap(), &name, &user, &password).ok()
    };
    let effect = Effect::Switch {
        op: Operation { binding, serial: 1 },
        from: s.lane.unwrap(),
        apn,
    };
    let mut original = std::fs::read(f.0.join("sms/data_lane")).unwrap();
    let result = files.apply(binding, 1, 1, 1, effect, &s);
    let expected = if args[5] == "-" {
        result == Err(Error::InvalidIntent)
    } else {
        let bytes = unpack(args[5]);
        original.resize(original.len().max(bytes.len()), 0);
        original[..bytes.len()].copy_from_slice(&bytes);
        result == Ok(Outcome::Confirmed)
    };
    expected && std::fs::read(f.0.join("sms/data_lane")).unwrap() == original
}

fn main() {
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let (kind, payload) = line.split_once('\t').unwrap();
        let args: Vec<_> = payload.split('\t').collect();
        let f = Fixture::new();
        let ok = match kind {
            "R" => read(&f, &args),
            "S" => store(&f, &args),
            "W" => switch(&f, &args),
            _ => panic!("invalid fixture group"),
        };
        println!("{}", u8::from(ok));
    }
}
