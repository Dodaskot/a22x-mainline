use super::*;
use a22x_ims_runtime::service::dispatch::cp;

const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};

#[test]
fn all_cp_headers_use_the_original_lane_sequence_and_verdict_only() {
    let codes = [
        "0206", "1601", "1602", "1603", "1604", "1605", "1606", "1608", "1609", "160a", "1611",
        "1612", "1619",
    ];
    for (owner, port) in [(ONE, "ipc0"), (TWO, "ipc1")] {
        for (command, code) in COMMANDS.into_iter().zip(codes) {
            for verdict in ["0080", "0481"] {
                let raw = format!("00041\t70  {port} 8001/2 {code}03{verdict}");
                let event = fixture(owner, format!("{raw}abcdef\n").as_bytes()).unwrap();
                assert_eq!(event.data, raw.as_bytes());
                assert_eq!(clip(&event, owner, command, 40).unwrap().line(), raw);
                assert!(clip(&event, owner, command, 41).is_none());
                assert!(clip(&event, owner, command, 42).is_none());
                for other in COMMANDS {
                    if command != other {
                        assert!(clip(&event, owner, other, 40).is_none());
                    }
                }
            }
        }
    }
}

#[test]
fn an_option_event_shows_its_number_and_session_only() {
    for (field, owner, seen) in [
        (&b"0600"[..], ONE, Some((6, true))),
        (b"0100", ONE, Some((1, true))),
        (b"0108", TWO, Some((1, true))),
        (b"0208", ONE, Some((2, false))),
        (b"0900112233", ONE, Some((9, true))),
        (b"010", ONE, None),
        (b"zz00", ONE, None),
        (b"", ONE, None),
    ] {
        assert_eq!(media_note(field, owner), seen);
    }
}

#[test]
fn packets_and_their_absence_are_told_apart_for_the_own_session() {
    let live = cfg!(all(feature = "service", not(feature = "guest")));
    for (owner, port, ours, other) in [(ONE, "ipc0", "00", "08"), (TWO, "ipc1", "08", "00")] {
        for (event, session, told) in [
            ("06", ours, Some(true)),
            ("01", ours, live.then_some(false)),
            ("02", ours, None),
            ("06", other, None),
            ("01", other, None),
        ] {
            let raw = format!("41 70 {port} 1605/3 {event}{session}\n");
            let seen = fixture(owner, raw.as_bytes()).unwrap();
            assert_eq!(packets(&seen), told, "{raw}");
            // A missing packet is never the receipt of a command.
            assert_eq!(for_live_ims(&seen, |_| Some(owner)), told == Some(true));
        }
        let receipt = format!("41 70 {port} 8001/2 1605030080\n");
        assert_eq!(packets(&fixture(owner, receipt.as_bytes()).unwrap()), None);
    }
}

#[test]
fn cp_does_not_consume_or_reclassify_ussd_voice_or_other_slots() {
    let input = b"38 70 ipc0 8001/2 0c08030080\n\
                  39 70 ipc0 8001/2 1606030080\n\
                  40 70 ipc1 8001/2 0C07030281aa\n\
                  41 70 ipc1 8001/2 0C0803048100\n\
                  42 70 ipc0 8001/2 0401030080\n";
    let ring = Ring::parse(input.to_vec(), crate::wire::Kind::Sec).unwrap();
    let rows = ring.since(37).unwrap();
    assert_eq!(rows.len(), 5);
    for (row, owner) in rows.iter().zip([ONE, ONE, TWO, TWO, ONE]) {
        let (command, kind, sec, data) = response(&ring, row, owner).unwrap();
        assert_eq!((command, kind), (0x8001, 2));
        match (row.sequence, sec) {
            (38, SecFrame::Verdict) => assert_eq!(data, [12, 8, 3, 0, 128]),
            (39, SecFrame::Other) => assert_eq!(data, b"39 70 ipc0 8001/2 1606030080"),
            (40, SecFrame::Management(0x8102)) => assert!(data.is_empty()),
            (41, SecFrame::Verdict) => assert_eq!(data, [12, 8, 3, 4, 129, 0]),
            (42, SecFrame::Other) => assert!(data.is_empty()),
            _ => panic!("unexpected SEC classification"),
        }
    }
    assert_eq!(ring.head(), 42);
    assert!(ring.since(42).unwrap().is_empty());
}

#[test]
fn only_a_fresh_device_set_response_can_be_clipped() {
    let row = b"11 99 ipc0 8001/2 1612030080\n";
    let mut event = fixture(ONE, row).unwrap();
    let check = |e: &Event| clip(e, ONE, Command::Activity, 10).is_some();
    assert!(check(&event));
    assert!(!check(
        &fixture(
            Binding {
                generation: 8,
                ..ONE
            },
            row
        )
        .unwrap()
    ));
    assert!(clip(&event, TWO, Command::Activity, 10).is_none());
    for line in [
        "11 99 ipc1 8001/2 1612030080\n",
        "11 99 ipc0 8001/3 1612030080\n",
        "11 99 ipc0 8001/2 1612050080\n",
        "11 99 ipc0 8001/2 16120300\n",
        "11 99 ipc0 8001/2 1612030080X\n",
        "11 99 ipc0 8001/2 1612030080 extra\n",
        "11 99 ipc0 8001/2 1612030080",
        "11 99 ipc0 8001/2 0c08030080\n",
        "11 99 ipc0 8001/2 0c07030080\n",
        "11 99 ipc0 8001/2 1612030080\n12 99 ipc0 8001/2 1612030080\n",
    ] {
        assert!(!fixture(ONE, line.as_bytes()).is_some_and(|e| check(&e)));
    }
    event.stamp_ms += 1;
    assert!(!check(&event));
    event.stamp_ms -= 1;
    event.sequence += 1;
    assert!(!check(&event));
    event.sequence -= 1;
    event.tag = 1;
    assert!(!check(&event));
    event.tag = 0;
    event.sec = None;
    assert!(!check(&event));
}

#[test]
fn a_refusal_shows_its_code_and_a_success_none() {
    for (code, seen) in [("0080", None), ("0180", Some(0x8001)), ("1a00", Some(0x1a))] {
        let row = format!("11 99 ipc0 8001/2 161203{code}\n");
        let event = fixture(ONE, row.as_bytes()).unwrap();
        let clip = clip(&event, ONE, Command::Activity, 10).unwrap();
        assert_eq!(clip.refused(), seen);
    }
}

#[test]
fn exact_clip_completes_the_issued_cp_token_in_both_directions() {
    for (owner, port) in [(ONE, "ipc0"), (TWO, "ipc1")] {
        for (body, verdict) in [
            ("0080", cp::Verdict::Accepted),
            ("0581", cp::Verdict::Refused),
        ] {
            let mut state = cp::State::new(owner);
            let sent = state.prepare(owner, 5, 1, cp::activity(true)).unwrap();
            let token = sent.token;
            let update = state
                .observe(
                    owner,
                    2,
                    cp::Event::Sent {
                        token,
                        before_seq: 42,
                    },
                )
                .unwrap();
            assert!(matches!(update, cp::Update::Pending));
            let raw = format!("43 10 {port} 8001/2 161203{body}\n");
            let event = fixture(owner, raw.as_bytes()).unwrap();
            let receipt = clip(&event, owner, sent.command, 42).unwrap();
            let record = cp::Event::Record {
                token,
                line: receipt.line(),
            };
            let cp::Update::Complete(report) = state.observe(owner, 3, record).unwrap() else {
                panic!("record did not resolve the issued command");
            };
            let got = report.results().next().unwrap();
            assert_eq!(
                (got.token, got.command, got.verdict),
                (token, sent.command, verdict)
            );
        }
    }
}
