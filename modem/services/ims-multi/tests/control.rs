#[path = "support/dialog.rs"]
mod dialog;
mod support;
use a22x_ims_multi::{Binding, Error, Handoff, State};
use a22x_telephony::subscription::Slot;
use dialog::{incoming, primary, sdp};
use support::{config, Fake, OWNER, SECOND};

fn started() -> (State, Fake) {
    let mut state = State::new(OWNER, config(), 0).unwrap();
    let mut io = Fake::new();
    state.start(OWNER, 0, primary(), &mut io).unwrap();
    (state, io)
}

fn last_packet(io: &Fake, method: &str) -> String {
    io.events
        .iter()
        .rev()
        .find(|e| e[0] == "send" && e[1].starts_with(method))
        .unwrap()[1]
        .clone()
}

fn response(request: &str, status: u16, body: &str) -> String {
    let mut msg = format!("SIP/2.0 {status} Test\r\n");
    for line in request.lines().take_while(|line| !line.is_empty()) {
        if ["Via:", "From:", "To:", "Call-ID:", "CSeq:"]
            .iter()
            .any(|name| line.starts_with(name))
        {
            msg.push_str(line);
            msg.push_str("\r\n");
        }
    }
    msg.push_str(&format!("Contact: <sip:b@example.invalid>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}",body.len()));
    msg
}

fn has_line(io: &Fake, value: &str) -> bool {
    io.events.iter().any(|e| e[0] == "line" && e[1] == value)
}

fn count(io: &Fake, kind: &str) -> usize {
    io.events.iter().filter(|e| e[0] == kind).count()
}

#[test]
fn expired_waiter_cannot_replace_the_playing_leg_before_a_timer_wakeup() {
    for action in ["replace 2-2", "accept 2-2", "drop 2-2"] {
        let (mut state, mut io) = started();
        state
            .inbound(OWNER, 0, &incoming("Expires: 1\r\n"), &mut io)
            .unwrap();
        assert_eq!(state.deadline_ns(), Some(SECOND));
        io.events.clear();
        state.command(OWNER, SECOND, action, &mut io).unwrap();
        assert_eq!(io.events.len(), 2);
        assert_eq!(io.events[0][0], "answer");
        assert!(io.events[0][1].starts_with("SIP/2.0 480 "));
        assert_eq!(io.events[1], ["line", "multi 2-2 ended unanswered"]);
        assert!(io.playing && state.active());
        assert_eq!(state.serial(), 2);
        state.tick(OWNER, SECOND, &mut io).unwrap();
        assert_eq!(io.events.len(), 2);
        state.stop(OWNER, SECOND, &mut io).unwrap();
        assert_eq!(count(&io, "release"), 1);
        assert_eq!(count(&io, "clear"), 1);
        assert!(has_line(&io, "multi 1-1 ended local"));
    }
}

fn waiting_pair(owner: Binding, reliable: bool) -> (State, Fake) {
    let mut group = State::new(owner, config(), 0).unwrap();
    let mut io = Fake::new();
    group.start(owner, 0, primary(), &mut io).unwrap();
    let extra = if reliable {
        "Require: 100rel\r\nPrivacy: id\r\n"
    } else {
        "Privacy: id\r\n"
    };
    group.inbound(owner, 1, &incoming(extra), &mut io).unwrap();
    assert!(has_line(&io, "multi 2-2 waiting"));
    (group, io)
}

fn primary_bye(group: &mut State, owner: Binding, io: &mut Fake) {
    let bye = concat!(
        "BYE sip:a@example.invalid SIP/2.0\r\n",
        "Via: SIP/2.0/UDP [2001:db8::2]:5060;branch=z9hG4bKbye\r\n",
        "Call-ID: first\r\nCSeq: 4 BYE\r\n",
        "From: <sip:b@example.invalid>;tag=b\r\n",
        "To: <sip:a@example.invalid>;tag=a\r\n\r\n"
    );
    group.inbound(owner, 3, bye, io).unwrap();
    assert!(has_line(io, "multi 1-1 ended remote"));
    assert!(!io.playing);
}

// Acknowledge the actual reliable ringing response of the synthetic peer.
fn ringing_prack(io: &Fake) -> String {
    let provisional = &io
        .events
        .iter()
        .find(|e| e[0] == "answer" && e[1].starts_with("SIP/2.0 180 "))
        .unwrap()[1];
    let field = |key: &str| provisional.lines().find(|s| s.starts_with(key)).unwrap();
    let from = field("From:");
    let to = field("To:");
    let rseq = field("RSeq:").trim_start_matches("RSeq:").trim();
    format!("PRACK sip:a@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::3]:5060;branch=z9hG4bKprack\r\nCall-ID: other\r\nCSeq: 9 PRACK\r\n{from}\r\n{to}\r\nRAck: {rseq} 8 INVITE\r\n\r\n")
}

#[test]
fn replace_never_becomes_an_answer_or_a_resume_without_an_active_peer() {
    for slot in Slot::ALL {
        let owner = Binding { slot, ..OWNER };
        for held in [false, true] {
            let (mut group, mut io) = if held {
                let mut group = State::new(owner, config(), 0).unwrap();
                let mut io = Fake::new();
                group.start(owner, 0, primary(), &mut io).unwrap();
                group.command(owner, 1, "hold 1-1", &mut io).unwrap();
                let answer = response(&last_packet(&io, "INVITE"), 200, &sdp(2, 2, "inactive"));
                group.inbound(owner, 2, &answer, &mut io).unwrap();
                assert!(has_line(&io, "multi 1-1 held manual"));
                (group, io)
            } else {
                let (mut group, mut io) = waiting_pair(owner, false);
                primary_bye(&mut group, owner, &mut io);
                (group, io)
            };
            let key = if held { "1-1" } else { "2-2" };
            io.events.clear();
            group
                .command(owner, 4, &format!("replace {key}"), &mut io)
                .unwrap();
            assert_eq!(count(&io, "acquire") + count(&io, "send"), 0);
            assert!(has_line(&io, &format!("multi {key} failed state")));
            assert_eq!(io.events.len(), 1);
            assert!(!io.playing && group.active());
            group
                .command(owner, 5, &format!("accept {key}"), &mut io)
                .unwrap();
            assert_eq!(count(&io, if held { "send" } else { "acquire" }), 1);
        }
    }
}

#[test]
fn losing_the_active_peer_cancels_only_the_deferred_replace() {
    for slot in Slot::ALL {
        let owner = Binding { slot, ..OWNER };
        for replace in [true, false] {
            let (mut group, mut io) = waiting_pair(owner, true);
            let prack = ringing_prack(&io);
            io.events.clear();
            group
                .command(
                    owner,
                    2,
                    if replace { "replace 2-2" } else { "accept 2-2" },
                    &mut io,
                )
                .unwrap();
            assert!(io.events.is_empty());
            primary_bye(&mut group, owner, &mut io);
            let interrupted = has_line(&io, "multi 2-2 failed interrupted");
            io.events.clear();
            group.inbound(owner, 4, &prack, &mut io).unwrap();
            assert!(io.events.iter().any(|e| e[0] == "answer"
                && e[1].starts_with("SIP/2.0 200 ")
                && e[1].contains("9 PRACK")));
            assert_eq!(count(&io, "acquire"), usize::from(!replace));
            assert_eq!(interrupted, replace);
            assert_eq!(count(&io, "send"), 0);
            assert_eq!(count(&io, "line"), 0);
            if replace {
                assert_eq!(count(&io, "answer"), 1);
                group.inbound(owner, 5, &prack, &mut io).unwrap();
                assert!(!io.playing);
                group.command(owner, 6, "accept 2-2", &mut io).unwrap();
            }
            assert!(io.playing && group.active());
            assert_eq!(count(&io, "acquire"), 1);
        }
    }
}

#[test]
fn reliable_replace_with_the_same_active_peer_still_releases_exactly_once() {
    for slot in Slot::ALL {
        let owner = Binding { slot, ..OWNER };
        let (mut group, mut io) = waiting_pair(owner, true);
        let prack = ringing_prack(&io);
        io.events.clear();
        group.command(owner, 2, "replace 2-2", &mut io).unwrap();
        assert!(io.events.is_empty());
        group.inbound(owner, 3, &prack, &mut io).unwrap();
        group.inbound(owner, 4, &prack, &mut io).unwrap();
        assert!(has_line(&io, "multi 1-1 ended local"));
        assert_eq!(count(&io, "release"), 1);
        assert_eq!(count(&io, "send"), 1);
        assert_eq!(count(&io, "acquire"), 1);
        assert!(io.playing && group.active());
    }
}

#[test]
fn replace_cannot_answer_a_waiter_while_the_only_peer_is_manually_held() {
    for slot in Slot::ALL {
        let owner = Binding { slot, ..OWNER };
        let mut group = State::new(owner, config(), 0).unwrap();
        let mut io = Fake::new();
        group.start(owner, 0, primary(), &mut io).unwrap();
        group.command(owner, 1, "hold 1-1", &mut io).unwrap();
        let answer = response(&last_packet(&io, "INVITE"), 200, &sdp(2, 2, "inactive"));
        group.inbound(owner, 2, &answer, &mut io).unwrap();
        group
            .inbound(owner, 3, &incoming("Privacy: id\r\n"), &mut io)
            .unwrap();
        assert!(has_line(&io, "multi 2-2 waiting"));
        io.events.clear();
        group.command(owner, 4, "replace 2-2", &mut io).unwrap();
        assert_eq!(count(&io, "acquire"), 0);
        assert!(has_line(&io, "multi 2-2 failed state"));
        assert_eq!(io.events.len(), 1);
        group.command(owner, 5, "accept 2-2", &mut io).unwrap();
        assert!(io.playing);
        assert_eq!(count(&io, "send"), 0);
        assert!(!has_line(&io, "multi 1-1 ended local"));
    }
}

#[test]
fn final_response_at_deadline_cannot_commit_an_expired_offer() {
    for late in [false, true] {
        let (mut state, mut io) = started();
        state.command(OWNER, 0, "hold 1-1", &mut io).unwrap();
        let request = last_packet(&io, "INVITE");
        state
            .inbound(OWNER, 1, &response(&request, 100, ""), &mut io)
            .unwrap();
        let due = state.deadline_ns().unwrap();
        assert_eq!(due, 32 * SECOND);
        let answer = response(&request, 200, &sdp(2, 2, "recvonly"));
        io.events.clear();
        state
            .inbound(OWNER, due - u64::from(!late), &answer, &mut io)
            .unwrap();
        assert_eq!(state.active(), !late);
        assert_eq!(count(&io, "release"), 1);
        assert_eq!(count(&io, "send"), 1);
        assert_eq!(count(&io, "clear"), usize::from(late));
        assert_eq!(has_line(&io, "multi 1-1 held manual"), !late);
        assert_eq!(has_line(&io, "multi 1-1 ended failed-dialog"), late);
        assert!(io.events[0][1].starts_with(if late { "BYE " } else { "ACK " }));
        if late {
            assert_eq!(io.events.last().unwrap(), &["line", "multi done"]);
            assert_eq!(state.deadline_ns(), None);
        }
    }
}

#[test]
fn ambiguous_timer_write_ends_the_turn_before_a_queued_command() {
    let (mut state, mut io) = started();
    state.command(OWNER, 0, "hold 1-1", &mut io).unwrap();
    let original = last_packet(&io, "INVITE");
    io.events.clear();
    io.fail = "unknown".into();
    assert_eq!(
        state.command(OWNER, SECOND / 2, "drop-all", &mut io),
        Err(Error::Aborted)
    );
    assert_eq!(count(&io, "send"), 1);
    assert_eq!(last_packet(&io, "INVITE"), original);
    assert!(has_line(&io, "multi 1-1 ended failed-transport"));
    assert_eq!(count(&io, "release"), 1);
    assert_eq!(count(&io, "clear"), 1);
    let before = io.events.len();
    assert_eq!(state.stop(OWNER, SECOND, &mut io), Err(Error::Aborted));
    assert_eq!(io.events.len(), before);
}

#[test]
fn separate_bindings_share_no_pending_transactions() {
    let (mut one, mut a) = started();
    let other = Binding {
        slot: Slot::Two,
        ..OWNER
    };
    let mut two = State::new(other, config(), 99).unwrap();
    let mut b = Fake::new();
    two.start(other, 0, primary(), &mut b).unwrap();
    one.command(OWNER, 5, "hold 1-1", &mut a).unwrap();
    assert_eq!(one.deadline_ns(), Some(5 + SECOND / 2));
    // Nothing pending on the other binding but the probe of its answered call.
    assert_eq!(two.deadline_ns(), Some(15 * SECOND));
    assert_eq!(
        two.command(OWNER, 99, "drop 1-100", &mut b),
        Err(Error::Stale)
    );
    assert_eq!(one.stop(other, 9, &mut a), Err(Error::Stale));
    assert_eq!(
        one.tick(
            Binding {
                generation: 2,
                ..OWNER
            },
            99,
            &mut a
        ),
        Err(Error::Stale)
    );
    assert_eq!(one.tick(OWNER, 4, &mut a), Err(Error::Stale));
    two.command(other, 1, "drop 1-100", &mut b).unwrap();
    assert!(one.active() && !two.active());
    assert_eq!(count(&a, "release"), 0);
    assert_eq!(count(&b, "release"), 1);
    one.session_lost(OWNER, 6, &mut a).unwrap();
    assert!(has_line(&a, "multi 1-1 ended failed-session"));
}

#[test]
fn failed_handoff_never_claims_or_releases_primary() {
    let mut state = State::new(OWNER, config(), 12).unwrap();
    let mut io = Fake::new();
    for index in 0..15 {
        let mut bad = primary();
        let Handoff::Outgoing {
            invite,
            answer,
            ack,
            cseq,
            local_routes,
            local_sdp,
            peer_body,
            ..
        } = &mut bad
        else {
            unreachable!()
        };
        match index {
            0 => *answer = answer.replace("tag=b", "tag=a;tag=b"),
            1 => *invite = invite.replace("1 INVITE", "2147483648 INVITE"),
            2 => *answer = answer.replace("200", "486"),
            3 => *answer = answer.replace("Call-ID: first", "Call-ID: wrong"),
            4 => *ack = ack.replace("1 ACK", "2 ACK"),
            5 => *cseq = 0,
            6 => local_routes.push("malformed\r\nBad: field".into()),
            7 => *peer_body = sdp(2, 1, "sendonly"),
            8 => *peer_body = peer_body.replace("2001:db8::2", "::ffff:192.0.2.1"),
            9 => *local_sdp = local_sdp.replace("RTP/AVP", "RTP/SAVP"),
            10 => *peer_body = peer_body.replace("AMR/8000", "AMR-WB/16000"),
            11 => *peer_body = peer_body.replace("o=- 2 1 ", "o=- 2 18446744073709551616 "),
            12 => peer_body.push_str("a=rtcp-mux\r\n"),
            13 => peer_body.push_str("a=rtpmap:96 AMR/8000\r\n"),
            14 => peer_body.push_str(&" ".repeat(32768)),
            _ => unreachable!(),
        }
        assert!(state.start(OWNER, 1, bad, &mut io).is_err(), "case {index}");
        assert!(!state.active() && io.events.is_empty());
        assert_eq!(state.serial(), 12);
    }
    state.start(OWNER, 1, primary(), &mut io).unwrap();
    assert_eq!(
        state.start(OWNER, 1, primary(), &mut io),
        Err(Error::InProgress)
    );
    assert!(has_line(&io, "multi 1-13 active"));
    state.stop(OWNER, 2, &mut io).unwrap();
    state.stop(OWNER, 3, &mut io).unwrap();
    assert_eq!(count(&io, "clear"), 1);
    io.playing = true;
    state.start(OWNER, 4, primary(), &mut io).unwrap();
    state.command(OWNER, 5, "drop 1-13", &mut io).unwrap();
    assert!(state.active() && has_line(&io, "multi 1-14 active"));
}

#[test]
fn pending_invite_suppresses_retransmission_on_provisional_only() {
    let (mut state, mut io) = started();
    state.command(OWNER, 0, "hold 1-1", &mut io).unwrap();
    let request = last_packet(&io, "INVITE");
    let provisional = response(&request, 100, "");
    state
        .inbound(
            OWNER,
            1,
            &provisional.replace("z9hG4bK", "z9hG4bKother"),
            &mut io,
        )
        .unwrap();
    state.tick(OWNER, SECOND / 2, &mut io).unwrap();
    assert_eq!(count(&io, "send"), 2);
    assert_eq!(state.deadline_ns(), Some(3 * SECOND / 2));
    state.inbound(OWNER, SECOND, &provisional, &mut io).unwrap();
    assert_eq!(state.deadline_ns(), Some(32 * SECOND));
    state.tick(OWNER, 31 * SECOND, &mut io).unwrap();
    assert_eq!(count(&io, "send"), 2);
    state.tick(OWNER, 32 * SECOND, &mut io).unwrap();
    assert!(has_line(&io, "multi 1-1 ended failed-dialog"));
    assert_eq!(state.deadline_ns(), None);
    assert_eq!(count(&io, "release"), 1);
}

#[test]
fn unknown_dispatch_has_no_automatic_retry_or_redial() {
    let (mut state, mut io) = started();
    io.fail = "unknown".into();
    assert_eq!(
        state.command(OWNER, 0, "hold 1-1", &mut io),
        Err(Error::Aborted)
    );
    assert_eq!(state.deadline_ns(), None);
    assert_eq!(state.tick(OWNER, SECOND, &mut io), Err(Error::WrongState));
    assert_eq!(
        state.start(OWNER, SECOND, primary(), &mut io),
        Err(Error::Aborted)
    );
    assert_eq!(count(&io, "send"), 1);
    assert_eq!(count(&io, "release"), 1);
    assert!(has_line(&io, "multi 1-1 ended failed-transport"));
    assert!(has_line(&io, "multi done"));
}

#[test]
fn unconfirmed_release_fences_waiting_media_and_forbids_reuse() {
    let (mut state, mut io) = started();
    state.inbound(OWNER, 0, &incoming(""), &mut io).unwrap();
    state.command(OWNER, 0, "accept 2-2", &mut io).unwrap();
    let acked = response(&last_packet(&io, "INVITE"), 200, &sdp(2, 2, "recvonly"));
    io.fail = "release".into();
    assert_eq!(
        state.inbound(OWNER, 1, &acked, &mut io),
        Err(Error::Rejected)
    );
    assert!(!state.active() && io.fence);
    assert_eq!(
        state.start(OWNER, 2, primary(), &mut io),
        Err(Error::Aborted)
    );
    assert_eq!(count(&io, "release"), 1);
    assert_eq!(count(&io, "acquire"), 0);
    assert!(has_line(&io, "multi 2-2 ended failed-media"));
}

#[test]
fn failed_release_does_not_duplicate_a_dispatched_bye() {
    let (mut state, mut io) = started();
    io.fail = "release".into();
    assert_eq!(state.legacy_hangup(OWNER, 1, &mut io), Err(Error::Rejected));
    assert_eq!(count(&io, "send"), 1);
    assert!(last_packet(&io, "BYE").starts_with("BYE "));
    assert_eq!(count(&io, "release"), 1);
}

#[test]
fn manual_hold_requires_explicit_resume_and_uses_new_sdp_version() {
    let (mut state, mut io) = started();
    state.command(OWNER, 0, "hold 1-1", &mut io).unwrap();
    let hold = last_packet(&io, "INVITE");
    assert!(hold.contains("o=- 1 2 IN") && hold.contains("a=sendonly"));
    state
        .inbound(
            OWNER,
            1,
            &response(&hold, 200, &sdp(2, 2, "inactive")),
            &mut io,
        )
        .unwrap();
    assert!(!io.playing && has_line(&io, "multi 1-1 held manual"));
    state.tick(OWNER, 33 * SECOND, &mut io).unwrap();
    // The held dialog is probed (its session has no refresher here); the
    // OPTIONS in flight must not hold back the explicit resume below.
    assert!(last_packet(&io, "OPTIONS").starts_with("OPTIONS "));
    assert_eq!(state.deadline_ns(), Some(33 * SECOND + SECOND / 2));
    state
        .command(OWNER, 33 * SECOND, "accept 1-1", &mut io)
        .unwrap();
    let resume = last_packet(&io, "INVITE");
    assert!(resume.contains("o=- 1 3 IN") && resume.contains("a=sendrecv"));
    state
        .inbound(
            OWNER,
            34 * SECOND,
            &response(&resume, 200, &sdp(2, 3, "sendrecv")),
            &mut io,
        )
        .unwrap();
    assert!(io.playing);
    assert_eq!(count(&io, "acquire"), 1);
    assert_eq!(count(&io, "release"), 1);
}

/// O2: the far side takes one codec of our hold, then the network repeats that
/// answer as an offer of its own.
#[test]
fn an_offer_with_fewer_formats_than_our_hold_is_answered_within_it() {
    let formats = "m=audio 6000 RTP/AVP 96 97 98\r\na=rtpmap:96 AMR/8000\r\na=rtpmap:97 AMR-WB/16000\r\na=fmtp:97 octet-align=1\r\na=rtpmap:98 telephone-event/8000\r\n";
    let one = "m=audio 6000 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\n";
    let offer = |body: &str| {
        format!("INVITE sip:local@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::2]:5060;branch=z9hG4bKre\r\nCall-ID: first\r\nCSeq: 1 INVITE\r\nFrom: <sip:b@example.invalid>;tag=b\r\nTo: <sip:a@example.invalid>;tag=a\r\nContact: <sip:b@example.invalid>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}", body.len())
    };
    let answered = |io: &Fake| {
        let last = io.events.iter().rev().find(|e| {
            e.get(1).is_some_and(|text| {
                text.starts_with("SIP/2.0 ") && !text.starts_with("SIP/2.0 100")
            })
        });
        last.unwrap()[1].clone()
    };

    let mut handoff = primary();
    let Handoff::Outgoing { local_sdp, .. } = &mut handoff else {
        panic!()
    };
    *local_sdp = local_sdp.replace(one, formats);
    let mut state = State::new(OWNER, config(), 0).unwrap();
    let mut io = Fake::new();
    state.start(OWNER, 0, handoff, &mut io).unwrap();
    state.command(OWNER, 0, "hold 1-1", &mut io).unwrap();
    let hold = last_packet(&io, "INVITE");
    assert!(hold.contains("RTP/AVP 96 97 98"));
    let taken = sdp(2, 2, "recvonly");
    state
        .inbound(OWNER, 1, &response(&hold, 200, &taken), &mut io)
        .unwrap();
    assert!(has_line(&io, "multi 1-1 held manual"));

    state.inbound(OWNER, 2, &offer(&taken), &mut io).unwrap();
    let reply = answered(&io);
    assert!(reply.starts_with("SIP/2.0 200 "), "{reply}");
    assert!(reply.contains("RTP/AVP 96\r\n") && reply.contains("a=sendonly"));
    assert!(!reply.contains(":97 ") && !reply.contains(":98 "));

    // A codec which was never ours is still refused.
    let (mut state, mut io) = started();
    let other = sdp(2, 2, "sendrecv")
        .replace("AVP 96", "AVP 97")
        .replace(":96 AMR/8000", ":97 AMR-WB/16000");
    state.inbound(OWNER, 1, &offer(&other), &mut io).unwrap();
    assert!(answered(&io).starts_with("SIP/2.0 488 "));
}

#[test]
fn expire_during_media_setup_never_accepts_a_late_offer() {
    let (mut state, mut io) = started();
    state
        .inbound(OWNER, 0, &incoming("Expires: 1\r\n"), &mut io)
        .unwrap();
    state.command(OWNER, 0, "accept 2-2", &mut io).unwrap();
    let held = response(&last_packet(&io, "INVITE"), 200, &sdp(2, 2, "recvonly"));
    io.fail = "advance".into();
    state.inbound(OWNER, 1, &held, &mut io).unwrap();
    assert!(has_line(&io, "multi 2-2 ended unavailable"));
    assert_eq!(count(&io, "acquire"), 1);
    assert_eq!(count(&io, "release"), 2);
    assert!(!io
        .events
        .iter()
        .any(|e| e[0] == "answer" && e[1].starts_with("SIP/2.0 200")));
    assert!(last_packet(&io, "INVITE").contains("a=sendrecv"));
}

#[test]
fn replay_requires_exact_packet_and_expires_at_32_seconds() {
    let (mut state, mut io) = started();
    let offer = incoming("Require: 100rel\r\nPrivacy: id\r\n");
    state.inbound(OWNER, 0, &offer, &mut io).unwrap();
    assert!(has_line(&io, "multi 2-2 waiting"));
    assert_eq!(count(&io, "answer"), 2);
    state
        .inbound(OWNER, 1, &offer.replace("sendrecv", "inactive"), &mut io)
        .unwrap();
    assert_eq!(count(&io, "answer"), 2);
    state.inbound(OWNER, 2, &offer, &mut io).unwrap();
    assert_eq!(count(&io, "answer"), 3);
    state.tick(OWNER, 32 * SECOND, &mut io).unwrap();
    assert!(has_line(&io, "multi 2-2 ended failed-no-prack"));
    state.tick(OWNER, 64 * SECOND, &mut io).unwrap();
    state.inbound(OWNER, 64 * SECOND, &offer, &mut io).unwrap();
    assert!(has_line(&io, "multi 2-3 waiting"));
    assert_eq!(count(&io, "sdp"), 2);
}

#[test]
fn parallel_registration_and_offer_deadlines_are_ordered() {
    let mut first = primary();
    if let Handoff::Outgoing { answer, .. } = &mut first {
        *answer = answer.replace("\r\n\r\n", "\r\nSession-Expires: 90;refresher=uac\r\n\r\n");
    }
    let mut state = State::new(OWNER, config(), 0).unwrap();
    let mut io = Fake::new();
    state.start(OWNER, 0, first, &mut io).unwrap();
    assert_eq!(state.deadline_ns(), Some(45 * SECOND));
    state
        .inbound(OWNER, 30 * SECOND, &incoming("Expires: 20\r\n"), &mut io)
        .unwrap();
    assert_eq!(state.deadline_ns(), Some(45 * SECOND));
    state.tick(OWNER, 45 * SECOND, &mut io).unwrap();
    assert!(last_packet(&io, "UPDATE").contains("Session-Expires: 90;refresher=uac"));
    state
        .command(OWNER, 45 * SECOND, "accept 2-2", &mut io)
        .unwrap();
    assert!(has_line(&io, "multi 2-2 failed session-refresh"));
    state.tick(OWNER, 50 * SECOND, &mut io).unwrap();
    assert!(has_line(&io, "multi 2-2 ended unanswered"));
    state.tick(OWNER, 77 * SECOND, &mut io).unwrap();
    assert!(has_line(&io, "multi 1-1 ended failed-dialog"));
}

#[test]
fn serial_origin_and_cseq_exhaustion_cannot_wrap() {
    let mut exhausted = State::new(OWNER, config(), u64::MAX).unwrap();
    let mut io = Fake::new();
    assert_eq!(
        exhausted.start(OWNER, 0, primary(), &mut io),
        Err(Error::TooMany)
    );
    assert!(io.events.is_empty());
    for origin in [true, false] {
        let mut first = primary();
        if let Handoff::Outgoing {
            local_sdp, cseq, ..
        } = &mut first
        {
            if origin {
                *local_sdp = sdp(1, u64::MAX, "sendrecv");
            } else {
                *cseq = i32::MAX as u32;
            }
        }
        let mut state = State::new(OWNER, config(), 0).unwrap();
        let mut io = Fake::new();
        state.start(OWNER, 0, first, &mut io).unwrap();
        state.command(OWNER, 1, "hold 1-1", &mut io).unwrap();
        assert!(has_line(&io, "multi 1-1 failed offer"));
        assert_eq!(count(&io, "send"), 0);
        assert!(state.active());
        state.session_lost(OWNER, 2, &mut io).unwrap();
    }
}

#[test]
fn reject_invalid_config_and_non_dialog_frames() {
    let mut bad = config();
    bad.server = "test\r\nInjected: invalid".into();
    assert!(matches!(State::new(OWNER, bad, 0), Err(Error::InvalidArgs)));
    assert!(matches!(
        State::new(
            Binding {
                generation: 0,
                ..OWNER
            },
            config(),
            0
        ),
        Err(Error::InvalidArgs)
    ));
    let (mut state, mut io) = started();
    let before = io.events.clone();
    for packet in ["", "BYE x\nCall-ID: first\n", "BYE \0", &"X".repeat(65536)] {
        state.inbound(OWNER, 2, packet, &mut io).unwrap();
        assert_eq!(io.events, before);
    }

    // Like a missing status, a numeric status outside 100..=699 reaches
    // the idle observer once. It must not cause any dialog or media I/O.
    let mut expected = before;
    for frame in ["SIP/2.0 099 fake", "SIP/2.0 700 fake", "SIP/2.0 999 fake"] {
        state.inbound(OWNER, 2, frame, &mut io).unwrap();
        expected.push(vec!["idle".into(), frame.into()]);
        assert_eq!(io.events, expected);
        assert!(state.active() && io.playing);
    }
}

/// Tick until the first probe of the started leg is sent and return it.
fn first_probe(state: &mut State, io: &mut Fake) -> String {
    state.tick(OWNER, 0, io).unwrap();
    assert_eq!(state.deadline_ns(), Some(15 * SECOND));
    state.tick(OWNER, 15 * SECOND - 1, io).unwrap();
    assert_eq!(count(io, "send"), 0);
    state.tick(OWNER, 15 * SECOND, io).unwrap();
    let probe = last_packet(io, "OPTIONS");
    assert!(!probe.contains("Session-Expires") && !probe.contains("Content-Type"));
    probe
}

#[test]
fn a_dialog_the_network_forgot_ends_on_the_probe_481() {
    // Telekom/O2 19.12.2026: the network dropped the dialog ("sipstack Error")
    // and never sent BYE; the call stayed up until a local hangup.
    let (mut state, mut io) = started();
    let probe = first_probe(&mut state, &mut io);
    state
        .inbound(OWNER, 15 * SECOND + 1, &response(&probe, 481, ""), &mut io)
        .unwrap();
    assert!(has_line(&io, "multi 1-1 ended failed-dialog"));
    assert!(!state.active());
}

#[test]
fn any_other_answer_or_silence_keeps_the_call_and_probes_again() {
    for status in [200, 405, 404, 500] {
        let (mut state, mut io) = started();
        let probe = first_probe(&mut state, &mut io);
        state
            .inbound(
                OWNER,
                15 * SECOND + 1,
                &response(&probe, status, ""),
                &mut io,
            )
            .unwrap();
        assert!(state.active(), "status {status}");
        assert_eq!(state.deadline_ns(), Some(30 * SECOND + 1));
        state.tick(OWNER, 30 * SECOND + 1, &mut io).unwrap();
        assert_eq!(
            io.events
                .iter()
                .filter(|e| e[0] == "send" && e[1].starts_with("OPTIONS"))
                .count(),
            2
        );
    }
    // No answer within the transaction lifetime: retried later, never a hangup.
    let (mut state, mut io) = started();
    first_probe(&mut state, &mut io);
    let mut now = 15 * SECOND;
    while now < 15 * SECOND + 33 * SECOND {
        now = state.deadline_ns().unwrap().max(now + 1);
        state.tick(OWNER, now, &mut io).unwrap();
        assert!(state.active());
    }
    assert!(!io
        .events
        .iter()
        .any(|e| e[0] == "line" && e[1].contains("ended")));
    assert!(state
        .deadline_ns()
        .is_some_and(|due| due >= 47 * SECOND + 15 * SECOND - 4 * SECOND));
}
