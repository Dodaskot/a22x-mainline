//! Development host oracle. ARM64 payloads have no Python dependency.
#![cfg(target_arch = "x86_64")]
use a22x_bearer_core::*;
use std::fmt::Display;
use std::process::Command;

fn n(value: &str) -> u32 {
    value.parse().unwrap()
}

fn decode(hex: &str) -> Vec<u8> {
    (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

fn ip<A: Display + Copy, const N: usize>(value: Option<StaticIp<A, N>>) -> String {
    let Some(s) = value else {
        return "0 - - - - -".into();
    };
    let optional = |v: Option<A>| v.map_or("-".to_owned(), |x| x.to_string());
    format!(
        "2 {} {} {} {} {}",
        s.address,
        s.prefix,
        optional(s.gateway),
        s.mtu,
        optional(s.dns[0])
    )
}

fn family(words: &[&str]) {
    let session = Session::parse(match words[1] {
        "0" => "",
        "1" => "test :: v4=192.0.2.17 dns4=192.0.2.53",
        "2" => "test 2001:db8::17",
        "4" => "test 2001:db8::17 v4=192.0.2.17 dns4=192.0.2.53",
        _ => unreachable!(),
    })
    .unwrap();
    let result = select_family(
        session,
        Family::requested(n(words[2])).unwrap(),
        Family::requested(n(words[3])).unwrap(),
    );
    if words[4] == "0" {
        assert_eq!(result, Err(Error::WrongState));
    } else {
        let config =
            bearer_config(session, Dns64::parse(b"2001:db8::53"), result.unwrap()).unwrap();
        let data = format!(
            "{} {} {} {}",
            config.family.unwrap() as u32,
            config.interface,
            ip(config.ipv4),
            ip(config.ipv6)
        );
        // Intended difference: IPv6 alone out of a dual session had no
        // resolver at all in Python, and nothing could be opened.
        let mut expected = words[4..].join(" ");
        if words[1] == "4" && config.ipv4.is_none() {
            assert_eq!(expected.pop(), Some('-'));
            expected.push_str("2001:db8::53");
        }
        assert_eq!(data, expected);
    }
}

fn grant(words: &[&str]) {
    let slot = Slot::ALL[n(words[2]) as usize];
    let binding = Binding {
        slot,
        generation: 1,
    };
    let packet = n(words[5]) as i32;
    let advertised = n(words[6]);
    let sample = if words[7] == "0" {
        None
    } else if slot == Slot::One {
        let row = format!("registered=3 state={packet} stop=0 blocked=0 error=0 finished=0");
        Registration::primary(binding, advertised, &row)
    } else {
        Some(Registration {
            binding,
            packet,
            advertised,
        })
    };
    let grant = data_grant(
        binding,
        n(words[3]).try_into().unwrap(),
        n(words[4]).try_into().unwrap(),
        sample,
    );
    assert_eq!(grant.map_or(0, |v| v as u32), n(words[1]));
}

fn options(words: &[&str]) {
    let props: Vec<_> = words[2..]
        .iter()
        .map(|field| {
            let (key, value) = field.split_once('=').unwrap();
            let (kind, raw) = value.split_at(1);
            let wire = match kind {
                "b" => Value::Bool(raw == "1"),
                "u" => Value::U32(n(raw)),
                _ => Value::Other,
            };
            (key, wire)
        })
        .collect();
    let result = match connection_options(&props) {
        Ok(o) => format!("{}/{}", o.roaming as u32, o.family.map_or(0, |v| v as u32)),
        Err(e) => e.mm().to_owned(),
    };
    assert_eq!(result, words[1], "{props:?}");
}

fn status(words: &[&str]) {
    let mask = n(words[2]);
    let result = simple_status(StatusInput {
        state: words[1].parse().unwrap(),
        signal_quality: (73, true),
        access_technologies: 16384,
        current_bands: if mask & 1 == 0 { &[] } else { &[31] },
        registration: (mask & 2 != 0).then_some(0),
        operator_code: if mask & 4 == 0 { "" } else { "00101" },
        operator_name: if mask & 8 == 0 { "" } else { "Test" },
    });
    let present = [
        result.current_bands.is_some(),
        result.registration.is_some(),
        result.operator_code.is_some(),
        result.operator_name.is_some(),
        result.signal_quality.is_some(),
        result.access_technologies.is_some(),
    ];
    let bits = present
        .iter()
        .enumerate()
        .fold(0, |m, (i, yes)| m | (u32::from(*yes) << i));
    assert_eq!((result.state, bits), (n(words[3]), n(words[4])));
}

fn lane(w: &[&str]) {
    let index = n(w[2]) as usize;
    let slot = Slot::ALL[index];
    let other = Slot::ALL[1 - index];
    let peer = Binding {
        slot: other,
        generation: 1,
    };
    let binding = Binding {
        slot,
        generation: 1,
    };
    let mut device = State::default();
    let up = Snapshot {
        selected: Some(other),
        owner: Some(other),
        session: Some(Session::parse("test 2001:db8::1").unwrap()),
        present: true,
        visible: true,
        mobile_enabled: true,
        radio_on: true,
        peer_idle: true,
        ..Default::default()
    };
    let _ = device.observe(peer, 0, Event::Snapshot(up)).unwrap();
    if w[6] == "1" {
        let _ = device.prepare(peer, 1, 0, Request::BearerConnect).unwrap();
        let result = Event::Completed {
            serial: 1,
            outcome: Outcome::Confirmed,
            activation: None,
            snapshot: up,
        };
        let _ = device.observe(peer, 0, result).unwrap();
    }
    if w[7] == "0" {
        let _ = device.observe(peer, 0, Event::Switched).unwrap();
    }
    let data = Snapshot {
        owner: Slot::ALL.get(n(w[3]) as usize).copied(),
        selected: Some(slot),
        mobile_enabled: w[4] == "1",
        radio_on: w[5] == "1",
        peer_idle: w[8] == "1",
        ..up
    };
    let _ = device.observe(binding, 0, Event::Snapshot(data)).unwrap();
    assert_eq!(device.available(slot), w[1] == "1", "{w:?}");
}

#[test]
fn python_reference() {
    let reference = Command::new("python3")
        .args(["-IB", "tests/reference.py"])
        .output()
        .unwrap();
    assert!(
        reference.status.success(),
        "{}",
        String::from_utf8_lossy(&reference.stderr)
    );
    let rows = String::from_utf8(reference.stdout).unwrap();
    let mut cases = 0;
    for line in rows.lines() {
        let words: Vec<_> = line.split_ascii_whitespace().collect();
        match words[0] {
            "O" => options(&words),
            "G" => grant(&words),
            "F" => family(&words),
            "S" => status(&words),
            "L" => lane(&words),
            "P" => {
                let state =
                    secondary_state(words[1].parse().unwrap(), n(words[2]), words[3] == "1");
                assert_eq!(state, words[4].parse::<i32>().unwrap());
                assert_eq!(SUPPORTED_IP_FAMILIES, n(words[5]));
            }
            "D" => {
                let dns = Dns64::parse(&decode(words[1]));
                let actual = dns.servers().map(|s| s.to_string()).collect::<Vec<_>>();
                assert_eq!(actual, &words[2..]);
            }
            "E" => {
                let epoch =
                    |v: &str| FastV4Epoch::parse(std::str::from_utf8(&decode(v)).unwrap(), 60);
                let session = Session::from_alias(
                    "test 2001:db8::1 v4=192.0.2.1 dns4=192.0.2.53",
                    epoch(words[1]),
                    epoch(words[2]),
                )
                .unwrap();
                assert_eq!(session.ipv6.is_some(), words[3] == "1");
            }
            _ => unreachable!(),
        }
        cases += 1;
    }
    assert_eq!(cases, 2671);
    println!("Python reference agreed on {cases} synthetic cases");
}
