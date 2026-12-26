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

/// A key tone, music that has not paused yet or another reader of the
/// microphone come and go. The headset must only not hear itself.
#[test]
fn other_sounds_of_the_session_do_not_refuse_the_headset() {
    let node = |id: u32| {
        format!(
            r#",{{"type":"PipeWire:Interface:Node","id":{id},"info":{{"props":{{
            "media.class":"Stream/Output/Audio","node.name":"music"}}}}}}"#
        )
    };
    let with_link = |out: u32, input: u32| {
        format!(
            r#"{}{},{{"type":"PipeWire:Interface:Link","info":{{
            "output-node-id":{out},"input-node-id":"{input}"}}}}]"#,
            PAIR.trim_end_matches(']'),
            node(13)
        )
    };
    for (out, input) in [(13, 12), (11, 13), (12, 13), (13, 14)] {
        assert_eq!(pair(&with_link(out, input)), Ok([101, 102, 103, 104]));
    }
    assert_eq!(pair(&with_link(11, 12)), Err(Error::NoPair));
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

/// A second headset: the same shape with its own device and newer objects.
fn second_headset(serial_base: u64) -> String {
    PAIR.trim_start_matches('[')
        .trim_end_matches(']')
        .replace("\"11\"", "\"31\"")
        .replace("\"id\":\"11\"", "\"id\":\"31\"")
        .replace("\"id\":12", "\"id\":32")
        .replace("\"node.id\":\"11\"", "\"node.id\":\"31\"")
        .replace("\"node.id\":12", "\"node.id\":32")
        .replace("\"device.id\":\"1\"", "\"device.id\":\"2\"")
        .replace("\"device.id\":1,", "\"device.id\":2,")
        .replace("101", &(serial_base + 1).to_string())
        .replace(
            "\"object.serial\":102",
            &format!("\"object.serial\":{}", serial_base + 2),
        )
        .replace("\"000103\"", &(serial_base + 3).to_string())
        .replace(
            "\"object.serial\":104",
            &format!("\"object.serial\":{}", serial_base + 4),
        )
}

fn two(extra: &str) -> String {
    format!(
        "{},{extra}]",
        PAIR.trim_end().trim_end_matches(']').trim_end()
    )
}

#[test]
fn two_headsets_use_the_one_connected_last() {
    assert_eq!(pair(&two(&second_headset(200))), Ok([201, 202, 203, 204]));
    // older second headset: the first one stays
    assert_eq!(pair(&two(&second_headset(10))), Ok([101, 102, 103, 104]));
}

#[test]
fn a_half_second_headset_is_ignored() {
    let only_source = second_headset(200).split("},\n").next().unwrap().to_owned() + "}";
    let raw = two(&only_source);
    assert_eq!(pair(&raw), Ok([101, 102, 103, 104]), "{raw}");
}

#[test]
fn equal_age_is_not_guessed() {
    // Both sinks report the same object serial: there is no order to follow.
    let same = second_headset(200).replace("203", "103");
    assert_eq!(pair(&two(&same)), Err(Error::NoPair));
}

const ONE: &str = "AA:BB:CC:00:00:01";
const TWO: &str = "AA:BB:CC:00:00:02";

fn chosen(raw: &str, wanted: Option<&str>) -> Result<[u64; 4], Error> {
    Graph::parse(raw.as_bytes())?.choose(wanted).pair()
}

/// Both headsets have the same name and shape. Only the address differs.
fn addressed() -> String {
    let label = |raw: String, address: &str| {
        raw.replace(
            "\"api.bluez5.profile\"",
            &format!("\"api.bluez5.address\":\"{address}\",\"api.bluez5.profile\""),
        )
    };
    let first = label(PAIR.to_owned(), ONE);
    let first = first.trim_end().trim_end_matches(']').trim_end();
    format!("{first},{}]", label(second_headset(200), TWO))
}

#[test]
fn the_choice_of_the_person_wins_over_the_order() {
    let raw = addressed();
    assert_eq!(chosen(&raw, None), Ok([201, 202, 203, 204]));
    assert_eq!(chosen(&raw, Some(ONE)), Ok([101, 102, 103, 104]));
    assert_eq!(
        chosen(&raw, Some("aa:bb:cc:00:00:01")),
        Ok([101, 102, 103, 104])
    );
    assert_eq!(chosen(&raw, Some(TWO)), Ok([201, 202, 203, 204]));
    // The chosen one has gone. Nobody else is taken in its place.
    assert_eq!(chosen(&raw, Some("AA:BB:CC:00:00:03")), Err(Error::NoPair));
    // A graph without addresses names the device in the node.
    let named = PAIR.replace(
        "\"api.bluez5.profile\"",
        "\"node.name\":\"bluez_x.AA_BB_CC_00_00_01.1\",\"api.bluez5.profile\"",
    );
    assert_eq!(chosen(&named, Some(ONE)), Ok([101, 102, 103, 104]));
    assert_eq!(chosen(&named, Some(TWO)), Err(Error::NoPair));
}

#[test]
fn the_source_to_record_belongs_to_the_choice() {
    let node = |serial: u8, address: &str| {
        format!(
            r#"{{"type":"PipeWire:Interface:Node","id":1,"info":{{"props":{{"media.class":"Audio/Source","object.serial":{serial},"node.name":"bluez_input.{address}"}}}}}}"#
        )
    };
    let raw = format!("[{},{}]", node(7, ONE), node(9, TWO));
    let input = |wanted| {
        let graph = Graph::parse(raw.as_bytes()).unwrap().choose(wanted);
        graph.headset_input().map(str::to_owned)
    };
    assert_eq!(input(Some(ONE)), Ok(format!("bluez_input.{ONE}")));
    assert_eq!(input(None), Ok(format!("bluez_input.{TWO}")));
    assert_eq!(input(Some("AA:BB:CC:00:00:03")), Err(Error::NoPair));
}

#[test]
fn a_watch_takes_the_voice_only_by_choice() {
    let device = |id: u8, class: &str| {
        format!(
            r#"{{"type":"PipeWire:Interface:Device","id":{id},"info":{{"props":{{"api.bluez5.class":"{class}"}}}}}}"#
        )
    };
    let raw = addressed();
    let with = |rows: String| format!("{},{rows}]", raw.trim_end_matches(']'));
    let watch = with(device(2, "0x240704"));
    assert_eq!(chosen(&watch, None), Ok([101, 102, 103, 104]));
    assert_eq!(chosen(&watch, Some(TWO)), Ok([201, 202, 203, 204]));
    let both = with(format!(
        "{},{}",
        device(1, "0x240704"),
        device(2, "0x000704")
    ));
    assert_eq!(chosen(&both, None), Err(Error::NoPair));
    let headsets = with(format!(
        "{},{}",
        device(1, "0x240404"),
        device(2, "0x240418")
    ));
    assert_eq!(chosen(&headsets, None), Ok([201, 202, 203, 204]));
}

#[test]
fn newest_of_two_virtual_sources_is_recorded() {
    let node = |serial: &str, name: &str| {
        format!(
            r#"{{"type":"PipeWire:Interface:Node","id":1,"info":{{"props":{{"media.class":"Audio/Source",{serial}"node.name":"bluez_input.{name}"}}}}}}"#
        )
    };
    let raw = format!(
        "[{},{}]",
        node("\"object.serial\":7,", "old"),
        node("\"object.serial\":9,", "new")
    );
    assert_eq!(
        Graph::parse(raw.as_bytes()).unwrap().headset_input(),
        Ok("bluez_input.new")
    );
    let unordered = format!("[{},{}]", node("", "a"), node("", "b"));
    assert_eq!(
        Graph::parse(unordered.as_bytes())
            .unwrap()
            .headset_input()
            .map(str::to_owned),
        Err(Error::NoPair)
    );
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
    let (mut count, mut other_links) = (0, 0);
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
        // One deliberate difference: Python refused every other link.
        if expected == "N" && actual != "N" && raw.contains("Interface:Link") {
            other_links += 1;
        } else {
            assert_eq!(actual, expected, "pair case {i}");
        }
        assert_eq!(input, target, "input case {i}");
        count += 1;
    }
    assert!(count >= 1000 && other_links > 0 && other_links < count / 4);
    eprintln!("{count} synthetic graphs matched both Python functions");
}
