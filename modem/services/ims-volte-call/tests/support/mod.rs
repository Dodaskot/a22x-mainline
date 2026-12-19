#![allow(dead_code)]

use a22x_ims_volte_call::*;
use std::net::Ipv6Addr;
use std::sync::Arc;

pub const START: u64 = 700_000_000;
pub const SECOND: u64 = 1_000_000_000;
pub const NUMBER: &str = "+12025550123";
pub const CALL_ID: &str = "ab@a22x";
pub const LOCAL_TAG: &str = "cd";
pub const REMOTE_TAG: &str = "ef";
pub const BRANCH: &str = "z9hG4bK123";
pub const SDP: &str = "v=0\r\nc=IN IP6 2001:db8::8\r\nm=audio 4568 RTP/AVP 96\r\na=rtpmap:96 AMR/8000/1\r\na=sendrecv\r\n";
pub const PERSIST: Mode = Mode::Persistent {
    ringback_secs: 120,
    multi: false,
};

pub fn session() -> Session {
    Session {
        me: "2001:db8::1".parse().unwrap(),
        port: 4321,
        pcscf: "2001:db8::2".parse().unwrap(),
        proxy_port: 5060,
        routes: vec!["<sip:initial.invalid;lr>".into()],
        identity: "sip:caller@example.invalid".into(),
        contact: "<sip:caller@[2001:db8::1]>".into(),
        server: "synthetic".into(),
        pani: Some("example".into()),
        rtp_port: 1234,
        sdp_id: 7,
        call_id: 0xab,
        from_tag: 0xcd,
        fresh_branch: || 0x123,
    }
}

pub fn endpoint() -> Endpoint {
    (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 8), 4568)
}

pub fn response(status: u16) -> Response<'static> {
    Response {
        call_id: CALL_ID,
        via_branch: BRANCH,
        from_tag: LOCAL_TAG,
        to_tag: (status != 100).then_some(REMOTE_TAG),
        cseq: 1,
        method: "INVITE",
        status,
        contact_uri: Some("sip:peer@example.invalid"),
        record_routes: &["<sip:a.invalid;lr>", "<sip:b.invalid;lr>"],
        ..Response::default()
    }
}

pub fn answered() -> Response<'static> {
    Response {
        body: SDP,
        remote: Some(endpoint()),
        session_expires: Some("90;refresher=uac"),
        raw: "SIP/2.0 200 OK\r\n...",
        ..response(200)
    }
}

pub fn request(method: &'static str) -> Request<'static> {
    Request {
        call_id: CALL_ID,
        vias: &[
            "SIP/2.0/UDP peer.invalid;branch=z9hG4bKfoo",
            "SIP/2.0/UDP hop.invalid",
        ],
        from: "<sip:peer@example.invalid>;tag=ef",
        to: "<sip:caller@example.invalid>;tag=cd",
        from_tag: REMOTE_TAG,
        to_tag: LOCAL_TAG,
        cseq: match method {
            "BYE" => "2 BYE",
            "UPDATE" => "3 UPDATE",
            "INVITE" => "4 INVITE",
            "OPTIONS" => "5 OPTIONS",
            "ACK" => "6 ACK",
            _ => panic!("unsupported synthetic verb"),
        },
        method,
        ..Request::default()
    }
}

pub fn sent(out: &[Intent]) -> Vec<&str> {
    out.iter()
        .filter_map(|item| match item {
            Intent::Send(p) => Some(p.as_ref()),
            _ => None,
        })
        .collect()
}

pub fn sent_arc(out: &[Intent]) -> &Arc<str> {
    out.iter()
        .find_map(|item| match item {
            Intent::Send(p) => Some(p),
            _ => None,
        })
        .unwrap()
}

pub fn reports(out: &[Intent]) -> Vec<Report> {
    out.iter()
        .filter_map(|item| match item {
            Intent::Report(report) => Some(*report),
            _ => None,
        })
        .collect()
}

pub fn inviting(mode: Mode) -> (Outgoing, Arc<str>) {
    let (mut call, _) = Outgoing::new(mode, 0, true, Some(NUMBER));
    call.observe(0, Event::Ready(session())).unwrap();
    let setup = call.observe(START, Event::Tick).unwrap();
    assert!(matches!(
        &setup[..],
        [Intent::CallList(CallState::Dialing), Intent::Prepare]
    ));
    let invite = call.observe(START, Event::Prepared(true)).unwrap();
    assert_eq!(call.phase(), Phase::Inviting);
    (call, sent_arc(&invite).clone())
}

pub fn active(mode: Mode) -> Outgoing {
    let (mut call, _) = inviting(mode);
    let ok = call.observe(START, Event::Response(answered())).unwrap();
    assert!(matches!(
        &ok[..],
        [Intent::Send(_), Intent::StartMedia { .. }]
    ));
    assert_eq!(call.phase(), Phase::StartingMedia);
    let active = call.observe(START, Event::MediaStarted(true)).unwrap();
    assert_eq!(reports(&active), [Report::Active]);
    call
}
