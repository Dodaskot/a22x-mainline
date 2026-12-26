//! Telecom's queue rules for two calls of one line, played against the SIP
//! engine. Every case runs for both SIM slots and checks that at most one call
//! has the audio channel ("two media owners" is a panic in the fixture).
#[path = "support/dialog.rs"]
mod dialog;
mod support;
use a22x_ims_multi::{Binding, DialEvent, Error, Handoff, State};
use a22x_telephony::subscription::Slot;
use dialog::{incoming, primary, sdp};
use support::{config, Fake, OWNER, SECOND};

struct Line {
    owner: Binding,
    group: State,
    io: Fake,
    now: u64,
}

fn lines() -> impl Iterator<Item = Line> {
    Slot::ALL.into_iter().map(|slot| {
        let owner = Binding { slot, ..OWNER };
        let mut group = State::new(owner, config(), 0).unwrap();
        let mut io = Fake::new();
        group.start(owner, 0, primary(), &mut io).unwrap();
        Line {
            owner,
            group,
            io,
            now: 0,
        }
    })
}

/// The confirmed outgoing call which the owner of the INVITE hands over.
fn placed(audio: &str) -> Handoff {
    let common = "From: <sip:a@example.invalid>;tag=n\r\nTo: <sip:d@example.invalid>";
    let head = "Via: SIP/2.0/UDP [2001:db8::1]:5060;branch=z9hG4bKnew\r\nCall-ID: second\r\nCSeq: 1 INVITE\r\n";
    Handoff::Outgoing {
        invite: format!("INVITE sip:d@example.invalid SIP/2.0\r\n{head}{common}\r\n\r\n"),
        answer: format!("SIP/2.0 200 OK\r\n{head}{common};tag=d\r\nContact: <sip:d@example.invalid>\r\n\r\n"),
        ack: format!("ACK sip:d@example.invalid SIP/2.0\r\n{common};tag=d\r\nCall-ID: second\r\nCSeq: 1 ACK\r\n\r\n"),
        local_sdp: sdp(1, 1, "sendrecv"),
        peer_body: sdp(4, 1, audio),
        cseq: 1,
        local_routes: vec![],
        number: String::new(),
        local_identity: "sip:a@example.invalid".into(),
    }
}

impl Line {
    fn command(&mut self, value: &str) {
        self.now += 1;
        self.group
            .command(self.owner, self.now, value, &mut self.io)
            .unwrap();
    }
    fn packet(&mut self, text: &str) {
        self.now += 1;
        self.group
            .inbound(self.owner, self.now, text, &mut self.io)
            .unwrap();
    }
    fn dial(&mut self) {
        self.now += 1;
        self.group.dial(self.owner, self.now, &mut self.io).unwrap();
    }
    fn progress(&mut self, event: DialEvent) {
        self.now += 1;
        self.group
            .dial_event(self.owner, self.now, event, &mut self.io)
            .unwrap();
    }
    fn elapse(&mut self) {
        self.now = self.group.deadline_ns().unwrap().max(self.now);
        self.group.tick(self.owner, self.now, &mut self.io).unwrap();
    }
    fn sent(&self, method: &str) -> Vec<String> {
        self.io
            .events
            .iter()
            .filter(|e| e[0] == "send" && e[1].starts_with(method))
            .map(|e| e[1].clone())
            .collect()
    }
    fn offer(&self, mode: &str) -> String {
        let last = self.sent("INVITE ").pop().expect("a re-INVITE");
        assert!(last.contains(&format!("a={mode}\r\n")), "{last}");
        last
    }
    fn respond(&mut self, status: u16, body: &str) {
        let request = self.sent("INVITE ").pop().unwrap();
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
        msg.push_str(&format!("Contact: <sip:b@example.invalid>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
        self.packet(&msg);
    }
    fn lines(&mut self) -> Vec<String> {
        let found = self
            .io
            .events
            .iter()
            .filter(|e| e[0] == "line")
            .map(|e| e[1].strip_prefix("multi ").unwrap().to_owned())
            .collect();
        self.io.events.retain(|e| e[0] != "line");
        found
    }
    fn count(&self, kind: &str) -> usize {
        self.io.events.iter().filter(|e| e[0] == kind).count()
    }
    /// Forget the traffic so far. Counters then belong to the next action.
    fn clear(&mut self) {
        self.io.events.clear();
    }
    fn bye(&mut self, call: &str, tags: (&str, &str)) {
        self.packet(&format!("BYE sip:a@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::2]:5060;branch=z9hG4bKbye{call}\r\nCall-ID: {call}\r\nCSeq: 90 BYE\r\nFrom: <sip:x@example.invalid>;tag={}\r\nTo: <sip:a@example.invalid>;tag={}\r\n\r\n", tags.1, tags.0));
    }
    fn waiting_tag(&self) -> String {
        let ringing = self
            .io
            .events
            .iter()
            .find(|e| e[0] == "answer" && e[1].starts_with("SIP/2.0 180 "))
            .unwrap();
        let to = ringing[1].lines().find(|l| l.starts_with("To:")).unwrap();
        to.rsplit("tag=").next().unwrap().to_owned()
    }
    fn ack(&mut self, tag: &str) {
        self.packet(&format!("ACK sip:a@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::3]:5060;branch=z9hG4bKack\r\nCall-ID: other\r\nCSeq: 8 ACK\r\nFrom: <sip:0000@example.invalid>;tag=c\r\nTo: <sip:a@example.invalid>;tag={tag}\r\n\r\n"));
    }
    /// 1-1 held, 2-2 answered and in conversation.
    fn answered_second(&mut self) -> String {
        self.packet(&incoming(""));
        let tag = self.waiting_tag();
        self.command("accept 2-2");
        self.offer("sendonly");
        self.respond(200, &sdp(2, 2, "recvonly"));
        self.ack(&tag);
        assert_eq!(
            self.lines(),
            ["1-1 active", "2-2 waiting 0000", "1-1 held", "2-2 active"]
        );
        assert!(self.io.playing);
        self.clear();
        tag
    }
    /// 1-1 held and the place 2-2 reserved for a placed second call.
    fn dialing(&mut self) {
        self.dial();
        self.offer("sendonly");
        assert!(!self.group.take_dial(), "INVITE before the hold");
        self.respond(200, &sdp(2, 2, "recvonly"));
        assert_eq!(self.lines(), ["1-1 active", "2-2 dialing", "1-1 held"]);
        assert!(!self.io.playing);
        assert!(self.group.take_dial() && !self.group.take_dial());
        self.clear();
    }
    /// The one automatic return to 1-1 and its audio.
    fn returned(&mut self, version: u64) {
        assert_eq!(self.sent("INVITE ").len(), 1);
        self.offer("sendrecv");
        self.respond(200, &sdp(2, version, "sendrecv"));
        assert_eq!(self.count("acquire"), 1);
        assert!(self.io.playing);
    }
}

// QUEUE-03, QUEUE-08: the hold is confirmed before the second call gets audio.
#[test]
fn accept_waits_for_the_confirmed_hold() {
    for mut l in lines() {
        l.packet(&incoming(""));
        l.command("accept 2-2");
        assert_eq!((l.count("release"), l.count("acquire")), (0, 0));
        assert!(!l
            .io
            .events
            .iter()
            .any(|e| e[1..].iter().any(|s| s.starts_with("SIP/2.0 200 "))));
        l.command("accept 2-2");
        assert_eq!(l.sent("INVITE ").len(), 1, "a second tap repeats nothing");
        l.respond(200, &sdp(2, 2, "recvonly"));
        assert_eq!((l.count("release"), l.count("acquire")), (1, 1));
        l.group.stop(l.owner, l.now, &mut l.io).unwrap();
    }
}

// QUEUE-12: a refused hold leaves the first call talking and the second waiting.
#[test]
fn a_refused_hold_keeps_the_conversation() {
    for mut l in lines() {
        l.packet(&incoming(""));
        l.command("accept 2-2");
        l.respond(488, "");
        let lines = l.lines();
        assert_eq!(lines.last().unwrap(), "2-2 failed hold");
        assert_eq!((l.count("release"), l.count("acquire")), (0, 0));
        assert!(l.io.playing && l.group.active());
        l.command("drop 2-2");
        assert_eq!(l.lines(), ["2-2 ended busy"]);
        assert!(l.io.playing && l.sent("BYE ").is_empty());
    }
}

// QUEUE-12: glare (491) is repeated once, a silent network ends only the peer.
#[test]
fn glare_retries_once_and_silence_ends_only_that_dialog() {
    for mut l in lines() {
        l.command("hold 1-1");
        l.respond(491, "");
        assert_eq!(l.sent("INVITE ").len(), 1);
        l.elapse();
        assert_eq!(l.sent("INVITE ").len(), 2);
        l.respond(491, "");
        assert_eq!(l.lines(), ["1-1 active", "1-1 failed hold"]);
        assert!(l.io.playing && l.group.active());

        l.clear();
        l.packet(&incoming(""));
        l.command("accept 2-2");
        l.lines();
        while !l.lines().iter().any(|s| s == "1-1 ended failed-dialog") {
            assert!(l.now < 40 * SECOND);
            l.elapse();
        }
        // The caller the user already accepted is connected, not asked again.
        assert_eq!((l.count("release"), l.count("acquire")), (1, 1));
        assert!(l.io.playing && l.group.active());
    }
}

// QUEUE-12, QUEUE-19: the first call hangs up while it is being put on hold.
#[test]
fn a_simultaneous_bye_connects_the_accepted_caller() {
    for mut l in lines() {
        l.packet(&incoming(""));
        let tag = l.waiting_tag();
        l.command("accept 2-2");
        l.lines();
        l.bye("first", ("a", "b"));
        assert_eq!(l.lines(), ["1-1 ended remote"]);
        assert_eq!((l.count("release"), l.count("acquire")), (1, 1));
        l.ack(&tag);
        assert_eq!(l.lines(), ["2-2 active"]);
        // The late answer of the abandoned hold is only acknowledged.
        l.respond(200, &sdp(2, 2, "recvonly"));
        assert!(l.lines().is_empty() && l.io.playing);
    }
}

// QUEUE-05: only the waiting caller is refused.
#[test]
fn refusing_the_waiting_caller_changes_nothing_else() {
    for mut l in lines() {
        for held in [false, true] {
            if held {
                l.command("hold 1-1");
                l.respond(200, &sdp(2, 2, "recvonly"));
            }
            l.clear();
            let key = if held { "2-3" } else { "2-2" };
            let invite = incoming("")
                .replace("other", key)
                .replace("z9hG4bKin", &format!("z9hG4bK{key}"));
            l.packet(&invite);
            l.command(&format!("drop {key}"));
            l.command(&format!("drop {key}"));
            assert_eq!(
                l.lines(),
                [format!("{key} waiting 0000"), format!("{key} ended busy")]
            );
            assert_eq!((l.count("release"), l.count("acquire")), (0, 0));
            assert!(l.sent("INVITE ").is_empty() && l.sent("BYE ").is_empty());
            assert_eq!(l.io.playing, !held);
        }
    }
}

// QUEUE-04: with only a held call the caller is answered without another hold.
#[test]
fn answering_next_to_a_held_call_never_repeats_the_hold() {
    for mut l in lines() {
        l.command("hold 1-1");
        l.respond(200, &sdp(2, 2, "recvonly"));
        l.clear();
        l.packet(&incoming(""));
        let tag = l.waiting_tag();
        l.command("accept 2-2");
        l.ack(&tag);
        assert_eq!(l.lines(), ["2-2 waiting 0000", "2-2 active"]);
        assert!(l.sent("INVITE ").is_empty() && l.sent("BYE ").is_empty());
        assert_eq!((l.count("release"), l.count("acquire")), (0, 1));
        // QUEUE-09 also after a manual hold: hanging up returns to it.
        l.clear();
        l.command("drop 2-2");
        l.returned(3);
        assert_eq!(l.lines(), ["2-2 ended local", "1-1 active"]);
    }
}

// QUEUE-09, QUEUE-27: a local end returns once, whatever else is reported.
#[test]
fn a_local_end_returns_to_the_held_call_exactly_once() {
    for mut l in lines() {
        let tag = l.answered_second();
        l.command("drop 2-2");
        assert_eq!(l.lines(), ["2-2 ended local"]);
        assert_eq!((l.count("release"), l.sent("BYE ").len()), (1, 1));
        // A crossed BYE of the released call, a second tap and a user who
        // asks for the return meanwhile do not start another one.
        l.bye("other", (&tag, "c"));
        l.command("drop 2-2");
        l.command("accept 1-1");
        assert_eq!(l.lines(), ["1-1 failed pending"]);
        l.returned(3);
        assert_eq!(l.lines(), ["1-1 active"]);
        l.command("drop 1-1");
        assert_eq!(l.lines(), ["1-1 ended local", "done"]);
        assert!(!l.io.playing && !l.group.active());
    }
}

// QUEUE-10: a remote end leaves the return to the user, unless the owner has
// no control for it.
#[test]
fn a_remote_end_returns_only_without_a_resume_control() {
    for automatic in [false, true] {
        for mut l in lines() {
            l.group.return_after_remote(automatic);
            let tag = l.answered_second();
            l.bye("other", (&tag, "c"));
            assert_eq!(l.sent("INVITE ").len(), usize::from(automatic));
            assert!(!l.io.playing && l.group.active());
            if !automatic {
                assert_eq!(l.lines(), ["2-2 ended remote", "1-1 held kept"]);
                l.command("accept 1-1");
            } else {
                assert_eq!(l.lines(), ["2-2 ended remote"]);
            }
            l.returned(3);
            assert_eq!(l.lines(), ["1-1 active"]);
        }
    }
}

// QUEUE-10: the network ends the conversation (RFC 5057, 481 to our request).
#[test]
fn a_lost_dialog_keeps_the_held_call_for_the_user() {
    for mut l in lines() {
        l.answered_second();
        let mut guard = 0;
        while l
            .sent("OPTIONS ")
            .iter()
            .all(|p| !p.contains("Call-ID: other"))
        {
            guard += 1;
            assert!(guard < 50);
            l.elapse();
        }
        let probe = l
            .sent("OPTIONS ")
            .into_iter()
            .find(|p| p.contains("Call-ID: other"))
            .unwrap();
        let mut answer = String::from("SIP/2.0 481 Gone\r\n");
        for line in probe.lines().filter(|s| {
            ["Via:", "From:", "To:", "Call-ID:", "CSeq:"]
                .iter()
                .any(|n| s.starts_with(n))
        }) {
            answer.push_str(line);
            answer.push_str("\r\n");
        }
        answer.push_str("Content-Length: 0\r\n\r\n");
        l.packet(&answer);
        assert_eq!(l.lines(), ["2-2 ended failed-dialog", "1-1 held kept"]);
        assert!(l.sent("INVITE ").is_empty() && !l.io.playing);
        l.command("accept 1-1");
        l.returned(3);
    }
}

// QUEUE-07, QUEUE-08: swap back and forth, one owner of the audio throughout.
#[test]
fn swapping_moves_the_audio_after_each_confirmed_hold() {
    for mut l in lines() {
        l.answered_second();
        l.command("accept 1-1");
        l.command("accept 1-1");
        assert_eq!(l.lines(), ["1-1 failed pending"]);
        let hold = l.offer("sendonly");
        assert!(hold.contains("Call-ID: other"));
        assert_eq!((l.count("release"), l.count("acquire")), (0, 0));
        l.respond(200, &sdp(3, 2, "recvonly"));
        assert_eq!(l.lines(), ["2-2 held"]);
        assert_eq!((l.count("release"), l.count("acquire")), (1, 0));
        assert!(l.offer("sendrecv").contains("Call-ID: first"));
        l.respond(200, &sdp(2, 3, "sendrecv"));
        assert_eq!(l.lines(), ["1-1 active"]);
        assert_eq!((l.count("release"), l.count("acquire")), (1, 1));
        // The target vanished: a late command for it has no effect.
        l.bye("other", ("unknown", "c"));
        l.command("accept 2-9");
        assert!(l.lines().is_empty() && l.io.playing);
    }
}

// QUEUE-06: a caller who arrives between the button and the command wins.
#[test]
fn a_hold_is_stale_once_a_caller_waits() {
    for mut l in lines() {
        l.packet(&incoming(""));
        l.command("hold 1-1");
        assert_eq!(
            l.lines(),
            ["1-1 active", "2-2 waiting 0000", "1-1 failed pending"]
        );
        assert!(l.sent("INVITE ").is_empty() && l.io.playing);
    }
}

// QUEUE-07: the return is refused. The call stays held, the user can retry.
#[test]
fn a_refused_return_keeps_the_call_held() {
    for mut l in lines() {
        l.command("hold 1-1");
        l.respond(200, &sdp(2, 2, "recvonly"));
        l.lines();
        l.command("accept 1-1");
        l.respond(500, "");
        assert_eq!(l.lines(), ["1-1 failed resume"]);
        assert!(l.group.active() && l.sent("BYE ").is_empty() && !l.io.playing);
        l.clear();
        l.command("accept 1-1");
        l.returned(3);
    }
}

// IMS-12: a second offer that insists on preconditions is refused as such.
#[test]
fn an_unsupported_precondition_refuses_only_the_second_call() {
    for mut l in lines() {
        l.packet(&incoming("Require: precondition, 100rel\r\n"));
        assert!(l
            .io
            .events
            .iter()
            .any(|e| e[0] == "answer" && e[1].starts_with("SIP/2.0 580 ")));
        assert_eq!(l.lines(), ["1-1 active"]);
        assert!(l.io.playing && l.sent("INVITE ").is_empty());
        // The user's own refusal of an ordinary caller is a 486 instead.
        l.packet(
            &incoming("")
                .replace("Call-ID: other", "Call-ID: plain")
                .replace("z9hG4bKin", "z9hG4bKp"),
        );
        l.command("drop 2-2");
        assert_eq!(l.lines(), ["2-2 waiting 0000", "2-2 ended busy"]);
        assert!(l
            .io
            .events
            .iter()
            .any(|e| e[0] == "answer" && e[1].starts_with("SIP/2.0 486 ")));
    }
}

// The other side may hold the call by itself, before or during our own hold.
#[test]
fn the_remote_hold_never_ends_the_call() {
    for mut l in lines() {
        l.lines();
        for (seq, mode, mirrored) in [
            (5, "sendonly", "recvonly"),
            (6, "inactive", "inactive"),
            (7, "recvonly", "sendonly"),
            (8, "sendrecv", "sendrecv"),
        ] {
            l.clear();
            let body = sdp(2, seq, mode);
            l.packet(&format!("INVITE sip:a@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::2]:5060;branch=z9hG4bKr{seq}\r\nCall-ID: first\r\nCSeq: {seq} INVITE\r\nFrom: <sip:b@example.invalid>;tag=b\r\nTo: <sip:a@example.invalid>;tag=a\r\nContact: <sip:b@example.invalid>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
            let reply = l.io.events.iter().find(|e| e[0] == "answer").unwrap()[1].clone();
            assert!(reply.starts_with("SIP/2.0 200 "), "{mode}: {reply}");
            assert!(
                reply.contains(&format!("a={mirrored}\r\n")),
                "{mode}: {reply}"
            );
            l.packet(&format!("ACK sip:a@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::2]:5060;branch=z9hG4bKa{seq}\r\nCall-ID: first\r\nCSeq: {seq} ACK\r\nFrom: <sip:b@example.invalid>;tag=b\r\nTo: <sip:a@example.invalid>;tag=a\r\n\r\n"));
            assert_eq!((l.count("release"), l.count("acquire")), (0, 0));
            assert!(l.io.playing);
            // AUDIO-11: only a change of the other side's own hold is news.
            let news: &[&str] = match seq {
                5 => &["1-1 active held-by-peer"],
                7 => &["1-1 active resumed-by-peer"],
                _ => &[],
            };
            assert_eq!(l.lines(), news, "{mode}");
        }
        // Our return is answered while the other side holds: still connected.
        l.command("hold 1-1");
        l.respond(200, &sdp(2, 9, "inactive"));
        l.command("accept 1-1");
        l.respond(200, &sdp(2, 10, "sendonly"));
        assert_eq!(l.lines(), ["1-1 held manual", "1-1 active held-by-peer"]);
        assert!(l.io.playing && l.sent("BYE ").is_empty());
    }
}

// After music from the network the peer returns with another media address.
#[test]
fn a_moved_stream_gets_a_new_channel_once() {
    for mut l in lines() {
        for (seq, port, starts) in [(5, 6000, 0), (6, 7000, 1), (7, 7000, 0)] {
            l.clear();
            let body = sdp(2, seq, "sendrecv").replace("m=audio 6000", &format!("m=audio {port}"));
            l.packet(&format!("UPDATE sip:a@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::2]:5060;branch=z9hG4bKu{seq}\r\nCall-ID: first\r\nCSeq: {seq} UPDATE\r\nFrom: <sip:b@example.invalid>;tag=b\r\nTo: <sip:a@example.invalid>;tag=a\r\nContact: <sip:b@example.invalid>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
            assert_eq!((l.count("release"), l.count("acquire")), (starts, starts));
            assert!(l.io.playing && l.group.active());
        }
    }
}

// DIAL-12: hold first, then INVITE. The new call is a normal leg afterwards.
#[test]
fn a_second_call_is_placed_after_the_hold_and_joins_the_group() {
    for mut l in lines() {
        l.dialing();
        l.progress(DialEvent::Alerting);
        // QUEUE-22: nothing else fits while the call is being set up.
        l.dial();
        l.packet(&incoming(""));
        l.command("accept 1-1");
        assert_eq!(
            l.lines(),
            ["2-2 alerting", "refused busy", "1-1 failed pending"]
        );
        assert!(l
            .io
            .events
            .iter()
            .any(|e| e[0] == "answer" && e[1].starts_with("SIP/2.0 486 ")));
        l.io.playing = true; // the outgoing engine started this channel
        l.progress(DialEvent::Connected(placed("sendrecv")));
        assert_eq!(l.lines(), ["2-2 active"]);
        assert_eq!((l.count("release"), l.count("acquire")), (0, 0));
        l.clear();
        l.command("accept 1-1");
        l.respond(200, &sdp(4, 2, "recvonly"));
        l.respond(200, &sdp(2, 3, "sendrecv"));
        assert_eq!(l.lines(), ["2-2 held", "1-1 active"]);
        assert_eq!((l.count("release"), l.count("acquire")), (1, 1));
    }
}

// QUEUE-11, QUEUE-26: no answer, a refusal or a cancel returns once.
#[test]
fn an_unconnected_second_call_returns_to_the_first() {
    for cause in ["busy", "declined", "failed:503", "unavailable", "local"] {
        for mut l in lines() {
            l.dialing();
            if cause == "local" {
                l.command("drop 2-2");
                assert!(l.group.take_dial_cancel() && !l.group.take_dial_cancel());
                assert!(l.lines().is_empty() && l.sent("INVITE ").is_empty());
            }
            l.progress(DialEvent::Ended(cause.into()));
            assert_eq!(l.lines(), [format!("2-2 ended {cause}")]);
            l.returned(3);
            assert_eq!(l.lines(), ["1-1 active"]);
            assert_eq!(
                l.group
                    .dial_event(l.owner, l.now, DialEvent::Alerting, &mut l.io),
                Err(Error::Stale)
            );
        }
    }
}

// QUEUE-26: cancelled before the hold was confirmed. No INVITE ever leaves.
#[test]
fn a_cancel_before_the_hold_places_no_call() {
    for mut l in lines() {
        l.dial();
        l.command("drop 2-2");
        assert_eq!(l.lines(), ["1-1 active", "2-2 dialing", "2-2 ended local"]);
        l.respond(200, &sdp(2, 2, "recvonly"));
        assert!(!l.group.take_dial());
        assert_eq!(l.lines(), ["1-1 held"]);
        l.clear_requests_but_last();
        l.returned(3);
        assert_eq!(l.lines(), ["1-1 active"]);
    }
}

// DIAL-12: a refused hold blocks the dial and changes nothing else.
#[test]
fn a_refused_hold_blocks_the_second_call() {
    for mut l in lines() {
        l.dial();
        l.respond(403, "");
        assert_eq!(
            l.lines(),
            ["1-1 active", "2-2 dialing", "2-2 ended failed:hold"]
        );
        assert!(!l.group.take_dial() && l.io.playing);
        assert_eq!(l.count("release"), 0);
    }
}

// The first call ends while the second is set up: the new call goes on alone.
#[test]
fn the_new_call_survives_the_end_of_the_first() {
    for before_hold in [true, false] {
        for mut l in lines() {
            if before_hold {
                l.dial();
                l.lines();
                l.bye("first", ("a", "b"));
                assert!(l.group.take_dial());
            } else {
                l.dialing();
                l.bye("first", ("a", "b"));
            }
            assert_eq!(l.lines(), ["1-1 ended remote"]);
            assert!(l.group.active() && !l.io.playing);
            l.io.playing = true;
            l.progress(DialEvent::Connected(placed("sendrecv")));
            assert_eq!(l.lines(), ["2-2 active"]);
            l.command("drop-all");
            assert_eq!(l.lines(), ["2-2 ended local", "done"]);
            assert!(!l.io.playing);
        }
    }
}

// Every end releases the channel once and reports the end once.
#[test]
fn ending_everything_during_a_second_dial_is_complete() {
    for lost in [false, true] {
        for mut l in lines() {
            l.dialing();
            if lost {
                l.group.session_lost(l.owner, l.now, &mut l.io).unwrap();
                assert_eq!(
                    l.lines(),
                    [
                        "2-2 ended failed-session",
                        "1-1 ended failed-session",
                        "done"
                    ]
                );
            } else {
                l.command("drop-all");
                assert_eq!(l.lines(), ["1-1 ended local"]);
                assert!(l.group.active() && l.group.take_dial_cancel());
                l.progress(DialEvent::Ended("local".into()));
                assert_eq!(l.lines(), ["2-2 ended local", "done"]);
                assert!(l.sent("INVITE ").is_empty());
            }
            assert!(!l.group.active() && !l.io.playing);
            assert_eq!(l.count("clear"), 1);
        }
    }
}

// A handoff the group cannot use stays with the owner of the INVITE.
#[test]
fn an_unusable_new_call_is_not_adopted() {
    for mut l in lines() {
        l.dialing();
        let refused = l.group.dial_event(
            l.owner,
            l.now,
            DialEvent::Connected(placed("sendonly")),
            &mut l.io,
        );
        assert_eq!(refused, Err(Error::Unsupported));
        assert!(l.lines().is_empty() && l.group.active());
        l.progress(DialEvent::Ended("failed:setup".into()));
        l.returned(3);
    }
}

impl Line {
    fn clear_requests_but_last(&mut self) {
        let last = self
            .io
            .events
            .iter()
            .rposition(|e| e[0] == "send" && e[1].starts_with("INVITE "))
            .unwrap();
        let mut index = 0;
        self.io.events.retain(|e| {
            index += 1;
            index > last || !(e[0] == "send" && e[1].starts_with("INVITE "))
        });
    }
}

// The proxy answers to the protected server port, and a request that does not
// fit into a datagram goes over TCP without repetition.
#[test]
fn own_requests_use_the_reachable_port_and_a_fitting_transport() {
    for mut l in lines() {
        l.group.protected_server(5099).unwrap();
        l.command("hold 1-1");
        let hold = l.offer("sendonly");
        assert!(hold.contains("Via: SIP/2.0/UDP [2001:db8::1]:5099;branch="));
        assert!(hold.contains(";rport\r\n"));
        let repeat = l.group.deadline_ns().unwrap();
        assert!(repeat <= l.now + SECOND / 2);
        l.respond(200, &sdp(2, 2, "recvonly"));

        // The peer now has a long contact address: the return needs a stream.
        let long = "x".repeat(900);
        let body = sdp(2, 3, "recvonly");
        l.packet(&format!("UPDATE sip:a@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::2]:5060;branch=z9hG4bKlong\r\nCall-ID: first\r\nCSeq: 5 UPDATE\r\nFrom: <sip:b@example.invalid>;tag=b\r\nTo: <sip:a@example.invalid>;tag=a\r\nContact: <sip:{long}@example.invalid>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
        l.clear();
        l.command("accept 1-1");
        let back = l.offer("sendrecv");
        assert!(back.contains("Via: SIP/2.0/TCP [2001:db8::1]:5099;branch="));
        assert!(!back.contains(";rport"));
        for _ in 0..3 {
            l.now += SECOND;
            let _ = l.group.tick(l.owner, l.now, &mut l.io);
        }
        assert_eq!(l.sent("INVITE ").len(), 1, "no repetition on a stream");
        l.respond(200, &sdp(2, 4, "sendrecv"));
        assert!(l.sent("ACK ").pop().unwrap().contains("SIP/2.0/TCP "));
        assert!(l.io.playing);
    }
}
