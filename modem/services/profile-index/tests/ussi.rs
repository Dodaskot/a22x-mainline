// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_profile_index::{ussi, MAX_DATA_BYTES};

#[test]
fn ussi_selects_one_exact_home_without_retaining_a_document() {
    let first = br#"{"ussi_by_plmn":{"00101":"online","000101":"exempt","00102":null}}"#;
    let second = br#"{"ussi_by_plmn":{"00101":"exempt","000101":"online","00102":[]}}"#;
    for (buf, short, long) in [
        (first.as_slice(), "online", "exempt"),
        (second.as_slice(), "exempt", "online"),
    ] {
        assert_eq!(ussi(buf, "00101"), Some(short));
        assert_eq!(ussi(buf, "000101"), Some(long));
        for absent in ["00102", "00103", "0010", "001010", "00101 ", "0010x", ""] {
            assert_eq!(ussi(buf, absent), None);
        }
    }
    let mode = {
        let temporary = first.to_vec();
        ussi(&temporary, "00101")
    };
    assert_eq!(mode, Some("online"));
}

#[test]
fn ussi_decodes_escaped_strings_and_wide_json_before_exact_comparison() {
    let src = r#"{"ussi\u005fby_plmn":{"0010\u0031":   "\u006f\u006e\u006c\u0069\u006e\u0065","001001":"ex\u0065mpt"}}"#;
    let wide: Vec<_> = src.encode_utf16().flat_map(u16::to_le_bytes).collect();
    for buf in [src.as_bytes(), wide.as_slice()] {
        assert_eq!(ussi(buf, "00101"), Some("online"));
        assert_eq!(ussi(buf, "001001"), Some("exempt"));
    }
}

#[test]
fn ussi_never_promotes_other_modes_or_falls_back_to_another_table() {
    for value in [
        "true",
        "1",
        "null",
        "[]",
        "{}",
        r#""ONLINE""#,
        r#""exempt ""#,
        r#""on""#,
        r#""online\u0000""#,
        r#""online\n""#,
        r#"["online"]"#,
    ] {
        let doc = format!(r#"{{"ussi_by_plmn":{{"00101":{value},"00102":"online"}}}}"#);
        assert_eq!(ussi(doc.as_bytes(), "00101"), None);
    }
    for absent in [
        r#"{}"#,
        r#"{"ussi_by_plmn":null}"#,
        r#"{"ussi_by_plmn":"online"}"#,
        r#"{"meta":{"ussi_by_plmn":{"00101":"online"}}}"#,
        r#"{"voice_by_plmn":{"00101":"online"}}"#,
    ] {
        assert_eq!(ussi(absent.as_bytes(), "00101"), None);
    }
}

#[test]
fn ussi_finishes_the_whole_object_before_granting_a_match() {
    for bad in [
        r#"{"ussi_by_plmn":{"00101":"online","00101":"online"}}"#,
        r#"{"ussi_by_plmn":{"00101":"online","0010\u0031":"exempt"}}"#,
        r#"{"ussi_by_plmn":{"00101":"online"},"ussi\u005fby_plmn":{}}"#,
        r#"{"ussi_by_plmn":{"00101":"online","bad":"exempt"}}"#,
        r#"{"ussi_by_plmn":{"00101":"online"},"nested":[{"k":true,"k":false}]}"#,
        r#"{"ussi_by_plmn":{"00101":"online"},"more":"\ud800"}"#,
        r#"{"ussi_by_plmn":{"00101":"online"}}{}"#,
        r#"{"ussi_by_plmn":{"00101":"online"}"#,
    ] {
        assert_eq!(ussi(bad.as_bytes(), "00101"), None);
    }
    let mut doc = br#"{"ussi_by_plmn":{"00101":"online"}}"#.to_vec();
    doc.resize(MAX_DATA_BYTES + 1, b' ');
    assert_eq!(ussi(&doc, "00101"), None);
}
