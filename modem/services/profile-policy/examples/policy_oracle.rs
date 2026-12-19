//! Test-only codec for generated synthetic cases in tests/differential.py.
use a22x_profile_policy::*;
use std::io::{self, BufRead};

fn optional(v: &str) -> Option<&str> {
    (v != "-").then_some(v)
}
fn flag(v: &str) -> bool {
    match v {
        "1" => true,
        "0" => false,
        _ => panic!("bad fixture flag"),
    }
}

fn profile(data: &str) -> Profile<'_> {
    let v: Vec<_> = data.split(',').collect();
    assert_eq!(v.len(), 24);
    Profile {
        connection: Connection {
            kind: optional(v[0]),
            interface_name: v[1],
            autoconnect: optional(v[2]).map(flag),
            priority: v[3].parse().unwrap(),
            linked: flag(v[4]),
        },
        gsm: Gsm {
            device_id: v[5],
            sim_id: v[6],
            sim_operator_id: v[7],
            network_id: v[8],
            home_only: flag(v[9]),
            auto_config: flag(v[10]),
            initial_eps_bearer_configure: flag(v[11]),
            apn: Apn::classify(optional(v[12])),
            has_initial_apn: flag(v[13]),
            has_device_uid: flag(v[14]),
            has_username: flag(v[15]),
            has_password: flag(v[16]),
            has_number: flag(v[17]),
        },
        ipv4: Ip {
            method: v[18],
            never_default: flag(v[19]),
        },
        ipv6: Ip {
            method: v[20],
            never_default: flag(v[21]),
        },
        marker: optional(v[22]),
        role: optional(v[23]),
    }
}

fn describe<P: AsRef<str>>(c: Choice<P>) -> String {
    let kind = format!("{:?}", c.kind).to_lowercase();
    format!("{kind},{},{}", c.path.as_ref(), u8::from(c.home_only))
}

fn preference(args: &[&str]) -> String {
    let v: Vec<_> = args[0].split(',').collect();
    let ctx = Context {
        device: v[0],
        sim: v[1],
        home: v[2],
        port: v[3],
        network: v[4],
        roaming: optional(v[5]).map(flag),
        active: optional(v[6]),
    };
    let names: Vec<_> = (0..args.len()).map(|i| i.to_string()).collect();
    let rows: Vec<_> = args[1..]
        .iter()
        .zip(&names)
        .map(|(data, name)| Row {
            path: name,
            profile: profile(data),
        })
        .collect();
    let mut flags = String::new();
    for row in &rows {
        flags.push(if marked(&row.profile) { '1' } else { '0' });
        flags.push(if auto(&row.profile, ctx.device) {
            '1'
        } else {
            '0'
        });
    }
    let choice = match prefer(&rows, ctx) {
        Ok(c) => describe(c),
        Err(Reject::HomeOnly) => "home-only".into(),
        Err(Reject::UnmatchedActive) => "unmatched-active".into(),
        Err(e) => format!("{e:?}").to_lowercase(),
    };
    let allowed = ctx
        .roaming
        .and_then(|roaming| {
            accepted(
                &rows,
                DevicePolicy {
                    device: ctx.device,
                    home: ctx.home,
                    roaming,
                },
            )
        })
        .map(describe);
    format!("{}|{}|{}", flags, choice, allowed.as_deref().unwrap_or("-"))
}

fn read(args: &[&str]) -> String {
    let op = Operation {
        binding: Binding {
            slot: Slot::Two,
            generation: 1,
        },
        serial: 1,
    };
    let policy = DevicePolicy {
        device: "fixture",
        home: "00101",
        roaming: false,
    };
    let mut state = ReadSettings::<u32>::start(op, 0, policy).unwrap();
    for (i, arg) in args.iter().enumerate() {
        let c = state.effect().unwrap();
        let data: Vec<_> = arg.split('|').collect();
        let paths: Vec<_> = data[1].split(',').filter(|s| !s.is_empty()).collect();
        let settings;
        let (source, reply) = match (data[0], c.effect) {
            ("O", Effect::GetNameOwner) => (Source::SameBus(DBUS), Reply::Owner(data[1])),
            ("P", Effect::ListConnections { owner }) => {
                assert_eq!(owner, data[2]);
                (Source::SameBus(data[2]), Reply::Paths(&paths))
            }
            ("G", Effect::GetSettings { owner, path }) => {
                assert_eq!((owner, path), (data[2], data[1]));
                settings = profile(data[4]);
                (
                    Source::SameBus(data[2]),
                    Reply::Settings {
                        profile: &settings,
                        stamp: data[3].parse().unwrap(),
                    },
                )
            }
            ("X", _) => (Source::DifferentBus, Reply::Failed(Error::Protocol)),
            ("F" | "T", _) => (Source::SameBus(DBUS), Reply::Failed(Error::Protocol)),
            _ => panic!("unexpected fixture request"),
        };
        let now = if data[0] == "T" { READ_NS } else { 1 };
        if let Some(done) = state.advance(c.ticket, now, source, reply).unwrap() {
            assert!(state.effect().is_none());
            // A malformed boolean fails during typed projection, before the
            // reference checks the same field in its final policy step.
            if data[0] != "F" {
                assert_eq!(i + 1, args.len());
            }
            return match done.result {
                Ok(value) => format!("{}|{}", value.owner, describe(value.choice)),
                Err(_) => "-".into(),
            };
        }
    }
    panic!("missing terminal decision")
}

fn catalogue(args: &[&str]) -> String {
    let keys: Vec<_> = args[2].split(',').filter(|s| !s.is_empty()).collect();
    match networks(
        args[0].as_bytes(),
        args[1].as_bytes(),
        (args[2] != "-").then_some(&keys),
    ) {
        Ok(entries) => entries.into_iter().collect::<Vec<_>>().join(","),
        Err(_) => "-".into(),
    }
}

fn main() {
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let (kind, payload) = line.split_once('\t').unwrap();
        let args: Vec<_> = payload.split('\t').collect();
        let output = match kind {
            "P" => preference(&args),
            "R" => read(&args),
            "N" => catalogue(&args),
            _ => panic!("bad synthetic input"),
        };
        println!("{output}");
    }
}
