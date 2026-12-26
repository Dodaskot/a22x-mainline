use a22x_ims_core::*;

const SEC: u64 = 1_000_000_000;
const OWNER: (u8, u64) = (1, 8);

fn request(cseq: u32, duration: u32) -> String {
    format!("REGISTER sip:ims.example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP host;branch=branch{cseq}\r\nCall-ID: lifecycle\r\nCSeq: {cseq} REGISTER\r\nContact: <sip:local@[2001:db8::1]:5062>;audio\r\nExpires: {duration}\r\nContent-Length: 0\r\n\r\n")
}

fn response(cseq: u32, code: u16, duration: u32) -> String {
    format!("SIP/2.0 {code} Response\r\nVia: SIP/2.0/UDP host;branch=branch{cseq}\r\nCall-ID: lifecycle\r\nCSeq: {cseq} REGISTER\r\nContact: <sip:local@[2001:db8::1]:5062>;expires={duration}\r\nContent-Length: 0\r\n\r\n")
}

#[test]
fn initial_handoff_and_refresh_do_not_steal_unrelated_signaling() {
    let mut r = Registration::new(OWNER);
    assert_eq!(
        r.begin(OWNER, 1, 0, Kind::Initial, 10, &request(1, 90)),
        Ok(Step::Send {
            path: 10,
            attempt: 1
        })
    );
    assert_eq!(r.deadline_ns(), Some(4 * SEC));
    assert_eq!(
        r.observe(OWNER, 1, 1, 10, "INVITE sip:x SIP/2.0\r\n\r\n"),
        Ok(Step::Unrelated)
    );
    assert_eq!(
        r.observe(OWNER, 1, 2, 20, &response(1, 401, 0)),
        Ok(Step::Ignored)
    );
    assert_eq!(
        r.observe(OWNER, 1, 3, 10, &response(1, 401, 0)),
        Ok(Step::Challenge)
    );
    assert_eq!(
        r.observe(OWNER, 1, 4, 10, &response(1, 401, 0)),
        Ok(Step::Ignored)
    );
    assert_eq!(r.deadline_ns(), None);
    assert_eq!(r.tick(OWNER, 1, 5), Ok(Step::Waiting));
    assert_eq!(
        r.protected(OWNER, 1, 6, 10, &request(2, 90)),
        Err(Error::InvalidPath)
    );
    assert_eq!(
        r.protected(OWNER, 1, 6, 20, &request(2, 90).replace("local@", "other@")),
        Err(Error::InvalidContext)
    );
    assert_eq!(
        r.protected(OWNER, 1, 6, 20, &request(2, 90)),
        Ok(Step::Send {
            path: 20,
            attempt: 1
        })
    );
    assert_eq!(r.deadline_ns(), Some(6 * SEC + 6));
    assert_eq!(
        r.observe(OWNER, 1, 7, 10, &response(2, 200, 75)),
        Ok(Step::Ignored)
    );
    assert_eq!(
        r.observe(OWNER, 1, 8, 20, &response(2, 200, 75)),
        Ok(Step::Accepted {
            path: 20,
            lifetime: 75
        })
    );
    assert!(!r.in_progress());
    assert_eq!(
        r.observe(OWNER, 1, 9, 20, &response(2, 200, 75)),
        Err(Error::Stale)
    );
    assert_eq!(
        r.begin(OWNER, 2, 10, Kind::Refresh, 20, &request(3, 120)),
        Ok(Step::Send {
            path: 20,
            attempt: 1
        })
    );
    assert_eq!(
        r.observe(OWNER, 2, 11, 20, &response(3, 200, 45)),
        Ok(Step::Accepted {
            path: 20,
            lifetime: 45
        })
    );
}

#[test]
fn refreshed_path_has_asymmetric_success_and_error_rules() {
    for code in [200, 403, 401] {
        let mut r = Registration::new(OWNER);
        r.begin(OWNER, 1, 0, Kind::Refresh, 1, &request(1, 90))
            .unwrap();
        assert_eq!(
            r.observe(OWNER, 1, 1, 1, &response(1, 401, 0)),
            Ok(Step::Challenge)
        );
        r.protected(OWNER, 1, 2, 2, &request(2, 90)).unwrap();
        assert_eq!(
            r.observe(OWNER, 1, 3, 2, "NOTIFY sip:x SIP/2.0\r\n\r\n"),
            Ok(Step::Ignored)
        );
        assert_eq!(
            r.observe(OWNER, 1, 4, 1, "NOTIFY sip:x SIP/2.0\r\n\r\n"),
            Ok(Step::Unrelated)
        );
        let correct = if code == 200 { 2 } else { 1 };
        assert_eq!(
            r.observe(OWNER, 1, 5, 3 - correct, &response(2, code, 90)),
            Ok(Step::Ignored)
        );
        let result = if code == 200 {
            Step::Accepted {
                path: 2,
                lifetime: 90,
            }
        } else {
            Step::Rejected(code)
        };
        assert_eq!(
            r.observe(OWNER, 1, 6, correct, &response(2, code, 90)),
            Ok(result)
        );
    }
}

#[test]
fn withdrawal_cannot_remove_a_different_binding() {
    let mut r = Registration::new(OWNER);
    r.begin(OWNER, 1, 0, Kind::Refresh, 1, &request(1, 90))
        .unwrap();
    r.observe(OWNER, 1, 0, 1, &response(1, 200, 90)).unwrap();
    assert_eq!(
        r.begin(
            OWNER,
            2,
            1,
            Kind::Withdrawal,
            1,
            &request(2, 0).replace("local@", "other@")
        ),
        Err(Error::InvalidContext)
    );
    r.begin(OWNER, 2, 1, Kind::Withdrawal, 1, &request(2, 0))
        .unwrap();
    assert_eq!(
        r.observe(OWNER, 2, 2, 1, &response(2, 200, 1)),
        Err(Error::BindingActive)
    );
    assert_eq!(
        r.begin(
            OWNER,
            3,
            3,
            Kind::FreshWithdrawal,
            1,
            &request(3, 0).replace("ims.", "other.")
        ),
        Err(Error::InvalidContext)
    );
    r.begin(OWNER, 3, 3, Kind::FreshWithdrawal, 1, &request(3, 0))
        .unwrap();
    assert_eq!(
        r.observe(OWNER, 3, 4, 1, &response(3, 401, 0)),
        Ok(Step::Challenge)
    );
    r.protected(OWNER, 3, 5, 3, &request(4, 0)).unwrap();
    assert_eq!(
        r.observe(OWNER, 3, 6, 3, &response(4, 200, 0)),
        Ok(Step::Accepted {
            path: 3,
            lifetime: 0
        })
    );
    assert_eq!(
        r.begin(OWNER, 4, 7, Kind::FreshWithdrawal, 1, &request(5, 0)),
        Err(Error::InvalidContext)
    );
}

#[test]
fn timeout_generation_and_cancellation_are_bounded() {
    let mut r = Registration::new(OWNER);
    let mut second = Registration::new((2, 8));
    r.begin(OWNER, 1, 0, Kind::Initial, 1, &request(1, 90))
        .unwrap();
    second
        .begin((2, 8), 1, 0, Kind::Initial, 1, &request(1, 90))
        .unwrap();
    assert_eq!(r.tick((2, 8), 1, SEC), Err(Error::Stale));
    assert_eq!(r.tick((1, 9), 1, SEC), Err(Error::Stale));
    assert_eq!(r.tick(OWNER, 2, SEC), Err(Error::Stale));
    assert_eq!(r.tick(OWNER, 1, SEC), Ok(Step::Waiting));
    assert_eq!(r.tick(OWNER, 1, 0), Err(Error::Stale));
    assert_eq!(
        r.tick(OWNER, 1, 4 * SEC),
        Ok(Step::Send {
            path: 1,
            attempt: 2
        })
    );
    assert_eq!(
        r.tick(OWNER, 1, 8 * SEC),
        Ok(Step::Send {
            path: 1,
            attempt: 3
        })
    );
    assert_eq!(r.tick(OWNER, 1, 12 * SEC), Ok(Step::Timeout));
    assert_eq!(r.tick(OWNER, 1, 13 * SEC), Err(Error::Stale));
    assert!(second.in_progress());
    second.interrupt((2, 8)).unwrap();
    assert!(!second.in_progress());
    assert_eq!(
        second.observe((2, 8), 1, SEC, 1, &response(1, 401, 0)),
        Err(Error::Stale)
    );
    assert_eq!(
        r.begin(OWNER, 2, u64::MAX, Kind::Initial, 1, &request(2, 90)),
        Err(Error::Overflow)
    );
    assert!(!r.in_progress());
}

#[test]
fn no_unchallenged_initial_grant_or_reused_sequence_after_interrupt() {
    let mut r = Registration::new(OWNER);
    r.begin(OWNER, 1, 0, Kind::Initial, 1, &request(1, 90))
        .unwrap();
    assert_eq!(
        r.observe(OWNER, 1, 1, 1, &response(1, 200, 90)),
        Ok(Step::Rejected(200))
    );
    r.begin(OWNER, 2, 2, Kind::Initial, 1, &request(2, 90))
        .unwrap();
    assert_eq!(
        r.begin(OWNER, 3, 2, Kind::Initial, 1, &request(3, 90)),
        Err(Error::Busy)
    );
    r.observe(OWNER, 2, 3, 1, &response(2, 401, 0)).unwrap();
    r.interrupt(OWNER).unwrap();
    assert_eq!(
        r.protected(OWNER, 2, 4, 2, &request(3, 90)),
        Err(Error::Stale)
    );
    assert_eq!(
        r.begin(OWNER, 3, 5, Kind::Initial, 1, &request(2, 90)),
        Err(Error::Stale)
    );
}

#[test]
fn public_identity_and_route_order() {
    let ok = "SIP/2.0 200 OK\r\nP-Associated-URI: <sip:a@test.invalid>, <tel:test>\r\nService-Route: <sip:a;lr>,<sip:b;lr>\r\nService-Route: <sip:c;lr>\r\n\r\n";
    let out = accepted_route(ok, "fallback").unwrap();
    assert_eq!(out.identity, "sip:a@test.invalid");
    assert_eq!(out.routes, ["<sip:a;lr>", "<sip:b;lr>", "<sip:c;lr>"]);
}

#[test]
fn public_and_protected_prefixes_are_disjoint_and_header_safe() {
    let user = "00101".to_string() + &"0".repeat(10);
    let equipment = "1".repeat(14);
    let local = "2001:db8::1".parse().unwrap();
    let peer = "2001:db8::2".parse().unwrap();
    let advertised = [peer];
    let mut fields = RegisterFields {
        registrar: None,
        home: "00101",
        user: &user,
        local,
        policy: VoicePolicy::default(),
        call_id: "lifecycle",
        tag: "tag",
        sequence: 1,
        branch: 1,
        expires: 90,
        client: "test-only",
    };
    let public = contact(&user, local, 5062).unwrap();
    let offer = fields.prefix(RegisterPath::Offer).unwrap();
    assert_eq!(header(&offer, "Contact"), public);
    assert!(!offer.contains("sip.instance"));
    assert!(!offer.contains("smsip"));
    assert!(!offer.contains("Authorization:"));
    assert!(header(&offer, "Via").contains("]:5060;"));
    let mut reg = Registration::new(OWNER);
    reg.begin(OWNER, 1, 0, Kind::Initial, 1, &(offer + REGISTER_TRAILER))
        .unwrap();
    let challenge = response(1, 401, 0).replace("branch1", "z9hG4bK1");
    assert_eq!(reg.observe(OWNER, 1, 1, 1, &challenge), Ok(Step::Challenge));
    fields.sequence = 2;
    fields.branch = 2;
    let protected = fields
        .prefix(RegisterPath::Protected {
            peer,
            advertised: &advertised,
            verify: "verified",
            access: Some("test"),
            equipment: Some(&equipment),
            smsip: false,
        })
        .unwrap();
    assert!(!protected.contains("smsip"));
    assert!(header(&protected, "Via").contains("]:5062;"));
    assert!(header(&protected, "Contact").contains("sip.instance"));
    assert_eq!(header(&protected, "P-Access-Network-Info"), "test");
    reg.protected(OWNER, 1, 2, 2, &(protected + REGISTER_TRAILER))
        .unwrap();
    let accepted = response(2, 200, 90)
        .replace("branch2", "z9hG4bK2")
        .replace("local@", &format!("{user}@"));
    assert_eq!(
        reg.observe(OWNER, 1, 3, 2, &accepted),
        Ok(Step::Accepted {
            path: 2,
            lifetime: 90
        })
    );
    assert!(fields
        .prefix(RegisterPath::Protected {
            peer,
            advertised: &[],
            verify: "verified",
            access: None,
            equipment: Some(&equipment),
            smsip: false,
        })
        .is_err());
    // Only the protected request names SMS over IMS, and only if asked to.
    let tagged = fields
        .prefix(RegisterPath::Protected {
            peer,
            advertised: &advertised,
            verify: "verified",
            access: None,
            equipment: Some(&equipment),
            smsip: true,
        })
        .unwrap();
    let named = header(&tagged, "Contact");
    assert!(named.contains(";+g.3gpp.smsip;+sip.instance="));
    for (reply, echoed) in [
        (format!("{public};+g.3gpp.smsip;expires=90"), true),
        (format!("{public};+G.3GPP.SMSIP;expires=90"), true),
        (format!("{public};expires=90"), false),
        (format!("{public};+g.3gpp.smsip=\"no\""), false),
        (format!("{public};note=\"+g.3gpp.smsip\""), false),
        ("<sip:other@[2001:db8::9]:5062>;+g.3gpp.smsip".into(), false),
        (
            format!("{public};+g.3gpp.smsip, {public};+g.3gpp.smsip"),
            false,
        ),
    ] {
        let text = format!("SIP/2.0 200 OK\r\nContact: {reply}\r\n\r\n");
        assert_eq!(smsip_echo(&text, &public), echoed, "{reply}");
    }
    fields.client = "offer\r\nUnexpected: injected";
    assert!(fields.prefix(RegisterPath::Offer).is_err());
    assert!(contact("bad\n", local, 5062).is_err());
}

#[test]
fn ambiguous_outbound_contacts_and_lengths_are_rejected_without_consuming_serial() {
    let mut r = Registration::new(OWNER);
    let request = request(1, 90);
    for malformed in [
        request.replace(";audio", ";audio, <sip:b@[2001:db8::2]:5062>"),
        request.replace("Content-Length: 0", "l: 1"),
        request.replace("Content-Length: 0", "l: 0\r\nContent-Length: 0"),
    ] {
        assert!(r.begin(OWNER, 1, 0, Kind::Initial, 1, &malformed).is_err());
    }
    assert!(r.begin(OWNER, 1, 0, Kind::Initial, 1, &request).is_ok());
}

#[test]
fn fresh_offer_has_at_most_two_distinct_advertised_slots() {
    let mut r = Registration::new(OWNER);
    let req = request(1, 90);
    for paths in [&[][..], &[10, 10], &[10, 20, 30]] {
        assert_eq!(
            r.begin_fresh(OWNER, 1, 0, paths, &req),
            Err(Error::InvalidPath)
        );
    }
    assert_eq!(
        r.begin_fresh(OWNER, 1, 0, &[10, 20], &req),
        Ok(Step::Send {
            path: 10,
            attempt: 1
        })
    );
    for n in 1..=5 {
        let path = if n < 3 { 10 } else { 20 };
        let attempt = (n % 3 + 1) as u8;
        assert_eq!(
            r.tick(OWNER, 1, n * 4 * SEC),
            Ok(Step::Send { path, attempt })
        );
    }
    assert_eq!(
        r.observe(OWNER, 1, 20 * SEC, 10, &response(1, 401, 0)),
        Ok(Step::Ignored)
    );
    assert_eq!(r.tick(OWNER, 1, 24 * SEC), Ok(Step::Timeout));
    r.begin_fresh(OWNER, 2, 25 * SEC, &[10, 20], &request(2, 90))
        .unwrap();
    assert_eq!(
        r.observe(OWNER, 2, 25 * SEC, 10, &response(2, 401, 0)),
        Ok(Step::Challenge)
    );
    r.protected(OWNER, 2, 25 * SEC, 30, &request(3, 90))
        .unwrap();
    r.tick(OWNER, 2, 31 * SEC).unwrap();
    r.tick(OWNER, 2, 37 * SEC).unwrap();
    assert_eq!(r.tick(OWNER, 2, 43 * SEC), Ok(Step::Timeout));
}

#[test]
fn an_operator_can_ask_for_a_kind_of_identity() {
    use Naming::*;
    let answer = |list: &str| format!("SIP/2.0 200 OK\r\nP-Associated-URI: {list}\r\n\r\n");
    let both = answer("<sip:a@test.invalid>, <tel:1>, <tel:2>");
    let swapped = answer("<tel:1>,\"A, B\" <sip:a@test.invalid>");
    let sip = "sip:a@test.invalid";
    for (naming, text, wanted) in [
        (First, &both, sip),
        (Tel, &both, "tel:1"),
        (Sip, &both, sip),
        (First, &swapped, "tel:1"),
        (Tel, &swapped, "tel:1"),
        (Sip, &swapped, sip),
        // Without one of that kind the default stays.
        (Tel, &answer("<sip:a@test.invalid>"), sip),
        (Sip, &answer("<tel:1>"), "tel:1"),
    ] {
        assert_eq!(naming.of(text), Some(wanted), "{naming:?}");
    }
    assert_eq!(Tel.of("SIP/2.0 200 OK\r\n\r\n"), None);
}
