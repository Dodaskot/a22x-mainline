use super::*;

#[test]
fn exact_context_with_mixed_retained_reports_and_unrelated_status() {
    let status =
        "SIM2 ABSENT\r\nSIM1 READY events=4294967294 latest=PB_INIT_COMPLETE query=SIM_READY\r\n";
    let state = "ignored stop=0 blocked=00 finished=0 error=0 registered=12 domain=3 state=6 t_first=0007\n";
    let reports = "\"PLMN\": \"00102\"\n \"PLMN\" \t: \"00102\"\n";
    let c = cb_context("001010", status, state, reports).unwrap();
    assert_eq!(c.home.digits(), "001010");
    assert_eq!(c.serving.digits(), "00102");
    assert!(c.roaming);
    assert_eq!((c.first_ms, c.sim_events), (7, u32::MAX - 1));
    for bad in [
        "",
        "\"PLMN\": \"00102\"",
        "\"PLMN\": \"00102a\"\n",
        "\"PLMN\": \"0010200\"\n",
        "\"PLMN\":\"00102\" \"PLMN\":\"00103\"\n",
        "\"PLMN\":\"00102\" \"PLMN\"\n",
    ] {
        assert!(cb_context("00101", STATUS, STATE, bad).is_none());
    }
    for bad in ["", "0010", "0100x", "0000000", "００１０１"] {
        assert!(cb_context(bad, STATUS, STATE, REPORTS).is_none());
    }
}

#[test]
fn status_registration_and_runtime_are_all_required() {
    for s in [
        STATUS.repeat(2),
        STATUS.replace("=3", "=03"),
        STATUS.replace("=3", "=4294967295"),
        STATUS.replace("=3", "=0"),
        STATUS.replace("=INIT", "=i"),
        STATUS.replace("READY", "PIN"),
        STATUS.replace("=READY", "=NOT_READY"),
        STATUS.trim().into(),
    ] {
        assert!(cb_context("00101", &s, STATE, REPORTS).is_none());
    }
    for s in [
        STATE.repeat(2),
        STATE.replace("registered=4", "registered=8"),
        STATE.replace("stop=0", "stop=1"),
        STATE.replace("t_first=7", "t_first=4294967295"),
        STATE.replace("error=0", "error=+0"),
        STATE.replace("t_first=7", "t_first=0"),
        STATE.replace("state=2", "state=3"),
        STATE.replace("blocked=0", "blocked"),
        STATE.trim().into(),
    ] {
        assert!(cb_context("00101", STATUS, &s, REPORTS).is_none());
    }
    for conditions in [
        Conditions {
            radio_off: true,
            ..CONDITIONS
        },
        Conditions {
            sim_ready: false,
            ..CONDITIONS
        },
        Conditions {
            identity_received: false,
            ..CONDITIONS
        },
        Conditions {
            owns_bus_name: false,
            ..CONDITIONS
        },
    ] {
        assert!(context().active(conditions).is_none());
    }
}

#[test]
fn file_witness_must_be_single_regular_stable_and_private() {
    let raw = b"{}";
    let s = stamp(raw);
    assert!(Document::checked(raw, s, s, ID).is_some());
    let writable = FileStamp { mode: 0o600, ..s };
    assert!(Document::checked(raw, writable, writable, ID).is_some());
    for bad in [
        FileStamp {
            regular: false,
            ..s
        },
        FileStamp { links: 2, ..s },
        FileStamp { uid: 1, ..s },
        FileStamp { size: 4, ..s },
        FileStamp { mode: 0o640, ..s },
        FileStamp { mode: 0o4600, ..s },
    ] {
        assert!(Document::checked(raw, bad, bad, ID).is_none());
    }
    assert!(Document::checked(raw, s, FileStamp { ctime_ns: 0, ..s }, ID).is_none());
    assert!(Document::checked(raw, s, FileStamp { mtime_ns: 0, ..s }, ID).is_none());
    assert!(Document::checked(raw, s, s, FileIdentity { device: 1, ..ID }).is_none());
    for raw in [&[][..], &[0; 16385][..]] {
        assert!(Document::checked(raw, stamp(raw), stamp(raw), ID).is_none());
    }
}

#[test]
fn explicit_scope_only_with_complete_valid_rule_set() {
    let doc = profile(9);
    let select = |s: &str| cb_select(s.as_bytes(), context(), INVOCATION, 9);
    let offer = select(&doc).unwrap();
    assert_eq!(offer.ranges, vec![(0, 1), (259, 65535)]);
    assert_eq!(offer.issued_ns, 9);
    assert!(select(&doc.replace("version", r#"\u0076ersion"#)).is_some());
    assert!(select(&doc.replace("[0,1]", "[-0,1]")).is_some());
    assert!(select(&doc.replace(
        "[0,1],[259,65535]",
        "[0,0],[1,1],[2,2],[3,3],[4,4],[5,5],[6,6]"
    ))
    .is_some());
    let other = r#"{"home":"00101","serving":"00103","roaming":true,"ranges":[[0,1]]}"#;
    let multiple = doc.replace("\"rules\":[", &format!("\"rules\":[{other},"));
    assert!(select(&multiple).is_some());
    assert!(select(&multiple.replace(other, &format!("{other},{other}"))).is_none());
    assert!(select(&multiple.replace(other, &other.replace("[0,1]", "[9,1]"))).is_none());
    for bad in [
        doc.replace("version\":1", "version\":true"),
        doc.replace("slot\":1", "slot\":1.0"),
        doc.replace("slot\":1", "slot\":01"),
        doc.replace("slot\":1", "slot\":2"),
        doc.replace("false", "0"),
        doc.replace("\"slot\"", r#""sl\u006ft":1,"slot""#),
        doc.replace("\"rules\"", r#""extra":1,"rules""#),
        doc.replace("\"ranges\"", r#""home":"00101","ranges""#),
        doc.replace("00102", "001020"),
        doc.replace(
            "[0,1],[259,65535]",
            "[0,0],[1,1],[2,2],[3,3],[4,4],[5,5],[6,6],[7,7]",
        ),
        doc.replace("[0,1],[259,65535]", ""),
        doc.replace("[0,1]", "[0,1,2]"),
        doc.replace("[0,1]", "[0,259]"),
        doc.replace("[0,1]", "[1,0]"),
        doc.replace("[0,1]", "[0,-1]"),
        doc.replace("65535", "65536"),
        doc.replace("20000000000", "18446744073709551615"),
        doc.replace("20000000000", "18446744073709551616"),
        doc.replace("20000000000", "9"),
        doc.replace("issued_ns\":9", "issued_ns\":10"),
        doc.replace("sim_events\":3", "sim_events\":4"),
        doc.replace("00101", "0010"),
        doc.replace("1,\"slot", "1e0,\"slot"),
        format!("{doc}x"),
        format!("{} ", " ".repeat(16384)),
    ] {
        assert!(select(&bad).is_none());
    }
    assert!(cb_select(doc.as_bytes(), context(), &INVOCATION.to_uppercase(), 9).is_none());
    assert!(cb_select(doc.as_bytes(), context(), INVOCATION, u64::MAX).is_none());
}
