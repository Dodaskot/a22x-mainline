use a22x_ims_volte_in::incoming::{Config, End, Event, Incoming, Intent, Phase, Report};
use a22x_ims_volte_in::{Error, Session};
use a22x_telephony::subscription::{Binding, Slot};

const SECOND: u64 = 1_000_000_000;
const SDP: &str =
    "v=0\r\nc=IN IP6 2001:db8::8\r\nm=audio 2304 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\n";

fn config(slot: Slot, multi: bool) -> Config {
    Config {
        owner: Binding {
            slot,
            generation: 1,
        },
        session: Session {
            me: format!("2001:db8::{}", slot.number()).parse().unwrap(),
            sdp_id: u64::from(slot.number()),
            sdp_ver: 1,
        },
        tag: "local".into(),
        contact: "<sip:local@example.invalid>".into(),
        ringing_secs: 40,
        multi,
    }
}

fn request(method: &str, seq: u32, extra: &str, body: &str) -> String {
    let tag = if matches!(method, "INVITE" | "CANCEL") {
        ""
    } else {
        ";tag=local"
    };
    let ct = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/sdp\r\n"
    };
    format!(
        "{method} sip:target@example.invalid SIP/2.0\r\n\
         Via: SIP/2.0/UDP peer.invalid;branch=z9hG4bK{seq}\r\n\
         From: <sip:456@example.invalid>;tag=peer\r\nTo: <sip:local@example.invalid>{tag}\r\n\
         Contact: <sip:contact@example.invalid>\r\nCall-ID: example\r\nCSeq: {seq} {method}\r\n\
         {extra}{ct}Content-Length: {}\r\n\r\n{body}",
        body.len(),
    )
}

fn call(slot: Slot, multi: bool, extra: &str) -> (Incoming, Binding) {
    let config = config(slot, multi);
    let owner = config.owner;
    let (state, intents) = Incoming::new(config, 0, &request("INVITE", 1, extra, SDP)).unwrap();
    assert!(
        matches!(intents.as_slice(), [Intent::Reply(r), Intent::Prepare] if r.starts_with("SIP/2.0 100"))
    );
    (state, owner)
}

fn talking(multi: bool, extra: &str) -> (Incoming, Binding) {
    let (mut state, owner) = call(Slot::Two, multi, extra);
    state.observe(owner, 0, Event::Prepared(true)).unwrap();
    let start = state.observe(owner, 0, Event::Answer).unwrap();
    assert!(matches!(start.as_slice(), [Intent::MediaStart(_)]));
    let active = state.observe(owner, 0, Event::MediaStarted(true)).unwrap();
    assert!(
        matches!(active.as_slice(), [Intent::Reply(r), Intent::CallList{ state: 1, .. }, Intent::Report(Report::Active)] if r.starts_with("SIP/2.0 200"))
    );
    (state, owner)
}

#[test]
fn prepared_audio_with_a_ready_peer_waits_only_for_the_matching_prack() {
    let qos = format!("{SDP}a=curr:qos local sendrecv\r\na=curr:qos remote none\r\na=des:qos mandatory local sendrecv\r\na=des:qos mandatory remote sendrecv\r\n");
    for slot in [Slot::One, Slot::Two] {
        for multi in [false, true] {
            let cfg = config(slot, multi);
            let b = cfg.owner;
            let invite = request("INVITE", 1, "Supported: 100rel, precondition\r\n", &qos)
                .replace("SIP/2.0/UDP", "SIP/2.0/TCP");
            let (mut c, initial) = Incoming::new(cfg, 0, &invite).unwrap();
            assert!(
                matches!(&initial[..], [Intent::Reply(r), Intent::Prepare] if r.starts_with("SIP/2.0 100"))
            );
            let progress = c.observe(b, 1, Event::Prepared(true)).unwrap();
            assert!(matches!(&progress[..], [Intent::Reply(r)]
                if r.starts_with("SIP/2.0 183") && r.contains("a=curr:qos local sendrecv\r\n")
                && r.contains("a=curr:qos remote sendrecv\r\n") && !r.contains("a=conf:qos")));
            assert_eq!(c.phase(), Phase::Early);
            let bad = request("PRACK", 2, "RAck: 2 1 INVITE\r\n", "");
            assert!(
                matches!(&c.observe(b, 2, Event::Request(&bad)).unwrap()[..],
                [Intent::Reply(r)] if r.starts_with("SIP/2.0 481"))
            );
            assert_eq!(c.phase(), Phase::Early);
            let prack = request("PRACK", 3, "RAck: 1 1 INVITE\r\n", "");
            let out = c.observe(b, 3, Event::Request(&prack)).unwrap();
            assert!(
                matches!(&out[..], [Intent::Reply(ok), Intent::Reply(ring), Intent::CallList{ state: 5, .. }, Intent::Report(Report::Incoming(_))]
                if ok.starts_with("SIP/2.0 200") && ring.starts_with("SIP/2.0 180"))
            );
            assert_eq!(c.phase(), Phase::Ringing);
            assert!(
                matches!(&c.observe(b, 4, Event::Request(&prack)).unwrap()[..],
                [Intent::Reply(r)] if r.starts_with("SIP/2.0 200"))
            );
            assert!(matches!(
                &c.observe(b, 5, Event::Answer).unwrap()[..],
                [Intent::MediaStart(_)]
            ));
        }
    }
}

#[test]
fn no_ring_on_unprepared_or_ambiguous_audio_even_with_prack() {
    for attrs in [
        "a=curr:qos local none",
        "a=curr:qos remote sendrecv",
        "a=curr:qos local sendrecv-extra",
        "a=curr:qos local sendrecv\r\na=curr:qos local none",
        "a=curr:qos local sendrecv\r\na=inactive",
        "m=video 2306 RTP/AVP 97\r\na=curr:qos local sendrecv",
    ] {
        let body = format!("{SDP}a=des:qos mandatory local sendrecv\r\n{attrs}\r\n");
        let cfg = config(Slot::Two, false);
        let b = cfg.owner;
        let invite = request("INVITE", 1, "Require: precondition, 100rel\r\n", &body);
        let (mut c, _) = Incoming::new(cfg, 0, &invite).unwrap();
        let progress = c.observe(b, 1, Event::Prepared(true)).unwrap();
        assert!(
            matches!(&progress[..], [Intent::Reply(r)] if r.contains("a=conf:qos remote sendrecv"))
        );
        let prack = request("PRACK", 2, "RAck: 1 1 INVITE\r\n", "");
        assert!(matches!(
            &c.observe(b, 2, Event::Request(&prack)).unwrap()[..],
            [Intent::Reply(_)]
        ));
        assert_eq!(c.phase(), Phase::Early);
    }
    let cfg = config(Slot::One, false);
    let b = cfg.owner;
    let body = format!("{SDP}a=des:qos mandatory local sendrecv\r\na=curr:qos local sendrecv\r\n");
    let invite = request("INVITE", 1, "Require: precondition, 100rel\r\n", &body);
    let (mut c, _) = Incoming::new(cfg, 0, &invite).unwrap();
    let out = c.observe(b, 1, Event::Prepared(false)).unwrap();
    assert!(matches!(out.first(), Some(Intent::Reply(r)) if r.starts_with("SIP/2.0 480")));
    assert_eq!(c.phase(), Phase::Done);
}

#[test]
fn separate_bindings_monotonic_time_and_no_replay() {
    let (mut a, one) = call(Slot::One, false, "");
    let (mut b, two) = call(Slot::Two, false, "");
    let other_card = Binding {
        generation: 2,
        ..one
    };
    for wrong in [other_card, two] {
        assert!(matches!(
            a.observe(wrong, 5, Event::Prepared(true)),
            Err(Error::Stale)
        ));
    }
    let ring = a.observe(one, 2, Event::Prepared(true)).unwrap();
    assert!(
        matches!(ring.as_slice(), [Intent::Reply(r), Intent::CallList{state: 5, ..}, Intent::Report(Report::Incoming(n))] if r.starts_with("SIP/2.0 180") && n == "456")
    );
    assert_eq!(a.deadline_ns(), Some(40 * SECOND + 3));
    assert_eq!(b.phase(), Phase::Preparing);
    assert!(matches!(a.observe(one, 1, Event::Busy), Err(Error::Stale)));
    assert!(matches!(
        a.observe(one, 3, Event::Prepared(true)),
        Err(Error::WrongState)
    ));
    a.observe(one, 4, Event::Answer).unwrap();
    assert!(a.observe(one, 4, Event::Answer).unwrap().is_empty());
    let mut cancelled = a
        .observe(one, 5, Event::Request(&request("CANCEL", 1, "", "")))
        .unwrap();
    assert!(
        matches!(cancelled.as_slice(), [Intent::Reply(ok), Intent::Reply(end), Intent::Report(Report::Ended(End::Remote)), Intent::MediaStop, Intent::Clear] if ok.starts_with("SIP/2.0 200") && end.starts_with("SIP/2.0 487"))
    );
    // The local owner has already requested media. Losing LTE while the
    // CANCEL reply is pending must retain that exact teardown once.
    cancelled.retain(Intent::is_local_release);
    assert!(matches!(
        cancelled.as_slice(),
        [Intent::MediaStop, Intent::Clear]
    ));
    assert!(matches!(
        a.observe(one, 6, Event::MediaStarted(true)),
        Err(Error::WrongState)
    ));
    assert_eq!(a.deadline_ns(), None);
    let refused = b.observe(two, 1, Event::Prepared(false)).unwrap();
    assert!(
        matches!(refused.as_slice(), [Intent::Reply(r), Intent::Report(Report::Ended(End::MediaUnavailable)), Intent::Reset, Intent::Clear] if r.starts_with("SIP/2.0 480"))
    );
}

#[test]
fn wrong_cseq_branch_tag_and_cross_dialog_requests_cannot_finish_call() {
    let (mut state, owner) = call(Slot::One, false, "");
    let cancel = request("CANCEL", 1, "", "");
    for mismatch in [
        cancel.replace("z9hG4bK1", "z9hG4bK2"),
        cancel.replace("1 CANCEL", "2 CANCEL"),
        request("BYE", 2, "", "").replace("tag=peer", "tag=wrong"),
        request("UPDATE", 2, "", SDP).replace("tag=local", "tag=wrong"),
    ] {
        let reply = state.observe(owner, 0, Event::Request(&mismatch)).unwrap();
        assert!(
            matches!(reply.as_slice(), [Intent::Reply(text)] if text.starts_with("SIP/2.0 481"))
        );
    }
    assert_eq!(state.phase(), Phase::Preparing);
    assert_eq!(state.session().sdp_ver, 2);
    let other = request("OPTIONS", 2, "", "").replace("Call-ID: example", "Call-ID: other");
    let intents = state.observe(owner, 0, Event::Request(&other)).unwrap();
    assert!(matches!(intents.as_slice(), [Intent::Idle(r)] if r == &other));
}

#[test]
fn handoff_waits_for_matching_ack_and_prack_and_transfers_once() {
    let (mut state, owner) = talking(
        true,
        "Supported: 100rel\r\nP-Called-Party-ID: \"Local Name\" <sip:called@example.invalid>\r\n",
    );
    let ack = request("ACK", 1, "", "");
    let bad_tag = ack.replace("tag=local", "tag=wrong");
    let bad_seq = request("ACK", 2, "", "");
    for wrong in [bad_tag, bad_seq] {
        assert!(state
            .observe(owner, 0, Event::Request(&wrong))
            .unwrap()
            .is_empty());
    }
    let both = state.observe(owner, SECOND / 2, Event::Tick).unwrap();
    assert!(
        matches!(both.as_slice(), [Intent::Reply(a), Intent::Reply(b)] if a.starts_with("SIP/2.0 180") && b.starts_with("SIP/2.0 200"))
    );
    assert!(state
        .observe(owner, SECOND, Event::Request(&ack))
        .unwrap()
        .is_empty());
    let prack = request("PRACK", 3, "RAck: 1 1 INVITE\r\n", "");
    let transfer = state
        .observe(owner, SECOND, Event::Request(&prack))
        .unwrap();
    let [Intent::Reply(ok), Intent::Handoff(data)] = transfer.as_slice() else {
        panic!("missing transfer")
    };
    assert_eq!(data.number, "456");
    assert_eq!(data.local_identity, "sip:called@example.invalid");
    assert_eq!(data.early_replies, vec![(prack, ok.to_string())]);
    assert!(data.primary_final.ends_with(&data.local_sdp));
    assert_eq!(data.peer_body, SDP);
    assert!(matches!(
        state.observe(owner, SECOND, Event::Hangup),
        Err(Error::InProgress)
    ));
    assert!(state
        .observe(owner, SECOND, Event::Handoff(true))
        .unwrap()
        .is_empty());
    assert!(state.is_done());
    assert!(matches!(
        state.observe(owner, SECOND, Event::Handoff(true)),
        Err(Error::WrongState)
    ));
}

#[test]
fn failed_handoff_retains_owner_and_latest_eight_transactions() {
    let (mut state, owner) = call(Slot::One, true, "");
    state.observe(owner, 0, Event::Prepared(true)).unwrap();
    for seq in 2..12 {
        let msg = request("UPDATE", seq, "", "");
        state.observe(owner, 0, Event::Request(&msg)).unwrap();
    }
    state.observe(owner, 0, Event::Answer).unwrap();
    state.observe(owner, 0, Event::MediaStarted(true)).unwrap();
    let ack = request("ACK", 1, "", "");
    let transfer = state.observe(owner, 0, Event::Request(&ack)).unwrap();
    let [Intent::Handoff(data)] = transfer.as_slice() else {
        panic!("missing transfer")
    };
    assert_eq!(data.early_replies.len(), 8);
    assert_eq!(data.early_replies[0].0, request("UPDATE", 4, "", ""));
    state.observe(owner, 0, Event::Handoff(false)).unwrap();
    assert_eq!(state.phase(), Phase::Talking);
    assert!(state
        .observe(owner, 0, Event::Request(&ack))
        .unwrap()
        .is_empty());
    let ended = state.observe(owner, 0, Event::Quit).unwrap();
    assert!(matches!(
        ended.as_slice(),
        [
            Intent::Bye(_),
            Intent::Report(Report::Ended(End::Local)),
            Intent::MediaStop,
            Intent::Clear,
            Intent::Quit
        ]
    ));
}

#[test]
fn update_replay_never_starts_media_twice() {
    let (mut state, owner) = talking(false, "");
    let update = request("UPDATE", 2, "", &SDP.replace("2304", "2306"));
    let first = state.observe(owner, 0, Event::Request(&update)).unwrap();
    let [Intent::Reply(answer), Intent::MediaStart(plan)] = first.as_slice() else {
        panic!("missing update")
    };
    assert_eq!(plan.remote.1, 2306);
    assert!(answer.ends_with(plan.local_sdp.as_ref()));
    let repeated = state.observe(owner, 0, Event::Request(&update)).unwrap();
    assert!(matches!(repeated.as_slice(), [Intent::Reply(cached)] if cached == answer));
    assert_eq!(state.session().sdp_ver, 3);
    let stopped = state.observe(owner, 1, Event::MediaStarted(false)).unwrap();
    assert!(matches!(
        stopped.as_slice(),
        [
            Intent::Bye(_),
            Intent::Report(Report::Ended(End::MediaUnavailable)),
            Intent::MediaStop,
            Intent::Clear
        ]
    ));
}

#[test]
fn registration_loss_before_or_after_ack() {
    for ack_first in [false, true] {
        let (mut state, owner) = talking(false, "");
        if ack_first {
            state
                .observe(owner, 1, Event::Request(&request("ACK", 1, "", "")))
                .unwrap();
        }
        let mut end = state.observe(owner, 2, Event::Rejected).unwrap();
        if !ack_first {
            assert!(end.is_empty());
            end = state.observe(owner, 32 * SECOND, Event::Tick).unwrap();
        }
        assert!(matches!(
            end.as_slice(),
            [
                Intent::Bye(_),
                Intent::Report(Report::Ended(End::RegistrationRejected)),
                Intent::MediaStop,
                Intent::Clear
            ]
        ));
        assert_eq!(state.deadline_ns(), None);
    }
    let (mut state, owner) = talking(false, "");
    let end = state.observe(owner, 0, Event::SessionLost).unwrap();
    assert!(matches!(
        end.as_slice(),
        [
            Intent::Report(Report::Ended(End::SessionLost)),
            Intent::MediaStop,
            Intent::Clear
        ]
    ));
}

#[test]
fn restricted_display_and_ambiguous_identity() {
    for extra in [
        "Privacy: ID\r\n",
        "P-Asserted-Identity: \"<sip:123@example.invalid>\" <sip:alice@example.invalid>\r\n",
    ] {
        let extra = format!("{extra}P-Called-Party-ID: a\r\nP-Called-Party-ID: b\r\n");
        let (mut state, owner) = call(Slot::One, false, &extra);
        assert!(state.local_identity().is_empty());
        let ring = state.observe(owner, 0, Event::Prepared(true)).unwrap();
        assert!(
            matches!(ring.as_slice(), [_, Intent::CallList {number, ..}, Intent::Report(Report::Incoming(visible))] if number.is_empty() && visible.is_empty())
        );
    }
}

#[test]
fn malformed_messages_do_not_change_negotiation() {
    let invite = request("INVITE", 1, "", SDP);
    for broken in [
        invite.replace("Call-ID: example", "Call-ID: example\r\ni: collision"),
        invite.replace("Content-Length: ", "Content-Length: 1"),
        invite.replace("CSeq: 1 INVITE", "CSeq: 1 UPDATE"),
        invite.replace("tag=peer", "tag=peer;tag=other"),
    ] {
        assert!(matches!(
            Incoming::new(config(Slot::Two, false), 0, &broken),
            Err(Error::Protocol)
        ));
    }
    let mut invalid = config(Slot::Two, false);
    invalid.contact.push_str("\r\nFoo: x");
    assert!(matches!(
        Incoming::new(invalid, 0, &invite),
        Err(Error::InvalidArgs)
    ));
    let (mut state, owner) = talking(false, "");
    let ended = state.observe(owner, 0, Event::Hangup).unwrap();
    let Intent::Bye(bye) = &ended[0] else {
        panic!("missing BYE")
    };
    assert!(bye.render(5060, 7, 101, "bad\r\nTest: x").is_err());
    let message = bye.render(5060, 7, 101, "example").unwrap();
    assert!(message.starts_with("BYE sip:contact@example.invalid SIP/2.0\r\n"));
}

/// Only the INVITE of this call decides. The modem's call list and a call
/// from the same number without the header stay as they were.
#[test]
fn a_forwarded_invite_is_marked_in_the_report_only() {
    for (extra, forwarded) in [
        ("", false),
        (
            "History-Info: <sip:local@example.invalid>;index=1\r\n",
            false,
        ),
        (
            "History-Info: <sip:first@example.invalid>;index=1,\
             <sip:local@example.invalid;cause=302>;index=1.1\r\n",
            true,
        ),
        (
            "history-info: <sip:first@example.invalid>;index=1\r\n\
             History-Info: <sip:local@example.invalid;cause=486>;index=1.1\r\n",
            true,
        ),
        (
            "History-Info: <sip:local@example.invalid?Reason=SIP%3Bcause%3D408>;index=1.1\r\n",
            true,
        ),
        // Answered elsewhere or a plain redirect of the network is no
        // forwarding by a subscriber.
        (
            "History-Info: <sip:local@example.invalid;cause=200>;index=1.1\r\n",
            false,
        ),
        (
            "History-Info: <sip:local@example.invalid;cause=3021>;index=1.1\r\n",
            false,
        ),
        (
            "Diversion: <sip:first@example.invalid>;reason=unconditional\r\n",
            true,
        ),
        ("Diversion:\r\n", false),
    ] {
        for slot in Slot::ALL {
            let (mut state, owner) = call(slot, false, extra);
            let ring = state.observe(owner, 0, Event::Prepared(true)).unwrap();
            let [Intent::Reply(_), Intent::CallList { number, .. }, Intent::Report(report)] =
                ring.as_slice()
            else {
                panic!("one ring");
            };
            assert_eq!(number, "456");
            let line = if forwarded {
                "incoming 456;forwarded"
            } else {
                "incoming 456"
            };
            assert_eq!(report.to_string(), line, "{extra}");
        }
    }
}

/// Only a parameter of the Contact itself names the server of a conference.
#[test]
fn a_conference_server_is_marked_and_an_ordinary_contact_is_not() {
    for (contact, conference) in [
        ("<sip:room@example.invalid>;isfocus", true),
        (
            "<sip:room@example.invalid;gr>;+g.3gpp.icsi-ref=\"x;y\";IsFocus",
            true,
        ),
        (
            "\"A, B\" <sip:room@example.invalid>;isfocus;expires=9",
            true,
        ),
        ("<sip:room@example.invalid;isfocus>", false),
        ("<sip:isfocus@example.invalid>;text=\";isfocus\"", false),
        ("<sip:room@example.invalid>;isfocused", false),
    ] {
        let extra = format!("Contact: {contact}\r\n");
        for slot in Slot::ALL {
            let (mut state, owner) = call(slot, false, &extra);
            let ring = state.observe(owner, 0, Event::Prepared(true)).unwrap();
            let Some(Intent::Report(report)) = ring.last() else {
                panic!("one report");
            };
            let mark = if conference { ";conference" } else { "" };
            assert_eq!(
                report.to_string(),
                format!("incoming 456{mark}"),
                "{contact}"
            );
        }
    }
}
