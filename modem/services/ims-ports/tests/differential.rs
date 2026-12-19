mod support;
use a22x_ims_ports::{dispatch::Ports as _, *};
use std::process::Command;
use support::*;

fn reference(name: &str) -> String {
    if let Some(dir) = std::env::var_os("IMS_PORTS_TRACES") {
        return std::fs::read_to_string(
            std::path::PathBuf::from(dir).join(format!("{name}.trace")),
        )
        .unwrap();
    }
    let base = std::env::var("IMS_PORTS_REFERENCE")
        .unwrap_or_else(|_| "../modem-userspace/root-usr/lib/a22x/lib".to_string());
    let output = Command::new("python3")
        .args(["-I", "-B", "tests/oracle.py", &base, name])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn run(name: &str, binding: Binding) {
    let extra = "2001:db8::4".parse().unwrap();
    let local = session().local();
    let selected = session().primary();
    let cases = [
        None,
        Some(session()),
        Session::new(local, selected, Some(extra)),
        Session::new(local, extra, Some(selected)),
        Session::new(local, extra, session().backup()),
        Session::new(extra, selected, session().backup()),
    ];
    let mut p = Ports::new(Random, Recorder::default());
    p.grant(view(binding, 1, 12), 0, ready(false), ROWS)
        .unwrap();
    let mut counts = [0; 3];
    for line in reference(name).lines() {
        let v: Vec<_> = line.split_ascii_whitespace().collect();
        let n = |i: usize| v[i].parse::<u64>().unwrap();
        match v[0] {
            "network" => {
                let state = Availability {
                    registered: n(2) == 1,
                    network: Network {
                        lte: n(3) == 1,
                        session: cases[n(4) as usize],
                    },
                    cs_return_until_ns: (n(5) != 0).then(|| n(5)),
                };
                p.availability(binding, 1, n(1), state).unwrap();
                assert_eq!(p.usable(binding, 1), n(6) == 1);
                assert_eq!(p.registration(binding, 1).is_some(), n(6) == 1);
                counts[0] += 1;
            }
            "policy" => {
                let mut ports = Ports::new(Random, ());
                let mut snapshot = view(binding, 1, 12);
                snapshot.home = if v[1] == "-" { "" } else { v[1] };
                ports
                    .grant(snapshot, 0, ready(true), &[(HOME, v[2])])
                    .unwrap();
                let advertised = ports
                    .ussi_policy(binding, 1)
                    .map(|(_, m)| m.as_str())
                    .unwrap_or("-");
                assert_eq!(advertised, v[3]);
                assert!(ports.ussi_policy(binding, 1).is_none());
                counts[1] += 1;
            }
            "order" => {
                let mut ports = Ports::new(Random, Recorder::default());
                ports
                    .grant(view(binding, 1, 12), 0, ready(false), ROWS)
                    .unwrap();
                assert!(ports.endpoint(binding, 1).is_some());
                assert!(ports.registration(binding, 1).is_none());
                let mut phases = vec!["subscribe", "confirm"];
                if n(1) == 1 {
                    ports.availability(binding, 1, 0, ready(true)).unwrap();
                    assert!(ports.registration(binding, 1).is_some());
                    phases.push("registered");
                    if ports.ussi_policy(binding, 1).is_some() {
                        phases.push("ussi");
                    }
                } else {
                    ports.close(binding, 1).unwrap();
                    assert!(ports.ussi_policy(binding, 1).is_none());
                }
                assert_eq!(phases, &v[2..]);
                counts[2] += 1;
            }
            _ => panic!("unsupported oracle case"),
        }
    }
    assert_eq!(counts, [288, 12, 2]);
    eprintln!("{name} matched 288 availability, 12 policy and 2 CP ordering cases");
}

#[test]
fn sim_one() {
    run("a22x-volte", A);
}
#[test]
fn sim_two() {
    run("a22x-volte2", B);
}
