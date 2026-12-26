use a22x_ims_core::*;

#[test]
fn client_stream_only_frames_responses_and_counts_body_octets() {
    let request = packet("INVITE", "z9hG4bK-1").replace("SIP/2.0/UDP", "SIP/2.0/TCP");
    let final_reply = ok(&request).replace("Content-Length: 0\r\n\r\n", "l: 4\r\n\r\nті");
    let trying = ok(&request).replace("200 OK", "100 Trying");
    let stream = format!("\r\n{trying}{final_reply}");
    for split in 0..=stream.len() {
        let mut reader = SipRecords::responses();
        let mut seen = reader.feed(&stream.as_bytes()[..split]).unwrap();
        seen.extend(reader.feed(&stream.as_bytes()[split..]).unwrap());
        assert!(reader.is_empty());
        assert_eq!(
            seen,
            [
                trying.clone(),
                final_reply.replace("\r\nl:", "\r\nContent-Length:")
            ]
        );
    }
    assert!(SipRecords::new().feed(trying.as_bytes()).is_err());
    for bad in [
        request,
        trying.replace("100", "6000"),
        trying.replace("100", "700"),
        trying.replace("100", "20A"),
        trying.replace("Trying", "Bad\0"),
        trying.replace("Content-Length: 0", "l: 0\r\nContent-Length: 0"),
        trying.replace("Content-Length: 0\r\n", ""),
    ] {
        let mut reader = SipRecords::responses();
        assert!(reader.feed(bad.as_bytes()).is_err());
        assert!(reader.feed(trying.as_bytes()).is_err());
    }
}

fn packet(method: &str, branch: &str) -> String {
    format!("{method} sip:b@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP host;branch={branch}\r\nFrom: a\r\nTo: b\r\nCall-ID: synthetic\r\nCSeq: 7 {method}\r\nContent-Length: 0\r\n\r\n")
}
fn ok(request: &str) -> String {
    format!(
        "SIP/2.0 200 OK\r\n{}",
        request.split_once("\r\n").unwrap().1
    )
}

#[test]
fn connected_stream_all_splits_and_body_octets() {
    let a = packet("INVITE", "a")
        .replace("Content-Length: 0", "l: 6")
        .replace("Via:", "v:")
        + "\r\n\r\nä";
    let b = packet("CANCEL", "a");
    let input = format!("\r\n{a}\r\n\r\n{b}");
    let expected = vec![
        a.replace("l: 6", "Content-Length: 6").replace("v:", "Via:"),
        b,
    ];
    for cut in 0..=input.len() {
        let mut r = SipRecords::new();
        let mut records = r.feed(&input.as_bytes()[..cut]).unwrap();
        records.extend(r.feed(&input.as_bytes()[cut..]).unwrap());
        assert_eq!(records, expected);
        assert!(r.is_empty());
    }
    let mut r = SipRecords::new();
    let mut records = Vec::new();
    for byte in input.as_bytes() {
        records.extend(r.feed(&[*byte]).unwrap());
    }
    assert_eq!(records, expected);
}

#[test]
fn stream_framing_limits_and_unrecoverable_errors() {
    let m = packet("OPTIONS", "one");
    let mut r = SipRecords::new();
    assert_eq!(r.feed(m.repeat(32).as_bytes()).unwrap().len(), 32);
    assert_eq!(r.feed(m.repeat(33).as_bytes()), Err(Error::TooMany));
    assert_eq!(r.feed(m.as_bytes()), Err(Error::InvalidContext));
    for bad in [
        m.replace("Content-Length: 0", "l: 0\r\nContent-Length: 0"),
        m.replace("Content-Length: 0", "l: 65536"),
        m.replace("Content-Length: 0", "l: 000000000"),
        m.replace("Content-Length: 0", "l: -1"),
        m.replace("Content-Length: 0", "Other: 0"),
        m.replace("From: a", "From: "),
        m.replace("From: a", "From: a\0b"),
        m.replace("OPTIONS sip:b", "options sip:b"),
        ok(&m),
    ] {
        assert!(SipRecords::new().feed(bad.as_bytes()).is_err());
    }
    assert_eq!(
        SipRecords::new().feed(&vec![b'x'; MAX_HEADER + 4]),
        Err(Error::TooLarge)
    );
    let full = m.replace("Content-Length: 0", "l: 65535") + &"x".repeat(MAX_BODY);
    assert_eq!(SipRecords::new().feed(full.as_bytes()).unwrap().len(), 1);
}

#[test]
fn client_transactions_keep_their_path_until_old_lease_or_32_seconds() {
    let mut routes = Routes::new(1, 10);
    let a = packet("INVITE", "a");
    assert_eq!(routes.outbound(1, 0, &a), Ok(Route::datagram(10)));
    assert_eq!(routes.adopt(1, 1, 20, u64::MAX), Ok(Some(32_000_000_001)));
    for method in ["CANCEL", "ACK"] {
        assert_eq!(
            routes.outbound(1, 2, &packet(method, "a")),
            Ok(Route::datagram(10))
        );
    }
    assert_eq!(
        routes.outbound(1, 3, &packet("ACK", "fresh")),
        Ok(Route::datagram(20))
    );
    assert!(routes.inbound(1, 4, Route::datagram(10), &ok(&a)).unwrap());
    assert!(!routes
        .inbound(1, 5, Route::datagram(10), &ok(&packet("INVITE", "b")))
        .unwrap());
    assert_eq!(
        routes.outbound(1, 32_000_000_001, &a),
        Ok(Route::datagram(20))
    );
    assert_eq!(routes.deadline_ns(), None);
    assert_eq!(routes.outbound(2, 32_000_000_001, &a), Err(Error::Stale));
}

#[test]
fn old_path_allows_its_own_invite_cancel_only() {
    let mut routes = Routes::new(1, 10);
    let a = packet("INVITE", "a");
    let old = Route::datagram(10);
    assert_eq!(routes.inbound(1, 0, old, &a), Ok(true));
    assert_eq!(routes.adopt(1, 1, 20, 20), Ok(Some(20)));
    assert_eq!(routes.inbound(1, 2, old, &packet("CANCEL", "a")), Ok(true));
    assert_eq!(routes.inbound(1, 2, old, &packet("CANCEL", "b")), Ok(false));
    assert_eq!(routes.inbound(1, 2, old, &packet("BYE", "a")), Ok(false));
    assert_eq!(routes.inbound(1, 2, old, &packet("INVITE", "c")), Ok(false));
    assert_eq!(routes.answer(1, 3, &ok(&a), None), Ok(old));
    assert_eq!(
        routes.inbound(1, 20, old, &packet("CANCEL", "a")),
        Ok(false)
    );
    assert_eq!(routes.answer(1, 20, &ok(&a), None), Ok(Route::datagram(20)));
    assert_eq!(
        routes.inbound(1, 21, Route::datagram(20), &ok(&packet("REGISTER", "a"))),
        Ok(false)
    );
}

#[test]
fn original_stream_lookup_is_bound_to_the_server_transaction() {
    let mut routes = Routes::new(1, 10);
    let text = packet("INVITE", "stream").replace("/UDP", "/TCP");
    let reply = ok(&text);
    let stream = Route {
        path: 10,
        stream: Some(31),
    };
    assert_eq!(routes.stream_for(1, &reply), Ok(None));
    assert_eq!(routes.stream_for(2, &reply), Err(Error::Stale));
    assert_eq!(routes.stream_for(1, &text), Err(Error::InvalidRequest));
    assert_eq!(routes.inbound(1, 0, stream, &text), Ok(true));
    assert_eq!(routes.stream_for(1, &reply), Ok(Some(stream)));
    assert_eq!(
        routes.stream_for(1, &reply.replace("stream", "other")),
        Ok(None)
    );
    assert_eq!(routes.adopt(1, 1, 11, 100), Ok(Some(100)));
    assert_eq!(routes.stream_for(1, &reply), Ok(Some(stream)));
    assert_eq!(routes.answer(1, 2, &reply, None), Err(Error::InvalidPath));
    routes.expire(1, 100).unwrap();
    assert_eq!(routes.stream_for(1, &reply), Ok(None));
    let datagram = packet("INVITE", "datagram");
    assert_eq!(
        routes.inbound(1, 100, Route::datagram(11), &datagram),
        Ok(true)
    );
    assert_eq!(routes.stream_for(1, &ok(&datagram)), Ok(None));
}

#[test]
fn expired_stream_never_falls_back_to_datagram() {
    let mut routes = Routes::new(1, 10);
    let a = packet("INVITE", "a").replace("/UDP", "/TCP");
    let initial = Route {
        path: 10,
        stream: Some(1),
    };
    let reopened = Route {
        path: 10,
        stream: Some(2),
    };
    assert!(routes.inbound(1, 0, initial, &a).unwrap());
    assert_eq!(routes.answer(1, 1, &ok(&a), Some(initial)), Ok(initial));
    for live in [None, Some(reopened)] {
        assert_eq!(routes.answer(1, 2, &ok(&a), live), Err(Error::InvalidPath));
    }
    routes.adopt(1, 2, 20, 3).unwrap();
    assert_eq!(
        routes.answer(1, 3, &ok(&a), Some(initial)),
        Err(Error::InvalidPath)
    );
}

#[test]
fn full_pending_queue_preserves_order_and_withdraws_only_matched_cancel() {
    let mut p = Pending::default();
    let invite = packet("INVITE", "a");
    let cancel = packet("CANCEL", "a");
    let other = packet("CANCEL", "b");
    assert!(p.defer(other.clone()).unwrap());
    assert!(!p.defer(other.clone()).unwrap());
    p.defer(cancel.clone()).unwrap();
    for i in 0..30 {
        p.defer(i.to_string()).unwrap();
    }
    assert_eq!(p.scan_budget(), 0);
    assert_eq!(p.defer("overflow".into()), Err(Error::TooMany));
    assert_eq!(p.queued_cancel(&invite), Some(cancel));
    assert_eq!(p.pop(), Some(other));
    assert_eq!(p.scan_budget(), 2);
    for i in 0..30 {
        assert_eq!(p.pop(), Some(i.to_string()));
    }
    assert!(p.is_empty());
}

#[test]
fn public_profile_validation_and_access_observation_quarantine() {
    let profile = voice_policy("00101", Some([5100, 5200, 35, 40, 120]));
    assert_eq!(profile.next_client(5100), Ok(5110));
    assert_eq!(profile.next_client(5110), Ok(5100));
    assert_eq!(
        registration_domain("00101").unwrap(),
        "ims.mnc001.mcc001.3gppnetwork.org"
    );
    assert_eq!(
        voice_policy("00101", Some([5050, 5100, 35, 40, 120])),
        VoicePolicy::default()
    );
    let mut observation = AccessObservation::default();
    let mut packet = vec![0; 37];
    packet[..8].copy_from_slice(b"\x0100101#\x21");
    packet[8] = 4;
    packet[12] = 8;
    observation.begin(true, 30, 0).unwrap();
    assert!(observation.observe(true, 30, 2, &packet).is_none());
    assert_eq!(observation.begin(true, 30, 250_000_000), Err(Error::Busy));
    assert!(observation
        .observe(true, 31, 250_000_001, &packet)
        .is_none());
    observation.begin(true, 31, 260_000_000).unwrap();
    assert!(observation
        .observe(true, 32, 260_000_001, &packet)
        .is_some());
    assert!(observation.deadline_ns().is_none());
}

/// A proxy may send its requests on the connection the UE opened.
#[test]
fn a_client_stream_can_carry_both_directions() {
    let request = packet("INVITE", "z9hG4bK-9").replace("SIP/2.0/UDP", "SIP/2.0/TCP");
    let reply = ok(&packet("BYE", "z9hG4bK-1").replace("SIP/2.0/UDP", "SIP/2.0/TCP"));
    let stream = format!("{reply}\r\n{request}{reply}");
    for split in 0..=stream.len() {
        let mut reader = SipRecords::both();
        let mut seen = reader.feed(&stream.as_bytes()[..split]).unwrap();
        seen.extend(reader.feed(&stream.as_bytes()[split..]).unwrap());
        assert_eq!(seen, [reply.clone(), request.clone(), reply.clone()]);
    }
    for bad in [
        request.replace("INVITE sip:b", "INVITE  sip:b"),
        request.replacen(" SIP/2.0\r\n", " SIP/3.0\r\n", 1),
        reply.replace("200", "700"),
        request.replace("Content-Length: 0\r\n", ""),
    ] {
        assert!(SipRecords::both().feed(bad.as_bytes()).is_err(), "{bad}");
    }
}

#[test]
fn a_request_on_our_own_connection_can_be_answered_there() {
    let mut routes = Routes::new(1, 10);
    let request = packet("INVITE", "own").replace("/UDP", "/TCP");
    let other = packet("INVITE", "other").replace("/UDP", "/TCP");
    let path = Route::datagram(10);
    assert_eq!(
        routes.answer(1, 0, &ok(&request), None),
        Err(Error::InvalidPath)
    );
    assert!(routes.inbound(1, 1, path, &request).unwrap());
    assert_eq!(routes.answer(1, 2, &ok(&request), None), Ok(path));
    assert_eq!(
        routes.answer(1, 2, &ok(&other), None),
        Err(Error::InvalidPath)
    );
}
