use a22x_ims_core::*;

const OWN: &str = "<sip:local@[2001:db8::1]:5062>;audio";
const LOCAL: &str = "<sip:local@[2001:0db8:0::1]:5062>";
const PEER: &str = "<sip:local@[2001:db8::1]:5063>";
const REQ: &str = "REGISTER sip:example.invalid SIP/2.0\r\nCall-ID: a\r\nVia: SIP/2.0/UDP host;branch=abc;rport\r\nCSeq: 4 REGISTER\r\nExpires: 0\r\n\r\n";
const OK: &str =
    "SIP/2.0 200 OK\r\ni: a\r\nv: SIP/2.0/UDP host;branch=abc;rport=9\r\nCSeq: 4 REGISTER\r\n\r\n";

fn response(h: &str) -> String {
    format!("SIP/2.0 200 OK\r\n{h}\r\n\r\n")
}

#[test]
fn headers_are_borrowed_in_wire_order_without_body() {
    let s = "NOTIFY sip:x SIP/2.0\r\nv: a\r\nViA : b\r\nv: c\r\no: reg;id=2\r\n\r\nVia: fake\r\nCall-ID: forged";
    assert_eq!(header(s, "via"), "b");
    assert_eq!(header(s, "Call-ID"), "");
    assert_eq!(
        headers_with_compact(s, "Via").collect::<Vec<_>>(),
        ["a", "b", "c"]
    );
    assert!(subscription_packet(s));
    assert!(subscription_packet(&response("CSeq: 8\tSUBSCRIBE")));
    assert!(!subscription_packet(&response("CSeq: 8 NOTIFY")));
    assert!(!subscription_packet(&s.replace("reg;", "registration;")));
}

#[test]
fn strict_final_transaction_identity() {
    assert!(matches_response(REQ, OK));
    for bad in [
        OK.replace("200", "100"),
        OK.replace("abc", "ABC"),
        OK.replace("4 REGISTER", "5 REGISTER"),
        OK.replace("i: a", "i: x"),
        OK.replace("i: a", "i: a\r\nCall-ID: b"),
        OK.replace("rport=9", "branch=abc"),
        OK.replace("i: a", "i: a\r\nVia: unrelated;branch=bad"),
        OK.trim_end().into(),
    ] {
        assert!(!matches_response(REQ, &bad));
    }
    assert!(matches_response(
        REQ,
        &OK.replace("CSeq: ", "CSeq \t:\r\n ")
    ));
    assert_eq!(status("SIP/2.0 200"), 200);
    for s in [
        "200",
        "SIP/2.0 099 Bad",
        "SIP/2.0 200a",
        "SIP/2.0 700",
        "SIP/2.0 2🔔",
    ] {
        assert_eq!(status(s), 0);
    }
}

#[test]
fn cancel_requires_same_call_number_and_branch() {
    let i = REQ.replace("REGISTER", "INVITE");
    let c = REQ
        .replace("REGISTER", "CANCEL")
        .replace("4 CANCEL", "004\tCANCEL");
    assert!(matches_cancel(&i, &c));
    assert!(!matches_cancel(&i, &c.replace("abc", "def")));
    assert!(!matches_cancel(&i, &c.replace("004", "005")));
}

#[test]
fn counts_precede_binding_decision_and_never_report_partial_input() {
    for (fields, observed, success) in [
        (
            format!("Contact: {LOCAL};expires=60, {PEER}"),
            Some((1, 1)),
            true,
        ),
        (format!("Contact: {LOCAL};expires=0"), Some((1, 0)), false),
        (format!("Contact: {PEER}"), Some((0, 1)), false),
        (format!("Contact: {PEER}, {LOCAL};expires=bad"), None, false),
    ] {
        let mut counts = None;
        let result = binding_grant_observed(&response(&fields), OWN, 7200, |local, other| {
            counts = Some((local, other));
        });
        assert_eq!(counts, observed);
        assert_eq!(result.is_ok(), success);
    }
}

#[test]
fn nonliteral_associated_header_cannot_authorize_binding_loss() {
    let standard = "P-Associated-URI: <sip:one@example.invalid>";
    for spaces in [" ", "\t", " \t"] {
        let padded = standard.replacen(':', &format!("{spaces}:"), 1);
        assert_eq!(
            registration_aor(&response(&padded)),
            Some("sip:one@example.invalid")
        );
        for field in [
            padded.clone(),
            format!("{padded}\r\n{standard}"),
            format!("{standard}\r\n{padded}"),
        ] {
            assert!(sole_registration_aor(&response(&field)).is_none());
        }
    }
}

#[test]
fn registrar_identity_is_first_only_and_unique_when_required() {
    let h = "P-Associated-URI: \"Last, First\\\"\"\r\n \t<sip:person@example.invalid>";
    assert_eq!(
        sole_registration_aor(&response(h)),
        Some("sip:person@example.invalid")
    );
    for tail in [
        ", <sip:other@x>",
        "\r\nP-Associated-URI: <sip:second@x>",
        "\r\nX: v\r\nP-Associated-URI: <sip:third@x>",
    ] {
        let s = response(&format!("{h}{tail}"));
        assert_eq!(registration_aor(&s), Some("sip:person@example.invalid"));
        assert!(sole_registration_aor(&s).is_none());
    }
    for value in [
        "<tel:dummy>, <sip:second@x>",
        "unquoted, <sip:first@x>",
        "<sip:a b>",
        "<sip:>",
    ] {
        assert!(registration_aor(&response(&format!("P-Associated-URI: {value}"))).is_none());
    }
}

#[test]
fn contact_grant_uses_numeric_endpoint_and_minimum() {
    let s = response(&format!(
        "m: \"A, B\" {PEER};expires=21,\r\n\t{LOCAL};expires=42;audio;note=\";expires=2,x\""
    ));
    let grant = binding_grant(&s, OWN, 90).unwrap();
    assert_eq!(
        grant,
        Grant {
            lifetime: 42,
            local_count: 1,
            other_count: 1,
            peer: PeerKind::Port,
            peer_ttl: RelativeTtl::Shorter,
            same_user: Some(true),
            audio: AudioEcho::Bare
        }
    );
    let s = response(&format!(
        "Contact: {LOCAL};expires=60\r\nm: {LOCAL}\r\nExpires: 41"
    ));
    assert_eq!(binding_lifetime(&s, OWN, 100), Ok(41));
    assert_eq!(
        binding_grant(&s, OWN, 100).unwrap().audio,
        AudioEcho::Ambiguous
    );
    assert_eq!(
        binding_lifetime(&response(&format!("m: {PEER};expires=42")), OWN, 90),
        Err(Error::BindingMissing)
    );
}

#[test]
fn withdrawal_needs_no_positive_local_binding_and_unambiguous_values() {
    for h in [
        format!("Contact : {PEER};expires=120"),
        format!("m: {LOCAL};expires=0"),
        "Contact: <sip:other@example.invalid>".into(),
        "Via: x".into(),
    ] {
        assert_eq!(binding_lifetime(&response(&h), OWN, 0), Ok(0));
    }
    for bad in [
        format!("m: {LOCAL};expires=1"),
        format!("m: {LOCAL};expires=0;expires=1"),
        format!("Contact: {LOCAL}\r\nExpires: 0\r\nExpires: 1"),
        format!("m: {PEER} {LOCAL};expires=0"),
        format!("m: {PEER};expires=1,"),
        format!("m: {PEER};label=\"unterminated"),
        format!("m: {PEER};label=\"other\" {LOCAL};expires=10"),
        format!("Contact {LOCAL};expires=10"),
        "Contact: *".into(),
        "m: <sip:local@[2001:db8::1]:5062;transport=udp>;expires=0".into(),
        "m: <sip:no-host>".into(),
    ] {
        assert!(binding_lifetime(&response(&bad), OWN, 0).is_err(), "{bad}");
    }
    assert!(binding_lifetime("SIP/2.0 200 OK\r\n", OWN, 0).is_err());
}

#[test]
fn features_ignore_quoted_spoofs_and_never_report_values() {
    let s = response(&format!(
        "m: {LOCAL};note=\"+g.3gpp.icsi-ref=\\\"{MMTEL_ICSI}\\\"\""
    ));
    assert_eq!(mmtel_echo(&s, OWN), Echo::Absent);
    let s = response(&format!("m: {LOCAL};+g.3gpp.icsi-ref=\"{MMTEL_ICSI}\""));
    assert_eq!(mmtel_echo(&s, OWN), Echo::Matched);
    assert_eq!(
        mmtel_echo(&s.replace(MMTEL_ICSI, "x"), OWN),
        Echo::Different
    );
    assert_eq!(
        mmtel_echo(&s.replace("m:", &format!("m: {LOCAL},")), OWN),
        Echo::Ambiguous
    );
    assert_eq!(instance_echo(&s, OWN, None), Ok(Echo::NotSent));
    assert!(instance_parameter("00000000000000").is_err());
    let fake = "1".repeat(14);
    let s = response(&format!("m: {LOCAL}{}", instance_parameter(&fake).unwrap()));
    assert_eq!(instance_echo(&s, OWN, Some(&fake)), Ok(Echo::Matched));
}
