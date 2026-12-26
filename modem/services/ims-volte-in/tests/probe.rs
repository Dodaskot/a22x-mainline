//! RFC 5057 probe of an answered incoming call (Telekom to O2, 19.12.2026:
//! the network dropped the dialog after the caller hung up, without a BYE).
use a22x_ims_volte_in::incoming::{
    Config, End, Event, Incoming, Intent, Phase, Probe, Report, PROBE_NS,
};
use a22x_ims_volte_in::{Error, Session};
use a22x_telephony::subscription::{Binding, Slot};

const SECOND: u64 = 1_000_000_000;
const SDP: &str =
    "v=0\r\nc=IN IP6 2001:db8::8\r\nm=audio 2304 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\n";
const TIMER: &str = "Supported: timer\r\nSession-Expires: 1800;refresher=uas\r\n";
const ACKED: u64 = 3 * SECOND;
const FIRST: u32 = 400;

fn request(method: &str, seq: u32, extra: &str, body: &str) -> String {
    let tag = if method == "INVITE" { "" } else { ";tag=local" };
    let ct = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/sdp\r\n"
    };
    format!(
        "{method} sip:target@example.invalid SIP/2.0\r\n\
         Via: SIP/2.0/UDP peer.invalid;branch=z9hG4bK{seq}\r\n\
         Record-Route: <sip:pcscf.invalid;lr>\r\n\
         From: <sip:456@example.invalid>;tag=peer\r\nTo: <sip:local@example.invalid>{tag}\r\n\
         Contact: <sip:contact@example.invalid>\r\nCall-ID: example\r\nCSeq: {seq} {method}\r\n\
         {extra}{ct}Content-Length: {}\r\n\r\n{body}",
        body.len(),
    )
}

/// Answered and acknowledged at ACKED, single-call owner unless `multi`.
fn answered(multi: bool, extra: &str) -> (Incoming, Binding) {
    let owner = Binding {
        slot: Slot::Two,
        generation: 1,
    };
    let config = Config {
        owner,
        session: Session {
            me: "2001:db8::2".parse().unwrap(),
            sdp_id: 2,
            sdp_ver: 1,
        },
        tag: "local".into(),
        contact: "<sip:local@example.invalid>".into(),
        ringing_secs: 40,
        multi,
    };
    let (mut call, _) = Incoming::new(config, 0, &request("INVITE", 1, extra, SDP)).unwrap();
    call.first_cseq(FIRST).unwrap();
    call.observe(owner, 0, Event::Prepared(true)).unwrap();
    call.observe(owner, SECOND, Event::Answer).unwrap();
    let active = call
        .observe(owner, 2 * SECOND, Event::MediaStarted(true))
        .unwrap();
    let Intent::Reply(ok) = &active[0] else {
        panic!("missing 200 OK")
    };
    // This side never offers to refresh: the network or nobody does.
    assert!(ok.starts_with("SIP/2.0 200") && !ok.contains("Session-Expires"));
    // No probe before the ACK, only the 200 OK retransmission.
    assert_eq!(call.deadline_ns(), Some(2 * SECOND + SECOND / 2));
    call.observe(owner, ACKED, Event::Request(&request("ACK", 1, "", "")))
        .unwrap();
    (call, owner)
}

fn probe(call: &mut Incoming, owner: Binding, now: u64) -> Probe {
    assert_eq!(call.deadline_ns(), Some(now));
    assert!(call
        .observe(owner, now - 1, Event::Tick)
        .unwrap()
        .is_empty());
    let mut out = call.observe(owner, now, Event::Tick).unwrap();
    assert_eq!(out.len(), 1);
    let Some(Intent::Probe(p)) = out.pop() else {
        panic!("missing OPTIONS")
    };
    assert_eq!(call.deadline_ns(), Some(now + PROBE_NS));
    p
}

/// The network's answer to a rendered probe.
fn answer(probe: &Probe, code: u16) -> String {
    let text = probe.render(5060, 7, "example").unwrap();
    let (_, rest) = text.split_once("\r\n").unwrap();
    format!("SIP/2.0 {code} Reason\r\n{rest}")
}

#[test]
fn first_probe_fifteen_seconds_after_ack_with_or_without_timer() {
    for extra in [TIMER, ""] {
        let (mut call, owner) = answered(false, extra);
        let p = probe(&mut call, owner, ACKED + PROBE_NS);
        assert_eq!(p.cseq(), FIRST);
        let text = p.render(5060, 7, "verify").unwrap();
        assert!(text.starts_with("OPTIONS sip:contact@example.invalid SIP/2.0\r\n"));
        assert!(text.contains("\r\nCSeq: 400 OPTIONS\r\n"));
        assert!(text.contains("\r\nFrom: <sip:local@example.invalid>;tag=local\r\n"));
        assert!(text.contains("\r\nTo: <sip:456@example.invalid>;tag=peer\r\n"));
        assert!(text.contains("\r\nRoute: <sip:pcscf.invalid;lr>\r\n"));
        assert!(text.ends_with("Content-Length: 0\r\n\r\n"));
        assert!(!text.contains("Session-Expires") && !text.contains("Content-Type"));
    }
}

#[test]
fn a_481_to_the_current_probe_ends_the_call_like_a_bye() {
    let (mut call, owner) = answered(false, TIMER);
    let p = probe(&mut call, owner, ACKED + PROBE_NS);
    let out = call
        .observe(
            owner,
            ACKED + PROBE_NS + 1,
            Event::Request(&answer(&p, 481)),
        )
        .unwrap();
    assert!(matches!(
        out.as_slice(),
        [
            Intent::Report(Report::Ended(End::Remote)),
            Intent::MediaStop,
            Intent::Clear
        ]
    ));
    assert!(call.is_done());
    assert_eq!(call.deadline_ns(), None);
}

#[test]
fn any_other_answer_or_none_keeps_the_call_and_probes_again() {
    let (mut call, owner) = answered(false, "");
    let mut now = ACKED + PROBE_NS;
    for (seq, code) in (FIRST..).zip([200, 405, 404, 408, 500, 0]) {
        let p = probe(&mut call, owner, now);
        assert_eq!(p.cseq(), seq);
        if code != 0 {
            let provisional = answer(&p, 100);
            assert!(call
                .observe(owner, now, Event::Request(&provisional))
                .unwrap()
                .is_empty());
            assert!(call
                .observe(owner, now + 1, Event::Request(&answer(&p, code)))
                .unwrap()
                .is_empty());
        }
        assert_eq!(call.phase(), Phase::Talking);
        now += PROBE_NS;
    }
}

#[test]
fn a_481_to_an_older_probe_or_another_request_is_ignored() {
    let (mut call, owner) = answered(false, TIMER);
    let old = probe(&mut call, owner, ACKED + PROBE_NS);
    let now = ACKED + 2 * PROBE_NS;
    let current = probe(&mut call, owner, now);
    assert_eq!(current.cseq(), old.cseq() + 1);
    let gone = answer(&current, 481);
    for ignored in [
        answer(&old, 481),
        gone.replace("OPTIONS\r\n", "BYE\r\n"),
        gone.replace("Call-ID: example", "Call-ID: other"),
        gone.replace("tag=local", "tag=other"),
    ] {
        assert!(call
            .observe(owner, now, Event::Request(&ignored))
            .unwrap()
            .is_empty());
        assert_eq!(call.phase(), Phase::Talking);
    }
    let out = call.observe(owner, now, Event::Request(&gone)).unwrap();
    assert!(matches!(
        out.first(),
        Some(Intent::Report(Report::Ended(End::Remote)))
    ));
    // Only the current probe counts, and only once.
    let (mut call, owner) = answered(false, "");
    let p = probe(&mut call, owner, ACKED + PROBE_NS);
    call.observe(owner, ACKED + PROBE_NS, Event::Request(&answer(&p, 200)))
        .unwrap();
    assert!(call
        .observe(owner, ACKED + PROBE_NS, Event::Request(&answer(&p, 481)))
        .unwrap()
        .is_empty());
    assert_eq!(call.phase(), Phase::Talking);
}

#[test]
fn local_bye_after_probes_uses_a_higher_cseq() {
    let (mut call, owner) = answered(false, "");
    assert_eq!(call.next_cseq(), FIRST);
    let a = probe(&mut call, owner, ACKED + PROBE_NS);
    let b = probe(&mut call, owner, ACKED + 2 * PROBE_NS);
    assert_eq!((a.cseq(), b.cseq()), (FIRST, FIRST + 1));
    assert_eq!(call.next_cseq(), FIRST + 2);
    let out = call
        .observe(owner, ACKED + 2 * PROBE_NS + 1, Event::Hangup)
        .unwrap();
    assert!(matches!(
        out.as_slice(),
        [
            Intent::Bye(_),
            Intent::Report(Report::Ended(End::Local)),
            Intent::MediaStop,
            Intent::Clear
        ]
    ));
    assert_eq!(call.next_cseq(), FIRST + 2);
}

#[test]
fn a_remote_bye_still_ends_a_probed_call() {
    let (mut call, owner) = answered(false, TIMER);
    probe(&mut call, owner, ACKED + PROBE_NS);
    let out = call
        .observe(
            owner,
            ACKED + PROBE_NS,
            Event::Request(&request("BYE", 2, "", "")),
        )
        .unwrap();
    assert!(matches!(
        out.as_slice(),
        [Intent::Reply(ok), Intent::Report(Report::Ended(End::Remote)), ..] if ok.starts_with("SIP/2.0 200")
    ));
}

#[test]
fn handoff_owner_probes_instead_and_a_failed_handoff_probes_here() {
    let (mut call, owner) = answered(true, "");
    assert_eq!(call.phase(), Phase::Handoff);
    assert_eq!(call.deadline_ns(), None);
    let later = ACKED + SECOND;
    assert!(call
        .observe(owner, later, Event::Handoff(false))
        .unwrap()
        .is_empty());
    assert_eq!(call.phase(), Phase::Talking);
    probe(&mut call, owner, later + PROBE_NS);

    let (mut call, owner) = answered(true, "");
    call.observe(owner, later, Event::Handoff(true)).unwrap();
    assert!(call.is_done());
    assert_eq!(call.deadline_ns(), None);
}

#[test]
fn zero_interval_turns_the_probe_off() {
    let (mut call, owner) = answered(false, "");
    call.probe_interval(0);
    assert_eq!(call.deadline_ns(), None);
    assert!(call
        .observe(owner, ACKED + 10 * PROBE_NS, Event::Tick)
        .unwrap()
        .is_empty());
    assert!(matches!(call.first_cseq(1 << 31), Err(Error::InvalidArgs)));
}
