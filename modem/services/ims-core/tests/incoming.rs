//! Synthetic server requests interleaved with local client transactions.
use a22x_ims_core::*;

const TOP: &str = "SIP/2.0/TCP [2001:db8::7]:5060;branch=z9hG4bK-edge";
const NEXT: &str = "SIP/2.0/UDP proxy.example.invalid;branch=z9hG4bK-inner";
const CALL: &str = "incoming@example.invalid";
const CONTACT: &str = "<sip:local@[2001:db8::1]:5062>";
const SDP: &str = concat!(
    "v=0\r\no=- 1 1 IN IP6 2001:db8::a\r\ns=-\r\nc=IN IP6 2001:db8::a\r\nt=0 0\r\n",
    "m=audio 49170 RTP/AVP 96 101\r\na=rtpmap:96 AMR-WB/16000\r\n",
    "a=rtpmap:101 telephone-event/16000\r\na=sendrecv\r\na=ptime:20\r\n",
);

fn packet(method: &str) -> String {
    let (extra, body) = if method == "INVITE" {
        (
            "m: <sip:remote@peer.example.invalid>\r\nk: 100rel, timer\r\nc: application/sdp\r\n",
            SDP,
        )
    } else {
        ("", "")
    };
    format!(
        "{method} sip:local@[2001:db8::1]:5062 SIP/2.0\r\nV : {TOP}\r\nVia: {NEXT}\r\n\
         Max-Forwards: 66\r\nf: <sip:remote@example.invalid>;tag=peer\r\n\
         t: <sip:local@example.invalid>\r\ni: {CALL}\r\nCSeq: 37 {method}\r\n\
         {extra}l: {}\r\n\r\n{body}",
        body.len()
    )
}

fn long(packet: &str) -> String {
    packet
        .replace("V :", "Via:")
        .replace("\r\ni:", "\r\nCall-ID:")
}

fn combined(packet: &str) -> String {
    packet.replace("\r\nVia: ", ", ")
}

#[test]
fn queued_cancel_accepts_both_spellings_and_preserves_wire_order() {
    let invite = packet("INVITE");
    let cancel = packet("CANCEL");
    for i in [
        invite.clone(),
        long(&invite),
        combined(&invite),
        combined(&invite).replace("edge, ", "edge \t,\t"),
    ] {
        for c in [cancel.clone(), long(&cancel), combined(&cancel)] {
            assert!(matches_cancel(&i, &c));
            let pending = PendingInvite::parse(&i).expect("compact INVITE");
            assert!(pending.matches(&c));
            assert!(!pending.matches(&c.replace("z9hG4bK-edge", "z9hG4bK-other")));
            assert!(!pending.matches(&c.replace("37 CANCEL", "38 CANCEL")));
            assert!(!pending.matches(&c.replace(CALL, "other@example.invalid")));
        }
    }
}

#[test]
fn queued_cancel_rejects_ambiguous_keys_and_never_uses_a_lower_via() {
    let invite = long(&packet("INVITE"));
    let pending = PendingInvite::parse(&invite).unwrap();
    let cancel = long(&packet("CANCEL"));
    for field in [
        "i: incoming@example.invalid",
        "Call-ID: other",
        "CSeq: 37 CANCEL",
    ] {
        let c = cancel.replace("Max-Forwards: 66", field);
        assert!(!pending.matches(&c));
        let i = invite.replace("Max-Forwards: 66", &field.replace("CANCEL", "INVITE"));
        assert!(PendingInvite::parse(&i).is_none());
    }
    for bad in [
        invite.replace(TOP, &format!("{TOP};branch=second")),
        combined(&invite).replace(";branch=z9hG4bK-edge", ""),
        invite.replace(TOP, "SIP/2.0/TCP [2001:db8::7]:5060"),
    ] {
        assert!(PendingInvite::parse(&bad).is_none());
    }
}

#[test]
fn refresh_overlap_keeps_matching_cancel_on_the_original_stream() {
    let old = Route {
        path: 8,
        stream: Some(71),
    };
    let invite = combined(&packet("INVITE"));
    let cancel = long(&packet("CANCEL"));
    let mut routes = Routes::new(1, old.path);
    assert!(routes.inbound(1, 0, old, &invite).unwrap());
    assert_eq!(routes.adopt(1, 1, 9, 80), Ok(Some(80)));
    assert_eq!(routes.inbound(2, 2, old, &cancel), Err(Error::Stale));
    assert!(!routes
        .inbound(
            1,
            2,
            Route {
                stream: Some(72),
                ..old
            },
            &cancel
        )
        .unwrap());
    for bad in [
        cancel.replace("[2001:db8::7]", "[2001:db8::8]"),
        cancel.replace("z9hG4bK-edge", "z9hG4bK-wrong"),
        cancel.replace("z9hG4bK-inner", "z9hG4bK-wrong"),
        cancel.replace(&format!("Via: {NEXT}\r\n"), ""),
        cancel.replace("37 CANCEL", "38 CANCEL"),
        cancel.replace(CALL, "other@example.invalid"),
        packet("INVITE").replace(CALL, "new@example.invalid"),
    ] {
        assert!(!routes.inbound(1, 3, old, &bad).unwrap());
    }
    assert!(routes.inbound(1, 4, old, &cancel).unwrap());
    assert!(routes.inbound(1, 4, old, &packet("ACK")).unwrap());
    let reply = format!("SIP/2.0 200 OK\r\n{}", cancel.split_once("\r\n").unwrap().1);
    assert_eq!(routes.answer(1, 5, &reply, None), Err(Error::InvalidPath));
    assert_eq!(routes.answer(1, 5, &reply, Some(old)), Ok(old));
    assert!(!routes.inbound(1, 80, old, &cancel).unwrap());
    assert_eq!(
        routes.answer(1, 81, &reply, Some(old)),
        Err(Error::InvalidPath)
    );
}

fn register(sequence: u32) -> String {
    RegisterMetadata {
        domain: "ims.example.invalid",
        local: "2001:db8::1".parse().unwrap(),
        via_port: 5062,
        contact: CONTACT,
        call_id: "register@example.invalid",
        sequence,
        branch: sequence.into(),
        expires: 600,
    }
    .render()
    .unwrap()
}

fn reply(request: &str, code: u16) -> String {
    let (call, seq, via) = transaction_key(request);
    format!("SIP/2.0 {code} Response\r\nv: {via}\r\ni: {call}\r\nCSeq: {seq}\r\nm: {CONTACT};expires=600\r\nl: 0\r\n\r\n")
}

#[test]
fn active_registration_reader_defers_invite_without_consuming_the_response() {
    let register = register(5);
    let subscribe = packet("SUBSCRIBE").replace(CALL, "subscribe@example.invalid");
    let notify = packet("NOTIFY").replace("l: 0", "o: reg;id=4\r\nl: 0");
    for request in [&subscribe, &register] {
        let expected = Expected::new(request).unwrap();
        let mut pending = Pending::default();
        let invite = packet("INVITE");
        let cancel = packet("CANCEL");
        let foreign = cancel.replace(CALL, "other@example.invalid");
        let unrelated = packet("OPTIONS");
        for text in [&unrelated, &invite, &foreign, &cancel] {
            assert_eq!(expected.classify(text), Match::Defer);
            assert!(pending.defer(text.clone()).unwrap());
        }
        assert_eq!(
            expected.classify(&invite.replace(CALL, transaction_key(request).0)),
            Match::Defer
        );
        assert!(!pending.defer(invite.clone()).unwrap());
        assert_eq!(expected.classify(&notify), Match::Subscription);
        assert_eq!(expected.classify(&reply(request, 200)), Match::Final);
        assert_eq!(pending.queued_cancel(&invite), Some(cancel));
        assert_eq!(pending.pop(), Some(unrelated));
        assert_eq!(pending.pop(), Some(invite));
        assert_eq!(pending.pop(), Some(foreign));
        assert!(pending.is_empty());
    }
}

#[test]
fn register_and_refresh_preserve_active_invites_and_isolate_tentative_path() {
    let first = register(5);
    let next = register(6);
    let invite = packet("INVITE");
    for kind in [Kind::Initial, Kind::Refresh] {
        let mut registration = Registration::new(1);
        assert_eq!(
            registration.begin(1, 1, 1, kind, 8, &first),
            Ok(Step::Send {
                path: 8,
                attempt: 1
            })
        );
        let deadline = registration.deadline_ns();
        assert_eq!(
            registration.observe(1, 1, 2, 8, &invite),
            Ok(Step::Unrelated)
        );
        assert_eq!(registration.deadline_ns(), deadline);
        assert_eq!(
            registration.observe(1, 1, 3, 8, &reply(&first, 401)),
            Ok(Step::Challenge)
        );
        assert_eq!(
            registration.observe(1, 1, 4, 8, &invite),
            Ok(Step::Unrelated)
        );
        assert_eq!(
            registration.protected(1, 1, 5, 9, &next),
            Ok(Step::Send {
                path: 9,
                attempt: 1
            })
        );
        let deadline = registration.deadline_ns();
        assert_eq!(registration.observe(1, 1, 6, 9, &invite), Ok(Step::Ignored));
        assert_eq!(
            registration.observe(1, 1, 7, 8, &invite),
            Ok(Step::Unrelated)
        );
        assert_eq!(
            registration.observe(1, 1, 8, 8, &reply(&first, 200)),
            Ok(Step::Ignored)
        );
        assert_eq!(registration.deadline_ns(), deadline);
        assert_eq!(
            registration.observe(1, 1, 9, 9, &reply(&next, 200)),
            Ok(Step::Accepted {
                path: 9,
                lifetime: 600
            })
        );
        assert!(!registration.in_progress());
    }
}

#[test]
fn compact_tcp_reassembly_preserves_sdp_and_both_top_vias() {
    let input = format!(
        "\r\n{}{}",
        packet("INVITE").replace("k: 100rel, timer", "k: 100rel,\r\n timer"),
        packet("CANCEL")
    );
    let mut records = SipRecords::new();
    let mut frames = Vec::new();
    for byte in input.as_bytes() {
        frames.extend(records.feed(std::slice::from_ref(byte)).unwrap());
    }
    assert!(records.is_empty());
    assert_eq!(frames.len(), 2);
    let (invite, cancel) = (&frames[0], &frames[1]);
    assert_eq!(invite.split_once("\r\n\r\n").unwrap().1, SDP);
    assert_eq!(header(invite, "Content-Length"), SDP.len().to_string());
    assert_eq!(header(invite, "Content-Type"), "application/sdp");
    assert_eq!(header(invite, "Supported"), "100rel, timer");
    assert_eq!(
        header(invite, "From"),
        "<sip:remote@example.invalid>;tag=peer"
    );
    assert_eq!(header(invite, "To"), "<sip:local@example.invalid>");
    assert_eq!(
        header(invite, "Contact"),
        "<sip:remote@peer.example.invalid>"
    );
    assert_eq!(header(invite, "Call-ID"), CALL);
    assert_eq!(headers(invite, "Via").collect::<Vec<_>>(), [TOP, NEXT]);
    assert!(PendingInvite::parse(invite).unwrap().matches(cancel));
}

#[test]
fn reverse_via_regrouping_requires_every_hop_and_keeps_response_ownership_exact() {
    let old = Route::datagram(8);
    let invite = packet("INVITE").replace("/TCP", "/UDP");
    let cancel = combined(&packet("CANCEL")).replace("/TCP", "/UDP");
    let mut routes = Routes::new(1, old.path);
    assert_eq!(
        routes.inbound(1, 0, old, &invite.replace(NEXT, "lower\0row")),
        Err(Error::InvalidHeader)
    );
    assert!(routes.inbound(1, 0, old, &invite).unwrap());
    assert_eq!(routes.adopt(1, 1, 9, 80), Ok(Some(80)));
    assert!(!routes
        .inbound(1, 2, old, &cancel.replace(NEXT, "other"))
        .unwrap());
    assert!(routes.inbound(1, 3, old, &cancel).unwrap());
    assert_eq!(routes.answer(1, 4, &reply(&invite, 487), None), Ok(old));
    assert_eq!(
        routes.answer(1, 5, &reply(&combined(&invite), 487), None),
        Ok(Route::datagram(9))
    );
    let mut client = Routes::new(1, old.path);
    assert_eq!(client.outbound(1, 0, &invite), Ok(old));
    client.adopt(1, 1, 9, 80).unwrap();
    assert_eq!(client.outbound(1, 2, &cancel), Ok(old));
    assert_eq!(
        client.outbound(1, 3, &cancel.replace("CANCEL", "ACK")),
        Ok(old)
    );
    assert_eq!(client.outbound(1, 80, &cancel), Ok(Route::datagram(9)));
}

#[test]
fn full_queue_retains_the_original_invite_and_orders_the_remaining_packets() {
    let invite = packet("INVITE");
    let address = invite.as_ptr();
    let mut pending = Pending::default();
    assert!(pending.defer(invite).unwrap());
    for i in 0..MAX_RECORDS - 2 {
        assert!(pending
            .defer(packet("CANCEL").replace(CALL, &format!("other-{i}@example.invalid")))
            .unwrap());
    }
    let cancel = combined(&packet("CANCEL"));
    assert!(pending.defer(cancel.clone()).unwrap());
    assert_eq!(pending.scan_budget(), 0);
    assert_eq!(pending.defer(packet("INVITE")), Ok(false));
    assert_eq!(pending.defer(packet("OPTIONS")), Err(Error::TooMany));
    let first = pending.pop().unwrap();
    assert_eq!(first.as_ptr(), address);
    assert_eq!(first, packet("INVITE"));
    assert_eq!(pending.queued_cancel(&first), Some(cancel));
    for i in 0..MAX_RECORDS - 2 {
        assert_eq!(
            pending.pop(),
            Some(packet("CANCEL").replace(CALL, &format!("other-{i}@example.invalid")))
        );
    }
    assert!(pending.is_empty());
}

#[test]
fn old_path_does_not_infer_a_branch_or_regroup_quoted_commas() {
    for top in [
        "SIP/2.0/TCP [2001:db8::7]:5060;rport",
        "SIP/2.0/TCP [2001:db8::7]:5060;branch=z9hG4bK-edge;other=\"ab,cd\"",
    ] {
        let old = Route {
            path: 8,
            stream: Some(2),
        };
        let mut routes = Routes::new(1, 8);
        let invite = combined(&packet("INVITE")).replace(TOP, top);
        let cancel = packet("CANCEL").replace(TOP, top);
        assert!(routes.inbound(1, 0, old, &invite).unwrap());
        routes.adopt(1, 1, 9, 80).unwrap();
        assert!(!routes.inbound(1, 2, old, &cancel).unwrap());
    }
}
