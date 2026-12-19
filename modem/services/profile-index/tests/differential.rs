// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_profile_index::{data, initial, project_data, Indexed, Initial};
use std::process::Command;

fn field<'a>(input: &mut &'a [u8]) -> &'a [u8] {
    let len = u32::from_le_bytes(input[..4].try_into().unwrap()) as usize;
    let (value, rest) = input[4..].split_at(len);
    *input = rest;
    value
}

#[test]
fn original_python_functions_on_in_memory_documents() {
    let result = Command::new("python3")
        .args(["-ISB", "tests/oracle.py"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let mut input = result.stdout.as_slice();
    let mut count = 0;
    while !input.is_empty() {
        let buf = field(&mut input);
        let home = std::str::from_utf8(field(&mut input)).unwrap();
        let data_expected = field(&mut input);
        let initial_expected = field(&mut input);
        let projection = project_data(buf);
        let projected = match &projection {
            Some(bytes) => {
                assert!(
                    project_data(bytes).as_ref() == Some(bytes),
                    "projection stability {count}"
                );
                data(bytes, home)
            }
            None => Indexed::Invalid,
        };
        let direct = data(buf, home);
        assert!(projected == direct, "projected result {count}");
        if (5..=6).contains(&home.len()) && home.bytes().all(|v| v.is_ascii_digit()) {
            assert_eq!(
                projection.is_none(),
                data_expected == b"I",
                "document admission {count}"
            );
        }
        let actual = match direct {
            Indexed::Invalid => "I".into(),
            Indexed::Absent => "A".into(),
            Indexed::Blocked => "B".into(),
            Indexed::Profile { kind, name } => format!("D{kind}/{name}"),
        };
        let pair = match initial(buf, home) {
            Initial::Invalid => "I".into(),
            Initial::Absent => "A".into(),
            Initial::Pair { source, target } => format!("P{source}/{target}"),
        };
        assert!(actual.as_bytes() == data_expected, "data case {count}");
        assert!(pair.as_bytes() == initial_expected, "initial case {count}");
        count += 1;
    }
    assert!(count >= 2000);
    eprintln!(
        "Matched {count} synthetic buffers, {} total Python comparisons",
        count * 2
    );
}
