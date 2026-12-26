//! A provisional response and its early UPDATE belong to a single remote tag.
mod support;
use a22x_ims_volte_call::*;
use support::*;

const MULTI: Mode = Mode::Persistent {
    ringback_secs: 120,
    multi: true,
};
const SECOND_SDP:&str="v=0\r\nc=IN IP6 2001:db8::9\r\nm=audio 7654 RTP/AVP 96\r\na=rtpmap:96 AMR/8000/1\r\na=sendrecv\r\n";
fn other() -> Endpoint {
    ("2001:db8::9".parse().unwrap(), 7654)
}
fn progress(peer: &'static str, seq: u32, alternate: bool) -> Event<'static> {
    Event::Response(Response {
        to_tag: Some(peer),
        rseq: Some(seq),
        body: if alternate { SECOND_SDP } else { SDP },
        remote: Some(if alternate { other() } else { endpoint() }),
        ..response(183)
    })
}
fn accept(peer: &'static str) -> Event<'static> {
    Event::Response(Response {
        to_tag: Some(peer),
        raw: "SIP/2.0 200 OK",
        ..response(200)
    })
}
fn expect_media(out: &[Intent], peer: &str, ep: Endpoint, sdp: &str) {
    assert!(
        matches!(out,[Intent::Send(ack),Intent::StartMedia{remote,body}]if ack.starts_with("ACK ")&&ack.contains(&format!(";tag={peer}\r\n"))&&*remote==ep&&body.as_ref()==sdp)
    );
}
fn no_media(out: &[Intent]) {
    assert_eq!(reports(out), [Report::Ended(End::NoMedia)]);
    let wire = sent(out);
    assert_eq!(wire.len(), 2);
    assert!(wire[0].starts_with("ACK ") && wire[1].starts_with("BYE "));
    assert!(!out
        .iter()
        .any(|e| matches!(e, Intent::StartMedia { .. } | Intent::Handoff(_))));
}

#[test]
fn no_cross_fork_media_without_a_matching_answer() {
    for mode in [PERSIST, MULTI, Mode::Standalone] {
        let (mut call, _) = inviting(mode);
        call.observe(START, progress("aa", 7, false)).unwrap();
        let out = call.observe(START, accept("bb")).unwrap();
        no_media(&out);
    }
    let (mut call, _) = inviting(PERSIST);
    call.observe(
        START,
        Event::Response(Response {
            to_tag: None,
            body: SDP,
            remote: Some(endpoint()),
            ..response(183)
        }),
    )
    .unwrap();
    no_media(&call.observe(START, accept("aa")).unwrap());
}

#[test]
fn a_fork_can_win_after_another_early_dialog_was_seen() {
    for first in [true, false] {
        let (mut call, _) = inviting(MULTI);
        for (peer, moved) in [("aa", false), ("bb", true)] {
            let out = call.observe(START, progress(peer, 7, moved)).unwrap();
            assert!(sent(&out)[0].contains(&format!(";tag={peer}\r\n")));
        }
        let (tag, ep, sdp) = if first {
            ("aa", endpoint(), SDP)
        } else {
            ("bb", other(), SECOND_SDP)
        };
        let out = call.observe(START, accept(tag)).unwrap();
        expect_media(&out, tag, ep, sdp);
        let activated = call.observe(START, Event::MediaStarted(true)).unwrap();
        let Some(Intent::Handoff(data)) = activated.last() else {
            panic!("missing transfer")
        };
        assert_eq!(data.peer_body, sdp);
        assert_eq!(data.cseq, 3);
    }
}

#[test]
fn repeated_rseq_cannot_replace_the_accepted_early_media() {
    for next in [7, 8] {
        let (mut call, _) = inviting(PERSIST);
        call.observe(START, progress("aa", 7, false)).unwrap();
        let repeated = call.observe(START, progress("aa", next, true)).unwrap();
        assert_eq!(sent(&repeated).len(), usize::from(next == 8));
        let out = call.observe(START, accept("aa")).unwrap();
        if next == 7 {
            expect_media(&out, "aa", endpoint(), SDP)
        } else {
            expect_media(&out, "aa", other(), SECOND_SDP)
        }
    }
}

#[test]
fn final_sdp_overrides_only_the_winning_forks_early_endpoint() {
    let (mut call, _) = inviting(PERSIST);
    call.observe(START, progress("aa", 7, true)).unwrap();
    call.observe(START, progress("bb", 8, true)).unwrap();
    let out = call
        .observe(
            START,
            Event::Response(Response {
                to_tag: Some("aa"),
                ..answered()
            }),
        )
        .unwrap();
    expect_media(&out, "aa", endpoint(), SDP);
}

#[test]
fn early_update_stores_the_local_answer_with_its_peer_and_checks_the_local_tag() {
    for target in ["aa", "bb", "cc"] {
        let (mut call, _) = inviting(MULTI);
        let wrong = Request {
            to: "<sip:caller@example.invalid>;tag=outside",
            to_tag: "outside",
            body: SDP,
            remote: Some(endpoint()),
            ..request("UPDATE")
        };
        let rejected = call.observe(START, Event::Request(wrong)).unwrap();
        assert!(matches!(&rejected[..],[Intent::Reply(s)] if s.starts_with("SIP/2.0 481 ")));
        for (peer, local, body, remote) in [
            ("aa", "answer-a", SDP, endpoint()),
            ("bb", "answer-b", SECOND_SDP, other()),
        ] {
            let from = format!("<sip:peer@example.invalid>;tag={peer}");
            let out = call
                .observe(
                    START,
                    Event::Request(Request {
                        from: &from,
                        from_tag: peer,
                        body,
                        remote: Some(remote),
                        answer_sdp: Some(local),
                        ..request("UPDATE")
                    }),
                )
                .unwrap();
            assert!(matches!(&out[..],[Intent::Reply(s)] if s.ends_with(local)));
        }
        let out = call.observe(START, accept(target)).unwrap();
        if target == "cc" {
            no_media(&out);
            continue;
        }
        let local = if target == "aa" {
            "answer-a"
        } else {
            "answer-b"
        };
        let activated = call.observe(START, Event::MediaStarted(true)).unwrap();
        let Some(Intent::Handoff(data)) = activated.last() else {
            panic!("missing handoff")
        };
        assert_eq!(data.local_sdp, local);
        assert_eq!(
            data.peer_body,
            if target == "aa" { SDP } else { SECOND_SDP }
        );
    }
}

#[test]
fn excess_early_dialogs_cannot_reuse_or_evict_another_peers_sdp() {
    for target in ["first", "ninth"] {
        let (mut call, _) = inviting(PERSIST);
        for peer in [
            "first", "two", "three", "four", "five", "six", "seven", "eight", "ninth",
        ] {
            let out = call
                .observe(START, progress(peer, 7, peer != "first"))
                .unwrap();
            assert!(sent(&out)[0].contains(&format!(";tag={peer}\r\n")));
        }
        let excess = Request {
            from: "<sip:peer@example.invalid>;tag=ninth",
            from_tag: "ninth",
            remote: Some(other()),
            body: SECOND_SDP,
            ..request("UPDATE")
        };
        let rejected = call.observe(START, Event::Request(excess)).unwrap();
        assert!(matches!(&rejected[..], [Intent::Reply(s)] if s.starts_with("SIP/2.0 481 ")));
        let out = call.observe(START, accept(target)).unwrap();
        if target == "first" {
            expect_media(&out, "first", endpoint(), SDP)
        } else {
            no_media(&out)
        }
    }
}

#[test]
fn the_end_of_one_early_dialog_leaves_the_others_alone() {
    let ended = |tag, rseq| {
        Event::Response(Response {
            to_tag: Some(tag),
            rseq,
            ..response(199)
        })
    };
    for reliable in [None, Some(9)] {
        let (mut call, _) = inviting(PERSIST);
        call.observe(START, progress("aa", 7, false)).unwrap();
        call.observe(START, progress("bb", 7, true)).unwrap();
        // The dialog heard last ends: no report, no media, no other packet.
        let out = call.observe(START, ended("bb", reliable)).unwrap();
        let packets = sent(&out);
        assert_eq!(out.len(), usize::from(reliable.is_some()));
        if reliable.is_some() {
            assert!(packets[0].starts_with("PRACK ") && packets[0].contains(";tag=bb\r\n"));
            assert!(call
                .observe(START, ended("bb", reliable))
                .unwrap()
                .is_empty());
        }
        assert_eq!(call.phase(), Phase::Inviting);
        let out = call.observe(START, accept("aa")).unwrap();
        expect_media(&out, "aa", endpoint(), SDP);
    }
    // Media of the ended dialog is gone, also if it were accepted later.
    let (mut call, _) = inviting(PERSIST);
    call.observe(START, progress("aa", 7, false)).unwrap();
    call.observe(START, ended("aa", None)).unwrap();
    no_media(&call.observe(START, accept("aa")).unwrap());
}

#[test]
fn a_second_endpoint_that_accepts_is_released_beside_the_conversation() {
    let mut call = active(PERSIST);
    let ok = |tag| {
        Event::Response(Response {
            to_tag: Some(tag),
            ..answered()
        })
    };
    let out = call.observe(START, ok("other")).unwrap();
    let packets = sent(&out);
    assert_eq!((out.len(), packets.len()), (2, 2));
    assert!(packets[0].starts_with("ACK ") && packets[1].starts_with("BYE "));
    assert!(packets.iter().all(|p| p.contains(";tag=other\r\n")));
    // Its repeated answer gets the same ACK and no second BYE.
    let again = call.observe(START, ok("other")).unwrap();
    assert_eq!(sent(&again), [packets[0]]);
    // The conversation is where it was and still ends by its own BYE.
    assert_eq!(call.phase(), Phase::Active);
    let end = call.observe(START, Event::Request(request("BYE"))).unwrap();
    assert!(matches!(&end[0], Intent::Reply(s) if s.starts_with("SIP/2.0 200 ")));
    assert_eq!(reports(&end), [Report::Ended(End::Remote)]);
}

#[test]
fn an_accepted_session_timer_always_names_who_refreshes() {
    for (asked, seen) in [
        ("1800", "1800;refresher=uac"),
        ("1800;refresher=uac", "1800;refresher=uac"),
        ("1800;Refresher=uac", "1800;Refresher=uac"),
        ("1800;other=1", "1800;other=1;refresher=uac"),
    ] {
        let mut call = active(PERSIST);
        let update = Request {
            session_expires: Some(asked),
            ..request("UPDATE")
        };
        let out = call.observe(START, Event::Request(update)).unwrap();
        let line = format!("\r\nRequire: timer\r\nSession-Expires: {seen}\r\n");
        assert!(
            matches!(&out[..], [Intent::Reply(s)] if s.contains(&line)),
            "{asked}"
        );
    }
}
