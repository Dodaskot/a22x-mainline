mod support;

use a22x_ims_volte_call::*;
use std::sync::Arc;
use support::*;

#[test]
fn gates_and_marker_recovery() {
    for mode in [Mode::Standalone, PERSIST] {
        let (call, no_session) = Outgoing::new(mode, 0, false, None);
        assert_eq!(call.phase(), Phase::Done);
        let reason = if mode == PERSIST {
            Fallback::NotRegistered
        } else {
            Fallback::NoImsSession
        };
        assert_eq!(reports(&no_session), [Report::Fallback(reason)]);
        for number in [None, Some("112"), Some("+#"), Some("+12345678\r\nx")] {
            let (_, out) = Outgoing::new(mode, 0, true, number);
            assert_eq!(reports(&out), [Report::Fallback(Fallback::NotFullNumber)]);
        }
    }
    let (mut call, out) = Outgoing::new(Mode::Standalone, 0, true, Some(NUMBER));
    assert!(matches!(
        &out[..],
        [Intent::RegistrationState(false), Intent::Register]
    ));
    let fail = call.observe(0, Event::RegistrationFailed).unwrap();
    assert_eq!(reports(&fail), [Report::Fallback(Fallback::NoRegistration)]);
    assert_eq!(call.exit_code(), Some(3));

    for ok in [true, false] {
        let (mut recovery, intents) = Outgoing::recover(0, true);
        assert!(matches!(&intents[..], [Intent::ClearRegistration]));
        assert_eq!(recovery.exit_code(), None);
        let result = recovery.observe(1, Event::Deregistered(ok)).unwrap();
        assert_eq!(matches!(&result[..], [Intent::Mark(false)]), ok);
        assert_eq!(recovery.exit_code(), Some(u8::from(!ok)));
    }
    let (empty, no_op) = Outgoing::recover(0, false);
    assert!(no_op.is_empty());
    assert_eq!(empty.exit_code(), Some(0));
}

#[test]
fn registration_and_delayed_hangup_cleanup_once() {
    let (mut call, _) = Outgoing::new(Mode::Standalone, 0, true, Some(NUMBER));
    assert!(call.observe(1, Event::Hangup).unwrap().is_empty());
    let out = call.observe(2, Event::Ready(session())).unwrap();
    assert!(matches!(
        &out[..],
        [
            Intent::Mark(true),
            Intent::RegistrationState(true),
            Intent::Report(Report::Registered),
            Intent::Report(Report::Ended(End::Local)),
            Intent::DisableVoice,
            Intent::CallList(CallState::Clear),
            Intent::EndVoice,
            Intent::Deregister
        ]
    ));
    assert!(call.observe(3, Event::Hangup).unwrap().is_empty());
    assert!(call
        .observe(4, Event::Deregistered(false))
        .unwrap()
        .is_empty());
    assert_eq!(call.exit_code(), Some(0));
    assert!(call
        .observe(5, Event::Deregistered(true))
        .unwrap()
        .is_empty());
}

#[test]
fn preflight_and_one_way_fallback_gate() {
    let (mut call, _) = Outgoing::new(PERSIST, 0, true, Some(NUMBER));
    assert!(call
        .observe(START - 1, Event::Ready(session()))
        .unwrap()
        .is_empty());
    assert_eq!(call.deadline_ns(), Some(START));
    assert!(matches!(
        call.observe(0, Event::Tick),
        Err(Error::TimeReversed)
    ));
    assert!(matches!(
        &call.observe(START, Event::Tick).unwrap()[..],
        [Intent::CallList(CallState::Dialing), Intent::Prepare]
    ));
    assert!(call.observe(START, Event::Tick).unwrap().is_empty());
    let failure = call.observe(START, Event::Prepared(false)).unwrap();
    assert_eq!(
        reports(&failure),
        [Report::Fallback(Fallback::NotRegistered)]
    );
    assert!(sent(&failure).is_empty());
    let (mut call, _) = inviting(PERSIST);
    let failure = call.observe(START, Event::Unavailable).unwrap();
    assert_eq!(reports(&failure), [Report::Ended(End::SessionLost)]);
    assert!(call
        .observe(START, Event::Prepared(true))
        .unwrap()
        .is_empty());
}

/// Refused in the phone, an INVITE is no news of the registration. A later
/// copy changes nothing, because the first one is on its way.
#[test]
fn an_invite_which_never_left_costs_no_registration() {
    let (mut call, _) = inviting(PERSIST);
    assert!(call.invite_only());
    let out = call.observe(START, Event::InviteNotSent).unwrap();
    assert_eq!(reports(&out), [Report::Ended(End::NotSent)]);
    assert!(sent(&out).is_empty() && !call.invite_only());

    let (mut call, _) = inviting(PERSIST);
    let at = call.deadline_ns().unwrap();
    assert_eq!(sent(&call.observe(at, Event::Tick).unwrap()).len(), 1);
    assert!(call.observe(at, Event::InviteNotSent).unwrap().is_empty());
    let next = call.deadline_ns().unwrap();
    assert!(next > at);
    assert_eq!(sent(&call.observe(next, Event::Tick).unwrap()).len(), 1);
}

fn large_request() -> (Outgoing, Arc<str>) {
    let (mut call, _) = Outgoing::new(PERSIST, 0, true, Some(NUMBER));
    let mut path = session();
    for i in 0..10 {
        path.routes.push(format!("<sip:hop{i}.example.invalid;lr>"));
    }
    call.observe(0, Event::Ready(path)).unwrap();
    call.observe(START, Event::Tick).unwrap();
    let out = call.observe(START, Event::Prepared(true)).unwrap();
    (call, sent_arc(&out).clone())
}

#[test]
fn large_invite_uses_a_reliable_path_without_timer_a() {
    let (mut call, invite) = large_request();
    assert!(invite.len() > 1300);
    assert!(invite.contains("\r\nVia: SIP/2.0/TCP [2001:db8::1]:4321;"));
    assert!(!invite.contains(";rport"));
    for half_seconds in [1, 3, 7, 15, 19] {
        assert_eq!(call.deadline_ns(), Some(START + 10 * SECOND));
        let out = call
            .observe(START + half_seconds * SECOND / 2, Event::Tick)
            .unwrap();
        assert!(out.is_empty());
    }
    let out = call.observe(START + 10 * SECOND, Event::Tick).unwrap();
    assert!(sent(&out).is_empty());
    assert_eq!(reports(&out), [Report::Ended(End::NoAnswer)]);
    // It can still be on the way. Nobody is left ringing after that.
    for (code, request) in [(180, "CANCEL "), (200, "ACK ")] {
        let (mut call, _) = large_request();
        call.observe(START + 10 * SECOND, Event::Tick).unwrap();
        let out = call
            .observe(START + 40 * SECOND, Event::Response(response(code)))
            .unwrap();
        assert!(sent(&out)[0].starts_with(request));
        assert!(reports(&out).is_empty());
    }
}

/// Penny, 23.12.: INVITE at 440.9, no connection and no answer. Seen from the
/// dialog the clock starts with the INVITE and not with the dialing.
#[test]
fn an_answer_after_the_end_of_a_silent_call_leaves_nobody_ringing() {
    let end = START + 10 * SECOND;
    for late in [100, 180, 183] {
        let (mut call, _) = large_request();
        assert!(call.observe(end - 1, Event::Tick).unwrap().is_empty());
        let out = call.observe(end, Event::Tick).unwrap();
        assert_eq!(reports(&out), [Report::Ended(End::NoAnswer)]);
        assert!(sent(&out).is_empty());
        let mut at = end + 700 * SECOND / 1000;
        let out = call.observe(at, Event::Response(response(late))).unwrap();
        assert_eq!(sent(&out).len(), 1);
        assert!(sent(&out)[0].starts_with("CANCEL "));
        // The peer accepts in the same moment: the conversation ends at once.
        at += SECOND;
        let out = call.observe(at, Event::Response(response(200))).unwrap();
        assert!(sent(&out)[0].starts_with("ACK ") && sent(&out)[1].starts_with("BYE "));
        // Or the CANCEL was in time.
        let (mut call, _) = large_request();
        call.observe(end, Event::Tick).unwrap();
        call.observe(end + 1, Event::Response(response(late)))
            .unwrap();
        let out = call.observe(at, Event::Response(response(487))).unwrap();
        assert_eq!(sent(&out).len(), 1);
        assert!(sent(&out)[0].starts_with("ACK ") && reports(&out).is_empty());
    }
}

#[test]
fn a_single_100_takes_the_call_out_of_the_silence_limit() {
    let (mut call, _) = large_request();
    let at = START + 9 * SECOND;
    assert!(call
        .observe(at, Event::Response(response(100)))
        .unwrap()
        .is_empty());
    assert!(call
        .observe(START + 10 * SECOND, Event::Tick)
        .unwrap()
        .is_empty());
    let out = call
        .observe(START + 18 * SECOND, Event::Response(response(180)))
        .unwrap();
    assert_eq!(reports(&out), [Report::Ringing]);
}

/// Telekom, 24.12., both phones in a cellar: INVITE at 13.63, 100 at 15.63
/// and nothing more, because the network looked for the other phone. We sent
/// CANCEL at 25.65. The second attempt had its 100 after 0.4 s.
#[test]
fn a_call_the_network_has_taken_waits_for_the_other_phone() {
    for trying in [2 * SECOND, 400 * SECOND / 1000] {
        for found in [11, 45, 170] {
            let (mut call, _) = large_request();
            let heard = START + trying;
            assert!(call
                .observe(heard, Event::Response(response(100)))
                .unwrap()
                .is_empty());
            // Not a word to the network or to the user until it is found.
            for second in 1..=found {
                let out = call.observe(heard + second * SECOND, Event::Tick).unwrap();
                assert!(out.is_empty(), "{second}");
            }
            let at = heard + found * SECOND + 1;
            let ring = call.observe(at, Event::Response(response(180))).unwrap();
            assert_eq!(reports(&ring), [Report::Ringing]);
            // It rings its whole time, however long the search was.
            assert_eq!(call.deadline_ns(), Some(at + 120 * SECOND + 1));
        }
    }
}

#[test]
fn a_search_ends_with_timer_c_or_with_the_user() {
    let trying = || {
        let (mut call, _) = large_request();
        call.observe(START, Event::Response(response(100))).unwrap();
        call
    };
    let mut call = trying();
    let end = START + 180 * SECOND;
    assert!(call.observe(end, Event::Tick).unwrap().is_empty());
    let out = call.observe(end + 1, Event::Tick).unwrap();
    assert!(sent(&out)[0].starts_with("CANCEL "));
    let out = call
        .observe(end + SECOND, Event::Response(response(487)))
        .unwrap();
    assert_eq!(reports(&out), [Report::Ended(End::NoProgress)]);
    let mut call = trying();
    let out = call.observe(START + 30 * SECOND, Event::Hangup).unwrap();
    assert!(sent(&out)[0].starts_with("CANCEL "));
    assert_eq!(reports(&out), [Report::Ended(End::Local)]);
}

#[test]
fn a_tcp_dialog_keeps_its_transport_for_ack_cancel_and_bye() {
    for code in [200, 486] {
        let (mut call, _) = large_request();
        let out = call
            .observe(START, Event::Response(response(code)))
            .unwrap();
        let requests = sent(&out);
        assert_eq!(requests.len(), if code == 200 { 2 } else { 1 });
        for request in requests {
            assert!(request.contains("\r\nVia: SIP/2.0/TCP "));
        }
    }
    let (mut call, invite) = large_request();
    call.observe(START, Event::Response(response(180))).unwrap();
    let out = call.observe(START, Event::Hangup).unwrap();
    let via = invite
        .lines()
        .find(|line| line.starts_with("Via:"))
        .unwrap();
    assert!(sent(&out)
        .iter()
        .any(|text| text.starts_with("CANCEL ") && text.contains(via)));
}

#[test]
fn no_answer_resends_only_the_original_transaction() {
    for mode in [Mode::Standalone, PERSIST] {
        let (mut call, invite) = inviting(mode);
        assert!(invite.contains("\r\nVia: SIP/2.0/UDP "));
        assert!(invite.starts_with("INVITE tel:+12025550123 SIP/2.0\r\n"));
        assert!(invite.contains("CSeq: 1 INVITE\r\n"));
        let (limit, repeats) = if mode == PERSIST { (10, 4) } else { (32, 6) };
        for half_seconds in [1, 3, 7, 15, 31, 63].into_iter().take(repeats) {
            let due = call.deadline_ns().unwrap();
            assert_eq!(due, START + half_seconds * SECOND / 2);
            assert!(call.observe(due - 1, Event::Tick).unwrap().is_empty());
            let retry = call.observe(due, Event::Tick).unwrap();
            assert!(Arc::ptr_eq(&invite, sent_arc(&retry)));
        }
        assert_eq!(call.deadline_ns(), Some(START + limit * SECOND));
        let out = call
            .observe(call.deadline_ns().unwrap(), Event::Tick)
            .unwrap();
        assert!(sent(&out).is_empty());
        let reason = if mode == PERSIST {
            Report::Ended(End::NoAnswer)
        } else {
            Report::Fallback(Fallback::NoAnswer)
        };
        assert_eq!(reports(&out), [reason]);
    }
}

#[test]
fn delayed_ticks_never_catch_up_or_postpone_the_absolute_deadline() {
    let (mut call, original) = inviting(PERSIST);
    for offset in [2, 4, 9] {
        let out = call.observe(START + offset * SECOND, Event::Tick).unwrap();
        assert_eq!(sent(&out).len(), 1);
        assert!(Arc::ptr_eq(&original, sent_arc(&out)));
    }
    let at = START + 10 * SECOND;
    let end = call.observe(at, Event::Tick).unwrap();
    assert_eq!(reports(&end), [Report::Ended(End::NoAnswer)]);
    assert!(sent(&end).is_empty());
    assert_eq!(call.phase(), Phase::Detached);
    let late = call
        .observe(at + 1, Event::Response(response(200)))
        .unwrap();
    assert!(sent(&late)[0].starts_with("ACK "));
    assert!(sent(&late)[1].starts_with("BYE "));
    assert_eq!(late.len(), 2);
    let repeat = call
        .observe(at + 2, Event::Response(response(200)))
        .unwrap();
    assert_eq!(sent(&repeat).len(), 1);
    assert!(sent(&repeat)[0].starts_with("ACK "));
    assert!(call
        .observe(START + 64 * SECOND, Event::Tick)
        .unwrap()
        .is_empty());
    assert_eq!(call.phase(), Phase::Done);
}

#[test]
fn delayed_trying_stops_retries_without_renewing_progress_on_duplicates() {
    let (mut call, _) = inviting(PERSIST);
    let at = START + 8 * SECOND;
    for delay in [0, 3, 6] {
        let out = call
            .observe(at + delay * SECOND, Event::Response(response(100)))
            .unwrap();
        assert!(out.is_empty());
        assert_eq!(call.deadline_ns(), Some(at + 180 * SECOND + 1));
    }
    let ring = call
        .observe(at + 7 * SECOND, Event::Response(response(180)))
        .unwrap();
    assert_eq!(reports(&ring), [Report::Ringing]);
    assert!(call
        .observe(START + 32 * SECOND, Event::Tick)
        .unwrap()
        .is_empty());
}

#[test]
fn silence_ends_before_the_shortest_ringback_and_keeps_the_late_reply_path() {
    let mode = Mode::Persistent {
        ringback_secs: 20,
        multi: false,
    };
    for fourth_at in [6 * SECOND, 8 * SECOND + SECOND / 2, 9 * SECOND] {
        let (mut call, original) = inviting(mode);
        for offset in [2 * SECOND, 4 * SECOND, fourth_at] {
            let sent = call.observe(START + offset, Event::Tick).unwrap();
            assert!(Arc::ptr_eq(&original, sent_arc(&sent)));
        }
        let late = START + 10 * SECOND;
        let out = call.observe(late, Event::Tick).unwrap();
        assert_eq!(reports(&out), [Report::Ended(End::NoAnswer)]);
        assert!(sent(&out).is_empty());
        assert_eq!(call.phase(), Phase::Detached);
        assert!(call.observe(late + SECOND, Event::Tick).unwrap().is_empty());
    }
}

#[test]
fn wrong_transaction_and_independent_slots() {
    let (mut a, _) = inviting(PERSIST);
    let (mut b, _) = inviting(PERSIST);
    for wrong in [
        Response {
            call_id: "other",
            ..response(180)
        },
        Response {
            via_branch: "other",
            ..response(180)
        },
        Response {
            from_tag: "other",
            ..response(180)
        },
        Response {
            method: "CANCEL",
            ..response(180)
        },
        Response {
            cseq: 2,
            ..response(180)
        },
        Response {
            to_tag: Some("x\r\n"),
            ..response(180)
        },
    ] {
        assert!(a.observe(START, Event::Response(wrong)).unwrap().is_empty());
    }
    assert_eq!(a.deadline_ns(), b.deadline_ns());
    let out = a.observe(START, Event::Response(response(180))).unwrap();
    assert_eq!(reports(&out), [Report::Ringing]);
    assert_ne!(a.deadline_ns(), b.deadline_ns());
    let fail = b.observe(START, Event::Failed).unwrap();
    assert_eq!(reports(&fail), [Report::Ended(End::RuntimeError)]);
    assert_eq!(a.phase(), Phase::Inviting);
    assert!(b.observe(u64::MAX, Event::Tick).unwrap().is_empty());
}

#[test]
fn reliable_provisional_routes_ringing_and_cseq() {
    let (mut call, _) = inviting(PERSIST);
    let reliable = || {
        Event::Response(Response {
            rseq: Some(11),
            ..response(183)
        })
    };
    let progress = call.observe(START, reliable()).unwrap();
    assert_eq!(reports(&progress), [Report::Progress]);
    let first = sent(&progress)[0];
    assert!(first.starts_with("PRACK sip:peer@example.invalid "));
    assert!(first.contains("Route: <sip:b.invalid;lr>\r\nRoute: <sip:a.invalid;lr>"));
    assert!(first.contains("RAck: 11 1 INVITE\r\n"));
    assert!(first.contains("CSeq: 2 PRACK\r\n"));
    assert!(sent(&call.observe(START, reliable()).unwrap()).is_empty());
    let ring = call.observe(START, Event::Response(response(180))).unwrap();
    assert!(matches!(
        &ring[..],
        [
            Intent::CallList(CallState::Ringing),
            Intent::Report(Report::Ringing)
        ]
    ));
    assert!(call.observe(START, reliable()).unwrap().is_empty());
    let out = call.observe(START, Event::Response(response(200))).unwrap();
    let packets = sent(&out);
    assert!(packets[0].starts_with("ACK "));
    assert!(packets[1].starts_with("BYE "));
    assert!(packets[1].contains("CSeq: 3 BYE"));
    assert_eq!(reports(&out), [Report::Ended(End::NoMedia)]);
}

#[test]
fn stalled_or_rejected_setup_never_redials() {
    for (status, reason) in [
        (487, End::NoProgress),
        (486, End::Busy),
        (603, End::Declined),
    ] {
        let (mut call, _) = inviting(PERSIST);
        call.observe(START, Event::Response(response(100))).unwrap();
        assert_eq!(call.deadline_ns(), Some(START + 180 * SECOND + 1));
        let at = call.deadline_ns().unwrap();
        let cancel = call.observe(at, Event::Tick).unwrap();
        assert!(sent(&cancel)[0].starts_with("CANCEL "));
        assert_eq!(call.deadline_ns(), Some(at + 32 * SECOND));
        let out = call.observe(at, Event::Response(response(status))).unwrap();
        assert_eq!(reports(&out), [Report::Ended(reason)]);
    }
    let (mut call, _) = inviting(PERSIST);
    call.observe(START, Event::Rejected).unwrap();
    assert_eq!(call.deadline_ns(), Some(START + 32 * SECOND));
    let out = call.observe(START + 32 * SECOND, Event::Tick).unwrap();
    assert_eq!(reports(&out), [Report::Ended(End::Rejected)]);
}

#[test]
fn original_transaction_survives_path_change() {
    let (mut call, _) = inviting(PERSIST);
    call.observe(
        START,
        Event::Path {
            port: 7890,
            contact: "<sip:test@example.invalid>",
            server: "new",
        },
    )
    .unwrap();
    let prack = call
        .observe(
            START,
            Event::Response(Response {
                rseq: Some(9),
                ..response(183)
            }),
        )
        .unwrap();
    assert!(sent(&prack)[0].contains("]:7890;"));
    assert!(sent(&prack)[0].contains("Security-Verify: new"));
    let cancel = call.observe(START, Event::Rejected).unwrap();
    let ack = call.observe(START, Event::Response(response(486))).unwrap();
    for packet in [sent(&cancel)[0], sent(&ack)[0]] {
        assert!(packet.contains("]:4321;branch=z9hG4bK123;"));
        assert!(packet.contains("Security-Verify: s\r\n"));
        assert!(!packet.contains("Require: sec-agree"));
        assert!(packet.contains("Route: <sip:[2001:db8::2]:5060;lr>"));
    }
    assert_eq!(reports(&ack), [Report::Ended(End::Rejected)]);
}

#[test]
fn hangup_before_first_response_releases_late_forks_only_once() {
    let (mut call, _) = inviting(PERSIST);
    let release = call.observe(START + SECOND + 1, Event::Hangup).unwrap();
    assert_eq!(reports(&release), [Report::Ended(End::Local)]);
    assert!(sent(&release).is_empty());
    assert_eq!(call.phase(), Phase::Detached);
    let at = START + 2 * SECOND;
    let cancel = call.observe(at, Event::Response(response(180))).unwrap();
    assert!(sent(&cancel)[0].starts_with("CANCEL "));
    assert!(call
        .observe(at, Event::Response(response(180)))
        .unwrap()
        .is_empty());
    assert_eq!(call.deadline_ns(), Some(at + 32 * SECOND));
    for (i, t) in ["a", "b", "c", "d", "e", "f", "g", "h", "i"]
        .into_iter()
        .enumerate()
    {
        let ok = || {
            Event::Response(Response {
                to_tag: Some(t),
                ..answered()
            })
        };
        let first = call.observe(at, ok()).unwrap();
        let packets = sent(&first);
        assert_eq!(packets.len(), if i < 8 { 2 } else { 1 });
        assert!(packets[0].starts_with("ACK "));
        if i < 8 {
            assert!(packets[1].starts_with("BYE "));
        }
        let duplicate = call.observe(at, ok()).unwrap();
        assert_eq!(sent(&duplicate), [packets[0]]);
        assert!(reports(&duplicate).is_empty());
    }
    assert!(call
        .observe(at + 32 * SECOND, Event::Tick)
        .unwrap()
        .is_empty());
    assert_eq!(call.phase(), Phase::Done);
}

#[test]
fn timer_refresh_duplicate_final_and_bye_correlation() {
    let (mut call, _) = inviting(PERSIST);
    let first = call.observe(START, Event::Response(answered())).unwrap();
    call.observe(START, Event::MediaStarted(true)).unwrap();
    let duplicate = call.observe(START, Event::Response(answered())).unwrap();
    assert!(Arc::ptr_eq(sent_arc(&first), sent_arc(&duplicate)));
    let due = START + 45 * SECOND + 1;
    assert_eq!(call.deadline_ns(), Some(due));
    let update = call.observe(due, Event::Tick).unwrap();
    let packet = sent(&update)[0];
    assert!(packet.starts_with("UPDATE "));
    assert!(packet.contains("CSeq: 2 UPDATE"));
    assert!(packet.contains("Session-Expires: 90;refresher=uac"));
    let bye = call.observe(due, Event::Hangup).unwrap();
    assert!(sent(&bye)[0].contains("CSeq: 3 BYE"));
    assert!(call.observe(due, Event::Hangup).unwrap().is_empty());
    let wrong = Response {
        method: "BYE",
        cseq: 2,
        ..response(200)
    };
    assert!(call
        .observe(due, Event::Response(wrong))
        .unwrap()
        .is_empty());
    let right = Response {
        method: "BYE",
        cseq: 3,
        ..response(200)
    };
    let end = call.observe(due, Event::Response(right)).unwrap();
    assert!(matches!(
        &end[..],
        [
            Intent::Report(Report::Ended(End::Local)),
            Intent::StopMedia,
            Intent::CallList(CallState::Clear)
        ]
    ));
}

#[test]
fn foreign_bye_sdp_hold_codec_and_media_replacement() {
    for mode in [Mode::Standalone, PERSIST] {
        let mut call = active(mode);
        let wrong = Request {
            from_tag: "alien",
            ..request("BYE")
        };
        let other = call.observe(START, Event::Request(wrong)).unwrap();
        if mode == PERSIST {
            assert!(matches!(&other[..], [Intent::Reply(s)] if s.starts_with("SIP/2.0 481 ")));
        }
        assert_eq!(call.phase(), Phase::Active);
        let codec = SDP.replace("96", "97");
        let offer = |body, remote| {
            Event::Request(Request {
                body,
                remote: Some(remote),
                answer_sdp: Some(SDP),
                session_expires: Some("1800;refresher=uas"),
                ..request("INVITE")
            })
        };
        let different = call.observe(START, offer(&codec, endpoint())).unwrap();
        assert!(
            matches!(&different[0], Intent::Reply(s) if s.contains("Require: timer\r\nSession-Expires: 1800;refresher=uas"))
        );
        assert_eq!(different.len(), if mode == PERSIST { 1 } else { 2 });
        if mode == Mode::Standalone {
            call.observe(START, Event::MediaStarted(true)).unwrap();
        }
        let held = SDP.replace("a=sendrecv", "a=inactive");
        let moved = (endpoint().0, 5678);
        let hold = call.observe(START, offer(&held, moved)).unwrap();
        assert!(matches!(&hold[..], [Intent::Reply(_)]));
        let resume = call.observe(START, offer(SDP, moved)).unwrap();
        assert!(matches!(
            &resume[..],
            [Intent::Reply(_), Intent::StartMedia { .. }]
        ));
        assert!(call
            .observe(START, Event::MediaStarted(true))
            .unwrap()
            .is_empty());
        let end = call.observe(START, Event::Request(request("BYE"))).unwrap();
        assert_eq!(reports(&end), [Report::Ended(End::Remote)]);
        assert!(matches!(&end[0], Intent::Reply(s) if s.starts_with("SIP/2.0 200 OK\r\nVia: ")));
    }
}

#[test]
fn handoff_uses_early_answer_and_transfers_or_retains_ownership() {
    for accepted in [true, false] {
        let (mut call, _) = inviting(Mode::Persistent {
            ringback_secs: 30,
            multi: true,
        });
        let early = Request {
            body: SDP,
            remote: Some(endpoint()),
            answer_sdp: Some("v=0\r\n"),
            ..request("UPDATE")
        };
        let reply = call.observe(START, Event::Request(early)).unwrap();
        assert!(matches!(&reply[..], [Intent::Reply(s)] if s.ends_with("v=0\r\n")));
        let final_answer = Response {
            raw: "SIP/2.0 200 OK",
            ..response(200)
        };
        call.observe(START, Event::Response(final_answer)).unwrap();
        let active = call.observe(START, Event::MediaStarted(true)).unwrap();
        let Intent::Handoff(data) = active.last().unwrap() else {
            panic!("no handoff");
        };
        assert_eq!(data.peer_body, SDP);
        assert_eq!(data.local_sdp, "v=0\r\n");
        assert_eq!(data.answer, "SIP/2.0 200 OK");
        assert_eq!(data.local_routes.len(), 2);
        assert_eq!(data.cseq, 1);
        assert!(data.invite.starts_with("INVITE "));
        assert!(data.ack.starts_with("ACK "));
        call.observe(START, Event::Handoff(accepted)).unwrap();
        let hang = call.observe(START, Event::Hangup).unwrap();
        assert_eq!(hang.is_empty(), accepted);
        assert_eq!(
            call.phase(),
            if accepted {
                Phase::Delegated
            } else {
                Phase::Releasing
            }
        );
    }
}

#[test]
fn no_access_network_info_and_call_key_semantics() {
    for mode in [PERSIST, Mode::Standalone] {
        let (mut call, _) = Outgoing::new(mode, 0, true, Some(NUMBER));
        assert!(call.call_id().is_none());
        let mut data = session();
        data.pani = None;
        call.observe(START, Event::Ready(data)).unwrap();
        assert_eq!(call.number(), NUMBER);
        assert_eq!(call.call_id(), Some(CALL_ID));
        let out = call.observe(START, Event::Prepared(true)).unwrap();
        assert_eq!(
            sent(&out)[0].contains("P-Access-Network-Info: \r\n"),
            mode == Mode::Standalone
        );
    }
}

#[test]
fn invalid_inputs_never_publish_or_change_media() {
    let (mut call, _) = Outgoing::new(PERSIST, 0, true, Some(NUMBER));
    let mut invalid = session();
    invalid.server.push_str("\r\nNew: field");
    assert!(matches!(
        call.observe(0, Event::Ready(invalid)),
        Err(Error::InvalidSession)
    ));
    assert_eq!(call.phase(), Phase::WaitingForSession);
    let (mut call, _) = inviting(PERSIST);
    for malformed in [
        Response {
            to_tag: None,
            ..answered()
        },
        Response {
            record_routes: &["route\r\nBad: x"],
            ..answered()
        },
        Response {
            contact_uri: Some("sip:x\r\nBad: v"),
            ..answered()
        },
        Response {
            remote: Some((endpoint().0, 0)),
            ..answered()
        },
        Response {
            rseq: Some(0),
            ..response(183)
        },
    ] {
        assert!(matches!(
            call.observe(START, Event::Response(malformed)),
            Err(Error::InvalidMessage)
        ));
        assert_eq!(call.phase(), Phase::Inviting);
    }
    let missing = Request {
        body: SDP,
        ..request("UPDATE")
    };
    assert!(matches!(
        call.observe(START, Event::Request(missing)),
        Err(Error::MissingSdpAnswer)
    ));
    let mut call = active(PERSIST);
    let malformed = Request {
        cseq: "2 INVITE",
        ..request("BYE")
    };
    assert!(matches!(
        call.observe(START, Event::Request(malformed)),
        Err(Error::InvalidMessage)
    ));
    let foreign = Request {
        from_tag: "foreign",
        body: SDP,
        ..request("UPDATE")
    };
    let reply = call.observe(START, Event::Request(foreign)).unwrap();
    assert!(matches!(&reply[..], [Intent::Reply(s)] if s.starts_with("SIP/2.0 481 ")));
    let foreign = Request {
        call_id: "foreign",
        ..request("INVITE")
    };
    assert!(matches!(
        &call.observe(START, Event::Request(foreign)).unwrap()[..],
        [Intent::OtherRequest]
    ));
    assert_eq!(call.phase(), Phase::Active);
}

#[test]
fn ringback_rejection_and_late_success_do_not_activate_media() {
    for mode in [PERSIST, Mode::Standalone] {
        let (mut call, _) = inviting(mode);
        call.observe(START, Event::Response(response(180))).unwrap();
        let due = START + 120 * SECOND + 1;
        let cancel = call.observe(due, Event::Tick).unwrap();
        assert!(sent(&cancel)[0].starts_with("CANCEL "));
        let accepted = call.observe(due, Event::Response(answered())).unwrap();
        assert!(
            matches!(&accepted[..], [Intent::Send(ack), Intent::Send(bye), Intent::Report(Report::Ended(End::Local)), ..] if ack.starts_with("ACK ") && bye.starts_with("BYE "))
        );
    }
    let (mut call, _) = inviting(PERSIST);
    call.observe(START, Event::Rejected).unwrap();
    let accepted = call.observe(START, Event::Response(answered())).unwrap();
    assert!(matches!(
        &accepted[..],
        [
            Intent::Send(_),
            Intent::Send(_),
            Intent::Report(Report::Ended(End::Rejected)),
            ..
        ]
    ));
    let (mut call, _) = inviting(PERSIST);
    let other = Response {
        status: 202,
        ..answered()
    };
    let released = call.observe(START, Event::Response(other)).unwrap();
    assert!(matches!(
        &released[..],
        [
            Intent::Send(_),
            Intent::Send(_),
            Intent::Report(Report::Ended(End::Failed(202))),
            ..
        ]
    ));
}

#[test]
fn persistent_session_loss_cleans_up_before_the_outer_failure_report() {
    // Both D18 slots run Service.outgoing's finally before Service.step
    // reports SessionLost, even if a registration rejection was pending.
    for in_call in [false, true] {
        let mut call = if in_call {
            active(PERSIST)
        } else {
            let (mut call, _) = inviting(PERSIST);
            assert!(call.observe(START, Event::Rejected).unwrap().is_empty());
            call
        };
        let out = call.observe(START + SECOND, Event::SessionLost).unwrap();
        assert!(matches!(
            &out[..],
            [
                cleanup,
                Intent::CallList(CallState::Clear),
                Intent::Report(Report::Ended(End::SessionLost))
            ] if matches!((in_call, cleanup), (true, Intent::StopMedia) | (false, Intent::DisableVoice))
        ));
        assert_eq!(call.phase(), Phase::Done);
        assert_eq!(call.deadline_ns(), None);
        for late in [Event::Rejected, Event::Tick, Event::SessionLost] {
            assert!(call.observe(START + 60 * SECOND, late).unwrap().is_empty());
        }
    }
}

#[test]
fn active_registration_rejection_owns_the_bye_even_on_a_negative_reply() {
    let mut call = active(PERSIST);
    let release = call.observe(START, Event::Rejected).unwrap();
    assert!(matches!(&release[..], [Intent::Send(bye)] if bye.starts_with("BYE ")));
    let until = START + 2 * SECOND;
    for stop in [Event::Rejected, Event::Hangup] {
        assert!(call.observe(until - 1, stop).unwrap().is_empty());
        assert_eq!(call.deadline_ns(), Some(until));
    }
    let refusal = Response {
        method: "BYE",
        cseq: 2,
        ..response(481)
    };
    let end = call.observe(until - 1, Event::Response(refusal)).unwrap();
    assert!(matches!(
        &end[..],
        [
            Intent::Report(Report::Ended(End::Rejected)),
            Intent::StopMedia,
            Intent::CallList(CallState::Clear)
        ]
    ));
    assert!(call.observe(until, Event::Tick).unwrap().is_empty());
}

#[test]
fn failure_and_teardown_timeout_are_terminal_once() {
    let (mut call, _) = inviting(PERSIST);
    call.observe(START, Event::Response(answered())).unwrap();
    let fail = call.observe(START, Event::MediaStarted(false)).unwrap();
    assert!(
        matches!(&fail[..], [Intent::Send(bye), Intent::Report(Report::Ended(End::MediaRefused)), Intent::StopMedia, Intent::CallList(CallState::Clear)] if bye.starts_with("BYE "))
    );
    assert!(call.observe(START, Event::Failed).unwrap().is_empty());
    let mut call = active(PERSIST);
    let bye = call.observe(START, Event::Rejected).unwrap();
    assert_eq!(sent(&bye).len(), 1);
    assert_eq!(call.deadline_ns(), Some(START + 2 * SECOND));
    let out = call.observe(START + 2 * SECOND, Event::Tick).unwrap();
    assert_eq!(reports(&out), [Report::Ended(End::Rejected)]);
    assert!(call
        .observe(START + 3 * SECOND, Event::Tick)
        .unwrap()
        .is_empty());
    let (mut call, _) = inviting(Mode::Standalone);
    call.observe(START, Event::Hangup).unwrap();
    let out = call.observe(START + 121 * SECOND, Event::Tick).unwrap();
    assert_eq!(reports(&out), [Report::Ended(End::Local)]);
    assert!(sent(&out).is_empty());
}

#[test]
fn two_phase_cancel_and_provisional_timeout_bounds() {
    let (mut call, _) = inviting(PERSIST);
    call.observe(START, Event::Response(response(183))).unwrap();
    let quit = call.observe(START, Event::Quit).unwrap();
    assert!(sent(&quit)[0].starts_with("CANCEL "));
    assert_eq!(call.deadline_ns(), Some(START + 6 * SECOND));
    assert_eq!(
        reports(&call.observe(START + 6 * SECOND, Event::Tick).unwrap()),
        [Report::Ended(End::Local)]
    );
    let (mut call, _) = inviting(PERSIST);
    call.observe(START, Event::Response(response(100))).unwrap();
    let at = call.deadline_ns().unwrap();
    call.observe(at, Event::Tick).unwrap();
    assert_eq!(call.deadline_ns(), Some(at + 32 * SECOND));
    let declined = call.observe(at, Event::Response(response(603))).unwrap();
    assert_eq!(reports(&declined), [Report::Ended(End::Declined)]);
}

#[test]
fn synthetic_batch() {
    let started = std::time::Instant::now();
    for _ in 0..1000 {
        let mut call = active(PERSIST);
        let out = call.observe(START, Event::Request(request("BYE"))).unwrap();
        assert_eq!(reports(&out), [Report::Ended(End::Remote)]);
    }
    eprintln!(
        "synthetic_calls=1000 elapsed_us={} inline_outgoing_bytes={}",
        started.elapsed().as_micros(),
        std::mem::size_of::<Outgoing>()
    );
}

#[test]
fn invalid_local_path_after_registration_still_deregisters() {
    let (mut call, _) = Outgoing::new(Mode::Standalone, 0, true, Some(NUMBER));
    let mut invalid = session();
    invalid.port = 0;
    let out = call.observe(0, Event::Ready(invalid)).unwrap();
    assert!(matches!(out.first(), Some(Intent::Mark(true))));
    assert!(matches!(out.last(), Some(Intent::Deregister)));
    assert!(sent(&out).is_empty());
    assert_eq!(call.phase(), Phase::Deregistering);
    let result = call.observe(1, Event::Deregistered(true)).unwrap();
    assert!(matches!(&result[..], [Intent::Mark(false)]));
    assert_eq!(call.exit_code(), Some(1));
}

#[test]
fn persistent_three_event_interleavings_do_not_redial_or_report_twice() {
    const EVENTS: usize = 12;
    for mut key in 0..EVENTS.pow(3) {
        let (mut call, invite) = inviting(PERSIST);
        let mut ended = false;
        let mut active = false;
        for i in 1..=3 {
            let event = match key % EVENTS {
                0 => Event::Tick,
                1 => Event::Response(response(100)),
                2 => Event::Response(response(180)),
                3 => Event::Response(answered()),
                4 => Event::Response(response(503)),
                5 => Event::Request(request("BYE")),
                6 => Event::Hangup,
                7 => Event::Quit,
                8 => Event::Rejected,
                9 => Event::Unavailable,
                10 => Event::Failed,
                _ => Event::MediaStarted(true),
            };
            key /= EVENTS;
            let out = match call.observe(START + i * 2 * SECOND, event) {
                Ok(out) => out,
                Err(Error::UnexpectedEvent) => continue,
                Err(error) => panic!("unexpected failure {error:?}"),
            };
            for intent in out {
                match intent {
                    Intent::Report(report) => {
                        assert!(!ended);
                        assert!(!matches!(report, Report::Fallback(_)));
                        if report == Report::Active {
                            assert!(!active);
                            active = true;
                        }
                        ended = matches!(report, Report::Ended(_));
                    }
                    Intent::Send(v) if v.starts_with("INVITE ") => {
                        assert!(!ended);
                        assert!(Arc::ptr_eq(&invite, &v));
                    }
                    Intent::StartMedia { .. } => assert!(!ended),
                    _ => {}
                }
            }
        }
    }
}

#[test]
fn delayed_success_after_ringback_keeps_local_release_and_closes_the_leg() {
    for code in [201, 202, 299] {
        let (mut call, _) = inviting(PERSIST);
        call.observe(START, Event::Response(response(180))).unwrap();
        let deadline = call.deadline_ns().unwrap();
        let cancel = call.observe(deadline, Event::Tick).unwrap();
        assert!(sent(&cancel)[0].starts_with("CANCEL "));
        let late = call
            .observe(
                deadline,
                Event::Response(Response {
                    status: code,
                    ..answered()
                }),
            )
            .unwrap();
        assert_eq!(sent(&late).len(), 2);
        assert!(sent(&late)[0].starts_with("ACK "));
        assert!(sent(&late)[1].starts_with("BYE "));
        assert_eq!(reports(&late), [Report::Ended(End::Local)]);
        assert_eq!(call.phase(), Phase::Done);
    }
}

#[test]
fn refresh_preserves_validated_delta_digits_and_exact_half_seconds() {
    for mode in [PERSIST, Mode::Standalone] {
        for digits in ["0090", "0091", "1800"] {
            let (mut call, _) = inviting(mode);
            let timer = format!("{digits};refresher=uac");
            call.observe(
                START,
                Event::Response(Response {
                    session_expires: Some(&timer),
                    ..answered()
                }),
            )
            .unwrap();
            call.observe(START, Event::MediaStarted(true)).unwrap();
            let half = digits.parse::<u64>().unwrap() * (SECOND / 2);
            let mut at = START;
            for _ in 0..2 {
                at += half;
                assert_eq!(call.deadline_ns(), Some(at + 1));
                assert!(call.observe(at, Event::Tick).unwrap().is_empty());
                at += 1;
                let update = call.observe(at, Event::Tick).unwrap();
                assert!(sent(&update)[0].contains(&format!("Session-Expires: {timer}\r\n")));
            }
        }
        for timer in [
            "0;refresher=uac",
            "090;refresher=uas",
            "90x;refresher=uac",
            "99999999999999999;refresher=uac",
            "90\r\nX: bad;refresher=uac",
        ] {
            let (mut call, _) = inviting(mode);
            call.observe(
                START,
                Event::Response(Response {
                    session_expires: Some(timer),
                    ..answered()
                }),
            )
            .unwrap();
            call.observe(START, Event::MediaStarted(true)).unwrap();
            // No own refresh: only the in-dialog probe (RFC 5057) remains.
            assert_eq!(call.deadline_ns(), Some(START + PROBE_NS));
        }
    }
}

#[test]
fn active_confirmation_cannot_rearm_an_existing_refresh() {
    let (mut call, _) = inviting(PERSIST);
    assert_eq!(call.active_reported(START), Err(Error::UnexpectedEvent));
    call.observe(START, Event::Response(answered())).unwrap();
    call.observe(START, Event::MediaStarted(true)).unwrap();
    let at = START + 50_000_000;
    call.active_reported(at).unwrap();
    assert_eq!(call.active_reported(at - 1), Err(Error::TimeReversed));
    call.active_reported(at + SECOND).unwrap();
    let first = at + 45 * SECOND + 1;
    assert_eq!(call.deadline_ns(), Some(first));
    let refresh = call.observe(first, Event::Tick).unwrap();
    assert_eq!(sent(&refresh).len(), 1);
    call.active_reported(first + SECOND).unwrap();
    assert_eq!(call.deadline_ns(), Some(first + 45 * SECOND + 1));
}

#[test]
fn queued_cancel_wait_is_anchored_once_after_reliable_progress() {
    let (mut call, _) = inviting(PERSIST);
    assert_eq!(call.begin_queued_cancel(START), Err(Error::UnexpectedEvent));
    call.observe(START, Event::Rejected).unwrap();
    let pending = call
        .observe(
            START,
            Event::Response(Response {
                rseq: Some(11),
                ..response(183)
            }),
        )
        .unwrap();
    assert_eq!(sent(&pending).len(), 2);
    assert!(sent(&pending)[0].starts_with("PRACK "));
    assert!(sent(&pending)[1].starts_with("CANCEL "));
    assert!(call.cancel_behind_prack());
    assert_eq!(
        call.begin_queued_cancel(START - 1),
        Err(Error::TimeReversed)
    );
    call.begin_queued_cancel(START + SECOND).unwrap();
    assert!(!call.cancel_behind_prack());
    assert_eq!(
        call.begin_queued_cancel(START + 2 * SECOND),
        Err(Error::UnexpectedEvent)
    );
    let end = START + 33 * SECOND;
    assert_eq!(call.deadline_ns(), Some(end));
    assert!(call.observe(end - 1, Event::Tick).unwrap().is_empty());
    let out = call.observe(end, Event::Tick).unwrap();
    assert_eq!(reports(&out), [Report::Ended(End::Rejected)]);
    assert!(sent(&out).is_empty());
}

const PROBE_NS: u64 = 15_000_000_000;

fn active_without_own_refresh(mode: Mode, timer: Option<&'static str>) -> Outgoing {
    let (mut call, _) = inviting(mode);
    call.observe(
        START,
        Event::Response(Response {
            session_expires: timer,
            ..answered()
        }),
    )
    .unwrap();
    call.observe(START, Event::MediaStarted(true)).unwrap();
    assert_eq!(call.phase(), Phase::Active);
    call
}

fn probe_seq(out: &[Intent]) -> u32 {
    let probe = sent(out)[0];
    assert!(probe.starts_with("OPTIONS "), "{probe}");
    assert!(!probe.contains("Session-Expires") && !probe.contains("Content-Type"));
    let line = probe.lines().find(|l| l.starts_with("CSeq: ")).unwrap();
    assert!(line.ends_with(" OPTIONS"));
    line[6..line.len() - 8].parse().unwrap()
}

#[test]
fn a_dialog_the_network_forgot_ends_on_the_probe_481() {
    // Telekom to O2, 19.12.2026: the far end hung up, no BYE reached the
    // phone, and the network answered our late BYE with 481 "sipstack Error".
    for mode in [Mode::Standalone, PERSIST] {
        for timer in [Some("1800;refresher=uas"), None] {
            let mut call = active_without_own_refresh(mode, timer);
            assert_eq!(call.deadline_ns(), Some(START + PROBE_NS));
            assert!(sent(&call.observe(START + PROBE_NS - 1, Event::Tick).unwrap()).is_empty());
            let out = call.observe(START + PROBE_NS, Event::Tick).unwrap();
            let seq = probe_seq(&out);
            let end = call
                .observe(
                    START + PROBE_NS + 1,
                    Event::Response(Response {
                        cseq: seq,
                        method: "OPTIONS",
                        ..response(481)
                    }),
                )
                .unwrap();
            assert_eq!(reports(&end), [Report::Ended(End::Remote)]);
            assert_ne!(call.phase(), Phase::Active);
        }
    }
}

#[test]
fn any_other_answer_or_silence_keeps_the_call_and_probes_again() {
    for status in [200, 405, 404, 408, 500] {
        let mut call = active_without_own_refresh(PERSIST, Some("1800;refresher=uas"));
        let seq = probe_seq(&call.observe(START + PROBE_NS, Event::Tick).unwrap());
        let out = call
            .observe(
                START + PROBE_NS + 1,
                Event::Response(Response {
                    cseq: seq,
                    method: "OPTIONS",
                    ..response(status)
                }),
            )
            .unwrap();
        assert!(reports(&out).is_empty(), "status {status}");
        assert_eq!(call.phase(), Phase::Active);
        assert_eq!(call.deadline_ns(), Some(START + 2 * PROBE_NS));
    }
    // Unanswered probes are not retransmitted and never end the call.
    let mut call = active_without_own_refresh(PERSIST, None);
    let first = probe_seq(&call.observe(START + PROBE_NS, Event::Tick).unwrap());
    let second = probe_seq(&call.observe(START + 2 * PROBE_NS, Event::Tick).unwrap());
    assert!(second > first);
    assert_eq!(call.phase(), Phase::Active);
    // A 481 for an older probe, or for another method, does not end it.
    let out = call
        .observe(
            START + 2 * PROBE_NS + 1,
            Event::Response(Response {
                cseq: first,
                method: "OPTIONS",
                ..response(481)
            }),
        )
        .unwrap();
    assert!(reports(&out).is_empty());
    assert_eq!(call.phase(), Phase::Active);
}

#[test]
fn our_own_session_refresh_needs_no_probe() {
    let mut call = active_without_own_refresh(PERSIST, Some("90;refresher=uac"));
    assert_eq!(call.deadline_ns(), Some(START + 45 * 1_000_000_000 + 1));
    let out = call
        .observe(START + 45 * 1_000_000_000 + 1, Event::Tick)
        .unwrap();
    assert!(sent(&out)[0].starts_with("UPDATE "));
    assert!(!sent(&out).iter().any(|p| p.starts_with("OPTIONS ")));
}

#[test]
fn an_ipv4_session_writes_ipv4_and_takes_no_other_audio_endpoint() {
    let ip = |v: &str| v.parse::<std::net::Ipv6Addr>().unwrap();
    let four = || Session {
        me: ip("::ffff:10.20.30.40"),
        pcscf: ip("::ffff:10.0.0.5"),
        contact: "<sip:caller@10.20.30.40:4321>".into(),
        ..session()
    };
    let invite = |session: Session| {
        let (mut call, _) = Outgoing::new(PERSIST, 0, true, Some(NUMBER));
        call.observe(0, Event::Ready(session)).unwrap();
        call.observe(START, Event::Tick).unwrap();
        let out = call.observe(START, Event::Prepared(true)).unwrap();
        let text = sent_arc(&out).to_string();
        (call, text)
    };
    let (_, six) = invite(session());
    let (mut call, text) = invite(four());
    // Exactly the addresses differ, and the length of the body with them.
    let body = |s: &str| s.split_once("\r\n\r\n").unwrap().1.len();
    let expected = six
        .replace("IP6 2001:db8::1", "IP4 10.20.30.40")
        .replace(
            "<sip:caller@[2001:db8::1]>",
            "<sip:caller@10.20.30.40:4321>",
        )
        .replace("[2001:db8::1]", "10.20.30.40")
        .replace("[2001:db8::2]", "10.0.0.5")
        .replace(
            &format!("Content-Length: {}", body(&six)),
            &format!("Content-Length: {}", body(&text)),
        );
    assert_eq!(text, expected);
    let far = (ip("::ffff:192.0.2.8"), 4568);
    let answer = Response {
        remote: Some(far),
        ..answered()
    };
    let out = call.observe(START, Event::Response(answer)).unwrap();
    assert!(out
        .iter()
        .any(|i| matches!(i, Intent::StartMedia { remote, .. } if *remote == far)));
    for (session, remote) in [(four(), endpoint()), (session(), far)] {
        let (mut call, _) = invite(session);
        let answer = Response {
            remote: Some(remote),
            ..answered()
        };
        let out = call.observe(START, Event::Response(answer)).unwrap();
        assert!(!out.iter().any(|i| matches!(i, Intent::StartMedia { .. })));
    }
}
