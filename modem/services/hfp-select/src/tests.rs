// SPDX-License-Identifier: GPL-2.0-or-later
use crate::graph::{Error, Graph};
use crate::json;

const PAIR: &str = r#"[
    {"type":"PipeWire:Interface:Node","id":"11","info":{"props":{
        "media.class":"Audio/Source/Internal","api.bluez5.codec":"mSBC",
        "api.bluez5.profile":"headset-head-unit","device.id":"1","object.serial":101}}},
    {"type":"PipeWire:Interface:Node","id":12,"info":{"props":{
        "media.class":"Audio/Sink","api.bluez5.codec":"MSBC",
        "api.bluez5.profile":"headset-head-unit-msbc","device.id":1,"object.serial":"000103"}}},
    {"type":"PipeWire:Interface:Port","info":{"props":{
        "node.id":"11","port.direction":"out","object.serial":102,
        "audio.channel":"MONO","format.dsp":"32 bit float mono audio"}}},
    {"type":"PipeWire:Interface:Port","info":{"props":{
        "node.id":12,"port.direction":"in","object.serial":104,
        "audio.channel":"MONO","format.dsp":"32 bit float mono audio"}}}
]"#;

fn pair(raw: &str) -> Result<[u64; 4], Error> {
    Graph::parse(raw.as_bytes())?.pair()
}

#[test]
fn explicit_serial_order_and_range() {
    assert_eq!(pair(PAIR), Ok([101, 102, 103, 104]));
    assert_eq!(
        pair(&PAIR.replace("101", "18446744073709551614")),
        Ok([u64::MAX - 1, 102, 103, 104])
    );
    for bad in [
        "0",
        "-1",
        "1.0",
        "1e0",
        "18446744073709551615",
        "18446744073709551616",
        "false",
        "null",
        "[]",
        "{}",
        "\"+1\"",
        "\"２\"",
        "\"000000000000000000001\"",
        "103",
    ] {
        assert_eq!(pair(&PAIR.replace("101", bad)), Err(Error::NoPair), "{bad}");
    }
}

#[test]
fn device_channels_and_ports() {
    for (field, bad) in [
        ("mSBC", "cvsd"),
        ("headset-head-unit-msbc", "a2dp-sink"),
        ("\"device.id\":1", "\"device.id\":2"),
        ("MONO", "FL"),
        ("32 bit float mono audio", "16 bit signed mono audio"),
        ("\"out\"", "\"in\""),
        ("\"node.id\":12", "\"node.id\":12,\"port.monitor\":true"),
        ("\"id\":12", "\"id\":11"),
        (
            "\"object.serial\":101",
            "\"object.serial\":101,\"audio.rate\":48000",
        ),
    ] {
        assert_eq!(
            pair(&PAIR.replace(field, bad)),
            Err(Error::NoPair),
            "{field}"
        );
    }
}

#[test]
fn only_own_loopback_is_exempt() {
    let extra = r#",{"type":"PipeWire:Interface:Node","id":13,"info":{"props":{
        "media.class":"Stream/Input/Audio/Internal","node.name":"bluez_capture_internal.synthetic"}}},
        {"type":"PipeWire:Interface:Link","info":{"output-node-id":11,"input-node-id":"13"}}]"#;
    let with_link = PAIR.trim_end_matches(']').to_owned() + extra;
    assert_eq!(pair(&with_link), Ok([101, 102, 103, 104]));
    assert_eq!(
        pair(&with_link.replace("bluez_capture_internal.", "other.")),
        Err(Error::NoPair)
    );
    assert_eq!(
        pair(&with_link.replace("id\":11", "id\":12")),
        Err(Error::NoPair)
    );
    assert_eq!(
        pair(&with_link.replace("id\":11", "id\":14")),
        Ok([101, 102, 103, 104])
    );
}

#[test]
fn graph_structure_errors_do_not_start_holders() {
    assert_eq!(
        pair(&PAIR.replace("object.serial", "missing")),
        Err(Error::Invalid)
    );
    assert_eq!(
        pair(&PAIR.replace("node.id", "missing")),
        Err(Error::Invalid)
    );
    assert_eq!(pair(&PAIR.replace("props", "missing")), Err(Error::Invalid));
    assert_eq!(pair("[]"), Err(Error::NoPair));
}

#[test]
fn json_escapes_ignored_fields_and_duplicates() {
    let raw = r#"[{"type":"PipeWire:Interface:Node","info":{"props":{
        "media.class":"bad","media.class":"Audio\/Source","node.\u006eame":"bluez_input.\ud83d\udca1α"},
        "params":[true,false,null,{},[],1.2e-7,-3.4E+10,{"x":"\b\f\n\r\t\\\""}]}}]"#;
    assert_eq!(
        Graph::parse(raw.as_bytes()).unwrap().headset_input(),
        Ok("bluez_input.💡α")
    );
    let graph = Graph::parse(raw.replace("α", "\u{200d}").as_bytes())
        .unwrap()
        .headset_input()
        .map(str::to_owned);
    assert_eq!(graph, Err(Error::NoPair));
}

#[test]
fn malformed_or_unbounded_graph_is_rejected() {
    for raw in [
        "",
        "false",
        "{}",
        "[null]",
        "[{},]",
        "[]x",
        "[{]",
        "[{,}]",
        r#"[{"a":1,}]"#,
        r#"[{"a":[1,]}]"#,
        r#"[{"a":01}]"#,
        r#"[{"a":-}]"#,
        r#"[{"a":.1}]"#,
        r#"[{"a":1.}]"#,
        r#"[{"a":1e}]"#,
        r#"[{"a":"\ud800x"}]"#,
        r#"[{"a":"\udfff"}]"#,
        r#"[{"a":"\uxxxx"}]"#,
        r#"[{"a":"\u+012"}]"#,
        r#"[{"a":"\q"}]"#,
        "[{\"a\":\"\n\"}]",
    ] {
        assert!(json::parse(raw.as_bytes()).is_none(), "{raw:?}");
    }
    assert!(json::parse(&[0xff]).is_none());
    assert!(json::parse(&vec![b' '; json::MAX_BYTES + 1]).is_none());
    let nested = format!("[{{\"a\":{}0{}}}]", "[".repeat(65), "]".repeat(65));
    assert!(json::parse(nested.as_bytes()).is_none());
    for end in 0..PAIR.len() {
        assert!(json::parse(&PAIR.as_bytes()[..end]).is_none());
    }
}

#[test]
fn python_policy_matches() {
    use std::process::Command;
    fn outcome<T>(v: Result<T, Error>, render: impl FnOnce(T) -> String) -> String {
        match v {
            Ok(value) => render(value),
            Err(Error::NoPair) => "N".into(),
            Err(Error::Invalid) => "I".into(),
        }
    }

    let result = Command::new("python3")
        .args(["-I", "-S", "-B", "tests/oracle.py"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let corpus = std::str::from_utf8(&result.stdout).unwrap();
    let mut count = 0;
    for (i, line) in corpus.lines().enumerate() {
        let mut fields = line.splitn(3, '\t');
        let expected = fields.next().unwrap();
        let target = fields.next().unwrap();
        let raw = fields.next().unwrap();
        let parsed = Graph::parse(raw.as_bytes()).unwrap();
        let actual = outcome(parsed.pair(), |s| s.map(|x| x.to_string()).join(","));
        let input = outcome(parsed.headset_input(), |s| {
            s.bytes().map(|b| format!("{b:02x}")).collect()
        });
        assert_eq!(actual, expected, "pair case {i}");
        assert_eq!(input, target, "input case {i}");
        count += 1;
    }
    assert!(count >= 1000);
    eprintln!("{count} synthetic graphs matched both Python functions");
}
