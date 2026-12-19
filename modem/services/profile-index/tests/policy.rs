// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_profile_index::{data, initial, Indexed, Initial, MAX_DATA_BYTES, MAX_INITIAL_BYTES};
use std::borrow::Cow;

const HOME: &str = "00001";
const DATA: &[u8] = br#"{"data_profiles_v1":{"00001":["ipv4v6","data.test"],"000001":null}}"#;
const INITIAL: &[u8] = br#"{"initial_profiles_v1":{"00001":["data.test","Attach.TEST"]}}"#;

#[test]
fn separate_absence_and_blocking() {
    assert!(matches!(data(b"{}", HOME), Indexed::Absent));
    assert!(matches!(data(DATA, "000001"), Indexed::Blocked));
    assert!(matches!(data(DATA, "00002"), Indexed::Absent));
    assert!(matches!(initial(b"{}", HOME), Initial::Invalid));
    assert!(matches!(initial(INITIAL, "000001"), Initial::Absent));
    assert!(matches!(
        initial(br#"{"initial_profiles_v1":{}}"#, HOME),
        Initial::Absent
    ));
    assert!(matches!(
        initial(br#"{"initial_profiles_v1":{},"meta":null}"#, HOME),
        Initial::Invalid
    ));
    for home in ["", "0000", "0000000", "００００１", "0000 ", "+0001"] {
        assert!(matches!(data(DATA, home), Indexed::Invalid));
        assert!(matches!(initial(INITIAL, home), Initial::Invalid));
    }
}

#[test]
fn borrow_only_from_buffer() {
    let candidate = {
        let home = HOME.to_owned();
        data(DATA, &home)
    };
    assert!(matches!(
        candidate,
        Indexed::Profile {
            kind: 6,
            name: Cow::Borrowed("data.test")
        }
    ));
    let pair = {
        let home = HOME.to_owned();
        initial(INITIAL, &home)
    };
    assert!(
        matches!(pair, Initial::Pair {source:Cow::Borrowed("data.test"), target:Cow::Owned(text)} if text=="attach.test")
    );
    let escaped = br#"{"d\u0061ta_profiles_v1":{"\u00300001":["\u0069p","S\u0079nth-1.TEST"]}}"#;
    assert!(
        matches!(data(escaped, HOME), Indexed::Profile {kind:2,name:Cow::Owned(s)} if s=="synth-1.test")
    );
}

#[test]
fn exact_limits_in_bytes() {
    for (seed, limit) in [(DATA, MAX_DATA_BYTES), (INITIAL, MAX_INITIAL_BYTES)] {
        let mut bytes = seed.to_vec();
        bytes.resize(limit, b' ');
        if seed == DATA {
            assert!(matches!(data(&bytes, HOME), Indexed::Profile { .. }));
        } else {
            assert!(matches!(initial(&bytes, HOME), Initial::Pair { .. }));
        }
        bytes.push(b' ');
        if seed == DATA {
            assert!(matches!(data(&bytes, HOME), Indexed::Invalid));
        } else {
            assert!(matches!(initial(&bytes, HOME), Initial::Invalid));
        }
    }
    for bad in [
        &b""[..],
        &[0xff, 0xfe, 1],
        &[0, 0, 0xfe, 0xff, 1],
        &[0xff],
        b"null",
        b"[]",
    ] {
        assert!(matches!(data(bad, HOME), Indexed::Invalid));
        assert!(matches!(initial(bad, HOME), Initial::Invalid));
    }
}

#[test]
fn reject_invalid_siblings_after_a_match() {
    for bad in [
        r#"{"data_profiles_v1":{"00001":null,"00002":["ipv4","data.test"]}}"#,
        r#"{"data_profiles_v1":{"00001":["ipv6","data.test"],"00002":["ip","a..b"]}}"#,
        r#"{"data_profiles_v1":{"00001":null,"00002":["ipv4v6","data.test",null]}}"#,
        r#"{"data_profiles_v1":{"00001":null,"00002":true}}"#,
        r#"{"data_profiles_v1":{"00001":null,"abcde":null}}"#,
        r#"{"data_profiles_v1":{"00001":null},"meta":[{},[{}],{"valid":true,}]}"#,
        r#"{"data_profiles_v1":{"00001":null}} 1"#,
    ] {
        assert!(matches!(data(bad.as_bytes(), HOME), Indexed::Invalid));
    }
    let bad = br#"{"initial_profiles_v1":{"00001":["a","b"],"00002":["Z","z"]}}"#;
    assert!(matches!(initial(bad, HOME), Initial::Invalid));
}

#[test]
fn reject_duplicate_decoded_keys_at_any_depth() {
    for bad in [
        r#"{"data_profiles_v1":{},"data_profiles_v1":{}}"#,
        r#"{"data_profiles_v1":{},"data_profiles_v\u0031":{}}"#,
        r#"{"data_profiles_v1":{"00001":null,"0000\u0031":null}}"#,
        r#"{"metadata":[{"a":1,"\u0061":2}]}"#,
        r#"{"metadata":{"other":[{"💡":0,"\ud83d\udca1":0}]}}"#,
        r#"{"metadata":1,"data_profiles_v1":{"00001":null},"metadata":2}"#,
    ] {
        assert!(matches!(data(bad.as_bytes(), HOME), Indexed::Invalid));
    }
    for bad in [
        r#"{"initial_profiles_v1":{},"initial_profiles_v1":{}}"#,
        r#"{"initial_profiles_v1":{"00001":["a","b"],"\u00300001":["c","d"]}}"#,
    ] {
        assert!(matches!(initial(bad.as_bytes(), HOME), Initial::Invalid));
    }
}

#[test]
fn metadata_is_validated_without_recursion() {
    let doc = |s: &str| format!(r#"{{"metadata":{s},"data_profiles_v1":{{"00001":null}}}}"#);
    for value in [
        "true",
        "null",
        "false",
        "-1.0e+9",
        "[{},[],1]",
        r#"[{"x":1},{"x":2}]"#,
    ] {
        assert!(matches!(
            data(doc(value).as_bytes(), HOME),
            Indexed::Blocked
        ));
    }
    for bad in [
        "+1",
        "-",
        "01",
        "-01",
        "1e+",
        "0.",
        "NaN",
        "Infinity",
        "-Infinity",
        "[0,]",
        "{,}",
        r#"["\ud800"]"#,
        r#"["\ud800\u0000"]"#,
        r#"["\udc00"]"#,
        r#"["\q"]"#,
    ] {
        assert!(matches!(data(doc(bad).as_bytes(), HOME), Indexed::Invalid));
    }
    let nested = |depth| format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
    assert!(matches!(
        data(doc(&nested(700)).as_bytes(), HOME),
        Indexed::Blocked
    ));
    assert!(matches!(
        data(doc(&nested(65536)).as_bytes(), HOME),
        Indexed::Invalid
    ));
    assert!(matches!(
        data(doc(&"1".repeat(4300)).as_bytes(), HOME),
        Indexed::Blocked
    ));
    assert!(matches!(
        data(doc(&"1".repeat(4301)).as_bytes(), HOME),
        Indexed::Invalid
    ));
}

#[test]
fn no_aliases_across_home_widths_or_bitset_words() {
    let keys = [
        "00000", "000000", "00031", "00032", "00063", "00064", "000031", "000032", "000063",
        "000064", "99999", "999999",
    ];
    let rows = keys
        .iter()
        .map(|key| format!(r#""{key}":["ip","a{key}"]"#))
        .collect::<Vec<_>>()
        .join(",");
    let doc = format!(r#"{{"data_profiles_v1":{{{rows}}}}}"#);
    for home in keys {
        assert!(
            matches!(data(doc.as_bytes(),home), Indexed::Profile {kind:2,name} if name == format!("a{home}"))
        );
        let dup = format!(r#"{{"data_profiles_v1":{{{rows},"{home}":null}}}}"#);
        assert!(matches!(data(dup.as_bytes(), HOME), Indexed::Invalid));
    }
}
