//! Test-only comparator. Never print or retain the synthetic transcript.
#[path = "../tests/common/mod.rs"]
mod common;
use a22x_profile_service::*;
use common::*;
use std::io::{self, BufRead};

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn file(data: &Option<Vec<u8>>) -> File<'_> {
    data.as_deref().map_or(File::Missing, File::Bytes)
}

fn scenario(inputs: Inputs<'_>, mode: &str, expected: &str, delay: &str, body: &str) {
    let mut service = Service::new(true);
    restore(&mut service, inputs);
    let mut s = snapshot();
    let now = clock(NOW + SEC);
    let read = service.observe(OWNER, now, s).unwrap().ticket.unwrap();
    let choice = decision(read, mode != "0");
    let result = service
        .complete(read, now, Completion::Settings(choice), s)
        .unwrap();
    let mut submitted = false;
    if let Some(build) = result.ticket {
        let result = service
            .complete(build, now, Completion::Build(inputs), s)
            .unwrap();
        if let Some(claim) = result.ticket {
            assert!(matches!(claim.effect(), Effect::ClaimAttach));
            s.evidence.legacy.attach_exists = Some(true);
            let dispatch = service
                .complete(claim, now, Completion::Claimed(Outcome::Confirmed), s)
                .unwrap()
                .ticket
                .unwrap();
            let Permit::Submit(payload) = service
                .authorize(dispatch, now, s, Recheck::Submit(inputs))
                .unwrap()
            else {
                panic!()
            };
            assert!(payload.as_slice() == bytes(body));
            submitted = true;
            let outcome = if mode == "1" {
                Outcome::Confirmed
            } else {
                Outcome::Unknown
            };
            let _ = service
                .complete(dispatch, now, Completion::Submitted(outcome), s)
                .unwrap();
        }
    }
    assert_eq!(submitted, !body.is_empty());
    let expected_work = match expected {
        "submitted" => Work::Submitted,
        "uncertain" => Work::Uncertain,
        "policy" => Work::Policy,
        "unavailable" => Work::Unavailable,
        _ => panic!(),
    };
    assert_eq!(service.work(), expected_work);
    assert_eq!(service.uncertain(), expected_work == Work::Uncertain);
    let wait = delay.parse::<u64>().unwrap();
    assert_eq!(
        service.deadline_ns(),
        (wait != 0).then_some(now.boottime_ns + wait * SEC)
    );
}

fn main() {
    let mut inputs = [None, None, None, None];
    let (mut docs, mut decisions, mut bodies) = (0, 0, 0);
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let cols = line.split('\t').collect::<Vec<_>>();
        match cols.as_slice() {
            ["D", data, initial, mbpi, android, known, kind, name] => {
                docs += 1;
                inputs = [data, initial, mbpi, android].map(|s| (*s != "-").then(|| bytes(s)));
                let mut service = Service::new(false);
                restore(&mut service, borrow(&inputs));
                assert_eq!(service.home().is_some(), *known == "1", "home at {docs}");
                let apn = service.apn(OWNER);
                let actual = apn.as_ref().map(Apn::fields);
                let expected_kind = match *kind {
                    "0" => None,
                    "2" => Some("ip"),
                    "5" => Some("ipv6"),
                    "6" => Some("ipv4v6"),
                    _ => panic!(),
                };
                assert!(
                    actual == expected_kind.map(|k| (k, *name, None)),
                    "selection at {docs}"
                );
            }
            ["Q", mode, expected, delay, body] => {
                decisions += 1;
                bodies += usize::from(!body.is_empty());
                scenario(borrow(&inputs), mode, expected, delay, body);
            }
            _ => panic!("invalid synthetic transcript"),
        }
    }
    assert!(docs > 0 && decisions > 0 && bodies > 0);
    println!("PASS configurations={docs} decisions={decisions} exact_bodies={bodies}");
}

fn borrow(data: &[Option<Vec<u8>>; 4]) -> Inputs<'_> {
    Inputs {
        data: file(&data[0]),
        initial: file(&data[1]),
        mbpi: data[2].as_deref().unwrap(),
        android: data[3].as_deref().unwrap(),
        override_exists: false,
    }
}
