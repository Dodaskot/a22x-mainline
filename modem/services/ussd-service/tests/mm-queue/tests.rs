//! Exercise the same TSV entry point as the differential runner. Test
//! input contains no expected output and needs no fixture files or bus.
use super::{hex, replay};
use std::fmt::Write as _;

const MENU: &str = "1 1 ipc0 0c08/3 0244044d656e75\n";
const DONE: &str = "2 2 ipc0 0c08/3 0144024f4b\n";
const PROOF: &str = "1 1 ipc0 8001/2 0c08012481\n2 2 ipc0 0c08/3 050f00\n";
const REFUSED: &str = "6f7065726174696f6e2072656675736564";

struct Step {
    result: String,
    properties: [String; 2],
    // Owner, pending MM serial, and deadline in milliseconds.
    invocation: [String; 3],
    // USSD, legacy CB, and management respectively.
    floors: [String; 3],
    selected: bool,
    effects: String,
    audit: String,
}

fn run(steps: &[(u64, usize, &str, &str)]) -> Vec<Step> {
    let mut input = String::from("case\t0\tinit\t0\t0\t\n");
    for (index, (ms, slot, op, arg)) in steps.iter().enumerate() {
        writeln!(
            input,
            "case\t{}\t{op}\t{slot}\t{ms}\t{}",
            index + 1,
            hex(arg.as_bytes())
        )
        .unwrap();
    }
    let mut output = Vec::new();
    replay(&input, &mut output).unwrap();
    let output = String::from_utf8(output).unwrap();
    let mut lines = output.lines();
    assert_eq!(
        lines.next(),
        Some("case\t0\tinit\tok\t1::\t1::\t-\t-\t-\t0\t-\t-\t0\t\t")
    );
    let mut parsed = Vec::new();
    for (index, line) in lines.enumerate() {
        let fields: Vec<_> = line.split('\t').collect();
        assert_eq!(fields.len(), 15);
        assert_eq!(fields[0], "case");
        assert_eq!(fields[1], (index + 1).to_string());
        assert_eq!(fields[2], steps[index].2);
        parsed.push(Step {
            result: fields[3].into(),
            properties: [fields[4].into(), fields[5].into()],
            invocation: [fields[6].into(), fields[7].into(), fields[8].into()],
            floors: [fields[9].into(), fields[10].into(), fields[11].into()],
            selected: match fields[12] {
                "1" => true,
                "0" => false,
                _ => panic!("invalid selection bit"),
            },
            effects: fields[13].into(),
            audit: fields[14].into(),
        });
    }
    assert_eq!(parsed.len(), steps.len());
    parsed
}

#[test]
fn both_slots_round_trip_menu_answer_and_duplicate_snapshot() {
    for lane in 0..=1 {
        let menu = MENU.replace("ipc0", &format!("ipc{lane}"));
        let batch = format!("{MENU}{DONE}").replace("ipc0", &format!("ipc{lane}"));
        let rows = run(&[
            (0, lane, "Initiate", "*00#"),
            (1, lane, "poll", &menu),
            (2, lane, "Respond", "1"),
            (3, lane, "poll", &batch),
            (4, lane, "poll", &batch),
        ]);
        assert_eq!(
            rows[0].effects,
            format!(
                "read,write:{lane}:010f042a186c04{},props:{lane}:2::",
                "00".repeat(178)
            )
        );
        assert_eq!(
            rows[0].audit,
            format!("daemon,boundary:{lane}:0:0,reserve:1:101,receipt:101")
        );
        assert_eq!(
            rows[1].effects,
            format!("cb:1,read,props:{lane}:3:4d656e75:,ok:1:{lane}:4d656e75")
        );
        assert_eq!(
            rows[1].invocation,
            [lane.to_string(), "-".into(), "-".into()]
        );
        assert_eq!(
            rows[2].effects,
            format!(
                "read,write:{lane}:020f0131{},props:{lane}:2:4d656e75:",
                "00".repeat(181)
            )
        );
        assert_eq!(
            rows[2].invocation,
            [lane.to_string(), "2".into(), "30002".into()]
        );
        assert_eq!(
            rows[3].effects,
            format!("cb:1,read,props:{lane}:1:4d656e75:4f4b,ok:2:{lane}:4f4b")
        );
        assert_eq!(rows[4].effects, "cb:1,read");
        assert!(rows[4].audit.is_empty());
        assert_eq!(rows[4].invocation, ["-", "-", "-"]);
        assert!(rows.iter().all(|r| r.properties[1 - lane] == "1::"));
    }
}

#[test]
fn pre_receipt_menu_cannot_authorize_a_reply_or_be_replayed() {
    let rows = run(&[
        (0, 0, "defer", "1"),
        (0, 0, "Initiate", "*00#"),
        (1, 0, "poll", MENU),
        (2, 0, "receipt", ""),
        (3, 0, "poll", MENU),
        (4, 0, "Respond", "1"),
        (5, 0, "poll", DONE),
    ]);
    assert_eq!(rows[2].effects, "cb:1,read");
    assert_eq!(rows[2].floors, ["1", "-", "-"]);
    assert_eq!(rows[2].properties, ["1::", "1::"]);
    assert_eq!(rows[3].effects, "props:0:2::");
    assert_eq!(rows[3].audit, "receipt:101");
    assert_eq!(rows[4].effects, "cb:1,read");
    assert_eq!(rows[5].effects, format!("err:2:0:Failed:{REFUSED}"));
    assert_eq!(rows[6].effects, "cb:1,read,props:0:1::4f4b,ok:1:0:4f4b");
    assert_eq!(
        rows.iter().filter(|r| r.effects.contains("write:")).count(),
        1
    );
}

#[test]
fn only_the_owner_can_cancel_and_each_invocation_completes_once() {
    let rows = run(&[
        (0, 1, "Initiate", "*00#"),
        (1, 0, "Cancel", ""),
        (2, 1, "Cancel", ""),
        (3, 1, "Cancel", ""),
    ]);
    assert_eq!(rows[1].effects, "empty:2:0");
    assert_eq!(rows[1].invocation, ["1", "1", "30000"]);
    assert_eq!(
        rows[2].effects,
        format!(
            "write:1:03{},props:1:1::,err:1:1:Failed:{},empty:3:1",
            "00".repeat(184),
            hex(b"USSD: cancelled")
        )
    );
    assert_eq!(
        rows[2].audit,
        "daemon,reserve:3:102,receipt:102,settle:102,completed:1:1,completed:3:1,settle:101"
    );
    assert_eq!(rows[2].invocation, ["-", "-", "-"]);
    assert_eq!(rows[3].effects, "empty:4:1");
}

#[test]
fn replacement_finishes_the_old_request_without_writing_to_the_successor() {
    let rows = run(&[
        (0, 0, "Initiate", "*00#"),
        (1, 0, "replace", ""),
        (1, 0, "current", ""),
        (1, 0, "rebind", ""),
        (2, 0, "Initiate", "*00#"),
        (30002, 0, "poll", MENU),
    ]);
    assert_eq!(rows[2].result, "false");
    assert_eq!(
        rows[2].audit,
        "check:0:8,withdrawn,completed:1:0,settle:101"
    );
    assert_eq!(
        rows[2].effects,
        format!("props:0:1::,err:1:0:WrongState:{REFUSED}")
    );
    assert_eq!(
        rows[4].effects,
        format!("read,err:2:0:WrongState:{REFUSED}")
    );
    assert_eq!(rows[5].effects, "cb:1,read");
    assert!(rows[1..]
        .iter()
        .all(|r| !r.effects.contains("write:") && !r.effects.contains("ims:")));
    assert_eq!(rows[5].invocation, ["-", "-", "-"]);
}

#[test]
fn a_shared_snapshot_preserves_independent_management_and_broadcast_floors() {
    let first = "1 1 ipc0 8001/2 0c07032481\n";
    let batch = format!("{first}2 2 ipc0 8001/2 0c07032481\n3 3 ipc1 0c08/3 0144024f4b\n");
    let rows = run(&[
        (0, 1, "legacy", "0"),
        (0, 1, "management", "0!"),
        (0, 1, "load", first),
        (0, 1, "Initiate", "*00#"),
        (3, 1, "poll", &batch),
        (4, 1, "poll", &batch),
    ]);
    assert_eq!(rows[3].floors, ["1", "0", "0"]);
    assert_eq!(
        rows[4].effects,
        format!(
            "cb:0,read,legacy:{},verdict:33060,props:1:1::4f4b,ok:1:1:4f4b",
            hex(batch.as_bytes())
        )
    );
    assert_eq!(rows[4].floors, ["3", "3", "-"]);
    assert_eq!(rows[5].effects, "cb:0,read,legacy:");
    assert!(rows[5].audit.is_empty());
}

#[test]
fn invalid_snapshot_and_read_failure_never_extend_the_deadline() {
    let rows = run(&[
        (0, 0, "Initiate", "*00#"),
        (1, 0, "poll", DONE),
        (2, 0, "poll", MENU.trim_end()),
        (29999, 0, "fail", ""),
        (30000, 0, "fail", ""),
        (30001, 0, "fail", ""),
    ]);
    assert_eq!(rows[1].effects, "cb:1,read,fault:Aborted");
    assert_eq!(rows[2].effects, "cb:1,read,fault:Protocol");
    assert!(rows[1..4]
        .iter()
        .all(|r| r.floors[0] == "0" && r.invocation == ["0", "1", "30000"]));
    assert_eq!(
        rows[4].effects,
        format!(
            "cb:1,read,fault:Aborted,props:0:1::,err:1:0:Failed:{}",
            hex(b"USSD: no answer from the network")
        )
    );
    assert_eq!(rows[5].effects, "cb:1,read,fault:Aborted");
    assert_eq!(rows[5].invocation, ["-", "-", "-"]);
}

#[test]
fn daemon_refuses_selected_ims_without_a_second_cs_write() {
    let rows = run(&[
        (0, 0, "ready", "daemon"),
        (0, 0, "Initiate", "*00#"),
        (3, 0, "poll", PROOF),
        (4, 0, "Initiate", "*00#"),
    ]);
    assert!(rows[2].selected);
    assert_eq!(rows[3].effects, format!("err:2:0:Unsupported:{REFUSED}"));
    assert_eq!(rows[3].audit, "daemon,denied:Unsupported,not-admitted:2");
    assert_eq!(rows[3].invocation, ["-", "-", "-"]);
}

#[test]
fn typed_service_only_sends_ims_on_the_next_explicit_request() {
    let rows = run(&[
        (0, 0, "ready", "service"),
        (0, 0, "Initiate", "*00#"),
        (3, 0, "poll", PROOF),
        (4, 0, "Initiate", "*00#"),
        (5, 0, "event", "0000000000000002 need TWVudQ=="),
        (6, 0, "Respond", "1"),
        (7, 0, "event", "0000000000000002 result T0s="),
    ]);
    assert!(!rows[1].selected && rows[2].selected);
    assert!(!rows[2].effects.contains("ims:"));
    assert_eq!(
        rows[3].effects,
        format!(
            "ims:{},props:0:2::",
            hex(b"ussi start 0000000000000001 0000000000000002 30004 KjAwIw==")
        )
    );
    assert_eq!(rows[4].effects, "props:0:3:4d656e75:,ok:2:0:4d656e75");
    assert_eq!(rows[4].invocation, ["0", "-", "120005"]);
    assert_eq!(
        rows[5].effects,
        format!(
            "ims:{},props:0:2::",
            hex(b"ussi reply 0000000000000001 0000000000000002 30006 MQ==")
        )
    );
    assert_eq!(rows[6].effects, "props:0:1::,ok:3:0:4f4b");
    assert_eq!(rows[6].invocation, ["-", "-", "-"]);
}

#[test]
fn sibling_cannot_cancel_or_answer_a_deferred_ussd_invocation() {
    for lane in 0..=1 {
        let other = 1 - lane;
        let rows = run(&[
            (0, lane, "defer", "1"),
            (0, lane, "Initiate", "*00#"),
            (1, other, "Cancel", ""),
            (2, other, "Respond", "1"),
            (3, other, "Initiate", "*00#"),
            (4, lane, "Initiate", "*00#"),
            (5, lane, "receipt", ""),
            (6, other, "Cancel", ""),
        ]);
        assert_eq!(rows[1].properties, ["1::", "1::"]);
        assert_eq!(rows[2].effects, format!("empty:2:{other}"));
        assert_eq!(rows[2].audit, "daemon");
        for (index, row) in rows.iter().enumerate().take(5).skip(3) {
            assert_eq!(
                row.effects,
                format!("err:{index}:{other}:WrongState:{REFUSED}")
            );
            assert_eq!(row.audit, "daemon,denied:WrongState");
        }
        assert_eq!(
            rows[5].effects,
            format!("err:5:{lane}:InProgress:{REFUSED}")
        );
        for row in &rows[2..6] {
            assert_eq!(row.invocation, rows[1].invocation);
            assert_eq!(row.properties, rows[1].properties);
            assert_eq!(row.floors, rows[1].floors);
        }
        assert_eq!(rows[6].audit, "receipt:101");
        assert_eq!(rows[6].effects, format!("props:{lane}:2::"));
        assert_eq!(rows[7].effects, format!("empty:6:{other}"));
        assert_eq!(rows[7].invocation, rows[6].invocation);
        assert_eq!(rows[7].properties, rows[6].properties);
        assert_eq!(
            rows.iter().filter(|r| r.effects.contains("write:")).count(),
            1
        );
    }
}
