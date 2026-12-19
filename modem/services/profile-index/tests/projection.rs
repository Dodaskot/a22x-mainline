// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_profile_index::{project_data, MAX_DATA_BYTES};

#[test]
fn keep_only_the_validated_top_level_object() {
    let source = br#"{
        "other":{"data_profiles_v1":{"bad":false}},
        "data_pr\u006ffiles_v1":  { "00101":["ip","a\u002etest"], "001010":null }  ,
        "media":{"nested":[1,true,"\ud83c\udf10",{"x":"},\"data_profiles_v1\":{"}]}
    }"#;
    let expected = br#"{"data_profiles_v1":{ "00101":["ip","a\u002etest"], "001010":null }}"#;
    assert!(project_data(source).as_deref() == Some(expected));
    let no_rows = br#"{"metadata":[{"data_profiles_v1":{"unknown":true}}]}"#;
    assert!(project_data(no_rows).as_deref() == Some(b"{}"));
    assert!(
        project_data(br#"{"data_profiles_v1":{}}"#).as_deref()
            == Some(br#"{"data_profiles_v1":{}}"#)
    );
}

#[test]
fn malformed_unselected_fields_and_escaped_duplicates_reject_the_whole_document() {
    for case in [
        br#"{"data_profiles_v1":{},"meta":[false,]}"#.as_slice(),
        br#"{"data_profiles_v1":{},"meta":"\uD800"}"#,
        br#"{"data_profiles_v1":{},"meta":"\q"}"#,
        br#"{"data_profiles_v1":{},"meta":[{"a":0,"\u0061":1}]}"#,
        br#"{"data_profiles_v1":{},"data_profiles_v\u0031":{}}"#,
        br#"{"data_profiles_v1":{"00101":null,"0010\u0031":null}}"#,
        br#"{"data_profiles_v1":{"00101":null,"00102":["ip","bad."]}}"#,
        br#"{"data_profiles_v1":null}"#,
        br#"{"data_profiles_v1":{}}[]"#,
        b"{\"other\":\"\xff\"}",
    ] {
        assert!(project_data(case).is_none());
    }
}

#[test]
fn input_limit_is_applied_before_projection() {
    let mut doc = br#"{"other":""#.to_vec();
    doc.resize(MAX_DATA_BYTES - 2, b'x');
    doc.extend_from_slice(b"\"}");
    assert!(project_data(&doc).as_deref() == Some(b"{}"));
    doc.push(b' ');
    assert!(project_data(&doc).is_none());
}
