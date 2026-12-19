//! Test-only comparator for synthetic Python reference transcripts.
use apn_core::{
    apn_auto, initial_from_catalogue, initial_name, initial_profile, local_apn, Apn, Fields,
    Indexed, Initial,
};
use std::io::{self, BufRead};

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn fields(value: &str) -> Option<Fields<'_>> {
    if value == "-" {
        return None;
    }
    let mut parts = value.split(',');
    let kind = parts.next().unwrap().parse().unwrap();
    let result = (
        kind,
        parts.next().unwrap(),
        parts.next().unwrap(),
        parts.next().unwrap(),
    );
    assert!(parts.next().is_none());
    Some(result)
}

fn lookup(value: &str) -> Indexed<'_> {
    match value {
        "absent" => Indexed::Absent,
        "blocked" => Indexed::Blocked,
        "invalid" => Indexed::Invalid,
        _ => {
            let (kind, name) = value.split_once(':').unwrap();
            Indexed::Profile {
                kind: kind.parse().unwrap(),
                name,
            }
        }
    }
}

fn policy(value: &str) -> Initial<'_> {
    match value {
        "absent" => Initial::Absent,
        "invalid" => Initial::Invalid,
        _ => {
            let (source, target) = value.split_once(':').unwrap();
            Initial::Pair { source, target }
        }
    }
}

fn main() {
    let mut home = String::new();
    let mut xml = None;
    let (mut docs, mut cases, mut profiles, mut selected) = (0, 0, 0, 0);
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let columns = line.split('\t').collect::<Vec<_>>();
        match columns.as_slice() {
            ["C", network, raw, expected, target] => {
                docs += 1;
                home = network.to_string();
                xml = (*raw != "-").then(|| bytes(raw));
                let local = xml.as_deref().and_then(|b| local_apn(&home, b));
                let attach = xml
                    .as_deref()
                    .and_then(|b| initial_from_catalogue(&home, "attach.test", b));
                assert!(
                    local.as_ref().map(Apn::fields) == fields(expected),
                    "local_apn case {docs}"
                );
                assert!(
                    attach.unwrap_or_default() == *target,
                    "initial_from_catalogue case {docs}"
                );
                selected += usize::from(local.is_some());
            }
            ["Q", indexed, initial, want, override_bit, expected, name, payload] => {
                cases += 1;
                let row = lookup(indexed);
                let initial = policy(initial);
                let auto = apn_auto(&home, row, xml.as_deref());
                let resolved = initial_name(&home, "data.test", initial, xml.as_deref());
                let profile = initial_profile(
                    &home,
                    row,
                    fields(want),
                    *override_bit == "1",
                    initial,
                    xml.as_deref(),
                );
                assert!(
                    auto.as_ref().map(Apn::fields) == fields(expected),
                    "apn_auto case {cases}"
                );
                assert!(
                    resolved.as_deref().unwrap_or_default() == *name,
                    "initial_name case {cases}"
                );
                let expected = (!payload.is_empty()).then(|| bytes(payload));
                assert!(
                    profile.as_ref().map(|p| p.as_slice()) == expected.as_deref(),
                    "initial_profile case {cases}"
                );
                profiles += usize::from(profile.is_some());
            }
            _ => panic!("unexpected synthetic transcript"),
        }
    }
    assert!(docs > 0 && cases > 0 && selected > 0 && profiles > 0);
    println!("PASS documents={docs} cases={cases} decisions={} local_success={selected} profiles={profiles}", 2*docs + 3*cases);
}
