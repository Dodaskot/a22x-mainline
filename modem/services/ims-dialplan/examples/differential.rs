//! Test-only reader for the synthetic transcript produced by tests/reference.py.
use ims_dialplan::{national_formatter_available, DialPlan};
use std::io::{self, BufRead};

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn source(hex: &str) -> Option<Vec<u8>> {
    (hex != "-").then(|| bytes(hex))
}

fn main() {
    let mut plan = DialPlan::default();
    let mut documents = 0;
    let mut queries = 0;
    let mut normalized = 0;
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let fields = line.split('\t').collect::<Vec<_>>();
        match fields.as_slice() {
            ["D", providers, apns, regions] => {
                plan = DialPlan::from_xml(source(providers).as_deref(), source(apns).as_deref());
                documents += 1;
                let pairs = plan
                    .regions_by_plmn()
                    .map(|(p, r)| format!("{p}={r}"))
                    .collect::<Vec<_>>()
                    .join(",");
                assert!(pairs == *regions, "region map at document {documents}");
            }
            ["Q", imsi, number, home, region, full] => {
                let imsi = String::from_utf8(bytes(imsi)).unwrap();
                let number = String::from_utf8(bytes(number)).unwrap();
                queries += 1;
                let candidate = plan.full_number(&number, &imsi);
                if candidate.is_some() && !number.starts_with('+') {
                    normalized += 1;
                }
                assert!(
                    plan.home_plmn(&imsi).unwrap_or_default() == *home
                        && plan.home_region(&imsi).unwrap_or_default() == *region
                        && candidate.as_deref().unwrap_or_default() == *full,
                    "mismatch at document {documents} query {queries}"
                );
            }
            _ => panic!("invalid test transcript"),
        }
    }
    assert!(documents > 0 && queries > 0);
    match std::env::args().nth(1).as_deref() {
        Some("--require-format") => assert!(national_formatter_available() && normalized > 0),
        Some("--require-unavailable") => {
            assert!(!national_formatter_available() && normalized == 0)
        }
        None => (),
        _ => panic!("unexpected test mode"),
    }
    println!("PASS documents={documents} queries={queries} national_success={normalized}");
}
