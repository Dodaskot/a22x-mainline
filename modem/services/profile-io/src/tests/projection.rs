// SPDX-License-Identifier: MIT
//! Only local synthetic documents. Assertions never display their bytes.
use super::*;
use a22x_profile_service::File as Input;
use std::io::{Seek, SeekFrom, Write};
use std::time::{Duration, SystemTime};

pub(super) const SHARED: &[u8] = br#"{
    "media":{"nested":[0,true,"\ud83c\udf10",{"data_profiles_v1":false}]},
    "data_profiles_v\u0031" : {"00101":["ipv4v6","Data.test"]}  ,
    "unknown":[{"x":"},\"data_profiles_v1\":{"},null,1.3e-4]
}"#;

fn check(inputs: Inputs<'_>, expected: &[u8], name: Option<&str>) {
    assert!(matches!(inputs.data, Input::Bytes(value) if value == expected));
    assert!(inputs.networks().unwrap().known("00101"));
    let selected = inputs.select("00101", true);
    assert!(selected.apn.as_ref().map(|value| value.fields().1) == name);
    assert_eq!(selected.body.is_some(), name == Some("data.test"));
}

#[test]
fn shared_data_is_projected_before_both_views_and_selection() {
    let t = Fixture::new();
    let owner = sys::Owner::test();
    let path = t.path("policy/index");
    let empty = br#"{"media":{"data_profiles_v1":{"00101":null}}}"#;
    let blocked = br#"{"data_profiles_v1":{"00101":null},"media":["discard"]}"#;
    let wide: Vec<_> = std::str::from_utf8(SHARED)
        .unwrap()
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    for (raw, expected, name) in [
        (SHARED, DATA, Some("data.test")),
        (wide.as_slice(), DATA, Some("data.test")),
        (empty.as_slice(), b"{}".as_slice(), Some("attach.test")),
        (
            blocked.as_slice(),
            br#"{"data_profiles_v1":{"00101":null}}"#.as_slice(),
            None,
        ),
    ] {
        write(&path, 0o600, raw);
        let mut config = t.config();
        config
            .data
            .as_mut()
            .unwrap()
            .seek(SeekFrom::End(0))
            .unwrap();
        let mut s = Storage::open_as(config, owner).unwrap();
        let mut f = t.files();
        for _ in 0..2 {
            check(s.snapshot().unwrap().0, expected, name);
            check(f.inputs().unwrap().0, expected, name);
            check(
                f.snapshot(OWNER, clock(NOW)).unwrap().inputs,
                expected,
                name,
            );
        }
        assert!(fs::read(&path).unwrap() == raw);
    }
    let mut config = t.config();
    config.data = None;
    let mut storage = Storage::open_as(config, owner).unwrap();
    assert!(matches!(storage.snapshot().unwrap().0.data, Input::Missing));
}

#[test]
fn neither_view_falls_back_after_a_bad_shared_document() {
    let t = Fixture::new();
    let owner = sys::Owner::test();
    for raw in [
        br#"{"data_profiles_v1":{},"meta":[1,]}"#.as_slice(),
        br#"{"a":{"b":1,"\u0062":2}}"#,
        br#"{"a":0,"data_profiles_v1":{},"a":1}"#,
        br#"{"data_profiles_v1":{},"data_profiles_v\u0031":{}}"#,
        br#"{"data_profiles_v1":{"00101":null,"0010\u0031":null}}"#,
        br#"{"data_profiles_v1":{"00101":null,"00102":false}}"#,
        br#"{"data_profiles_v1":{"00101":["ip","a.test",null]}}"#,
        br#"{"data_profiles_v1":null}"#,
        br#"{"data_profiles_v1":{},"tail":"\ud800"}"#,
        br#"{"data_profiles_v1":{}}false"#,
        b"[]",
        b"{",
        b"",
        b"{\"other\":\"\xff\"}",
    ] {
        write(&t.path("policy/index"), 0o600, raw);
        assert!(matches!(
            Storage::open_as(t.config(), owner),
            Err(Error::Protocol)
        ));
        assert!(matches!(
            Files::open_as(t.config(), owner),
            Err(Error::Protocol)
        ));
    }
}

#[test]
fn full_stamp_and_eof_survive_projection() {
    let t = Fixture::new();
    let path = t.path("policy/index");
    for mutation in 0..4 {
        write(&path, 0o600, SHARED);
        let mut s = Storage::open_as(t.config(), sys::Owner::test()).unwrap();
        let mut f = t.files();
        let mut writer = File::options().write(true).open(&path).unwrap();
        match mutation {
            0 => {
                // Change only ignored content without changing the original length.
                let at = SHARED.iter().position(|&b| b == b'0').unwrap();
                writer.seek(SeekFrom::Start(at as u64)).unwrap();
                writer.write_all(b"1").unwrap();
                writer
                    .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(60))
                    .unwrap();
            }
            1 => {
                writer.seek(SeekFrom::End(0)).unwrap();
                writer.write_all(b" ").unwrap();
            }
            2 => writer.set_len(SHARED.len() as u64 - 1).unwrap(),
            _ => mode(&path, 0o640),
        }
        assert!(matches!(s.snapshot(), Err(Error::Stale)));
        assert!(matches!(f.inputs(), Err(Error::Stale)));
        assert!(matches!(f.snapshot(OWNER, clock(NOW)), Err(Error::Stale)));
    }
}

#[test]
fn size_bound_applies_to_the_original_file() {
    let t = Fixture::new();
    let path = t.path("policy/index");
    let mut bytes = SHARED.to_vec();
    bytes.resize(4 << 20, b' ');
    write(&path, 0o600, &bytes);
    let mut f = t.files();
    check(f.inputs().unwrap().0, DATA, Some("data.test"));
    File::options()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b" ")
        .unwrap();
    assert!(matches!(f.inputs(), Err(Error::Stale)));
    assert!(matches!(
        Storage::open_as(t.config(), sys::Owner::test()),
        Err(Error::Rejected)
    ));
    assert!(matches!(
        Files::open_as(t.config(), sys::Owner::test()),
        Err(Error::Rejected)
    ));
}
