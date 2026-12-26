//! Two calls of one line become a conference. The test plays the server and
//! both other sides, for both SIM slots. At most one call has the audio.
#[path = "support/dialog.rs"]
mod dialog;
mod support;
use a22x_ims_multi::{Binding, DialEvent, Handoff, State};
use a22x_telephony::subscription::Slot;
use dialog::{incoming, primary, sdp};
use support::{config, Fake, OWNER};

const SERVER: &str = "sip:mmtel@conf-factory.ims.example.invalid";

struct Line {
    owner: Binding,
    group: State,
    io: Fake,
    now: u64,
    requests: u32,
}

/// 1-1 held and 2-2 in conversation on each slot.
fn lines() -> impl Iterator<Item = Line> {
    Slot::ALL.into_iter().map(|slot| {
        let owner = Binding { slot, ..OWNER };
        let mut group = State::new(owner, config(), 0).unwrap();
        let mut io = Fake::new();
        group.start(owner, 0, primary(), &mut io).unwrap();
        let mut l = Line {
            owner,
            group,
            io,
            now: 0,
            requests: 100,
        };
        l.packet(&incoming(""));
        let ringing = l
            .io
            .events
            .iter()
            .find(|e| e[0] == "answer" && e[1].starts_with("SIP/2.0 180 "))
            .unwrap()[1]
            .clone();
        let tag = ringing
            .lines()
            .find(|l| l.starts_with("To:"))
            .and_then(|to| to.rsplit("tag=").next())
            .unwrap()
            .to_owned();
        l.command("accept 2-2");
        l.respond("INVITE ", 200, &sdp(2, 2, "recvonly"));
        l.packet(&format!("ACK sip:a@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::3]:5060;branch=z9hG4bKack\r\nCall-ID: other\r\nCSeq: 8 ACK\r\nFrom: <sip:0000@example.invalid>;tag=c\r\nTo: <sip:a@example.invalid>;tag={tag}\r\n\r\n"));
        l.lines();
        l.io.events.clear();
        l
    })
}

fn server(audio: &str) -> Handoff {
    let common = format!("From: <sip:a@example.invalid>;tag=n\r\nTo: <{SERVER}>");
    let head = "Via: SIP/2.0/UDP [2001:db8::1]:5060;branch=z9hG4bKnew\r\nCall-ID: room\r\nCSeq: 1 INVITE\r\n";
    Handoff::Outgoing {
        invite: format!("INVITE {SERVER} SIP/2.0\r\n{head}{common}\r\n\r\n"),
        answer: format!("SIP/2.0 200 OK\r\n{head}{common};tag=f\r\nContact: <sip:room@example.invalid>;isfocus\r\n\r\n"),
        ack: format!("ACK sip:room@example.invalid SIP/2.0\r\n{common};tag=f\r\nCall-ID: room\r\nCSeq: 1 ACK\r\n\r\n"),
        local_sdp: sdp(1, 1, "sendrecv"),
        peer_body: sdp(4, 1, audio),
        cseq: 1,
        local_routes: vec![],
        number: String::new(),
        local_identity: "sip:a@example.invalid".into(),
    }
}

impl Line {
    fn step(&mut self) -> u64 {
        self.now += 1;
        self.now
    }
    fn command(&mut self, value: &str) {
        let now = self.step();
        let _ = self.group.command(self.owner, now, value, &mut self.io);
    }
    fn packet(&mut self, text: &str) {
        let now = self.step();
        self.group
            .inbound(self.owner, now, text, &mut self.io)
            .unwrap();
    }
    fn progress(&mut self, event: DialEvent) {
        let now = self.step();
        self.group
            .dial_event(self.owner, now, event, &mut self.io)
            .unwrap();
    }
    fn elapse(&mut self) {
        self.now = self.group.deadline_ns().unwrap().max(self.now);
        self.group.tick(self.owner, self.now, &mut self.io).unwrap();
    }
    fn sent(&self, method: &str) -> Vec<String> {
        let events = self.io.events.iter();
        let sent = events.filter(|e| e[0] == "send" && e[1].starts_with(method));
        sent.map(|e| e[1].clone()).collect()
    }
    /// The answer to the last request of this kind.
    fn respond(&mut self, method: &str, status: u16, body: &str) {
        let request = self.sent(method).pop().expect(method);
        let mut msg = format!("SIP/2.0 {status} Test\r\n");
        for line in request.lines().take_while(|line| !line.is_empty()) {
            let same = ["Via:", "From:", "To:", "Call-ID:", "CSeq:"];
            if same.iter().any(|name| line.starts_with(name)) {
                msg.push_str(line);
                msg.push_str("\r\n");
            }
        }
        if !body.is_empty() {
            msg.push_str("Contact: <sip:b@example.invalid>\r\nContent-Type: application/sdp\r\n");
        }
        msg.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
        self.packet(&msg);
    }
    fn server_asks(&mut self, method: &str, extra: &str, body: &str) {
        self.requests += 1;
        let n = self.requests;
        self.packet(&format!("{method} sip:a@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::9]:5060;branch=z9hG4bKroom{n}\r\nCall-ID: room\r\nCSeq: {n} {method}\r\nFrom: <{SERVER}>;tag=f\r\nTo: <sip:a@example.invalid>;tag=n\r\n{extra}Content-Length: {}\r\n\r\n{body}", body.len()));
    }
    fn notify(&mut self, status: &str) {
        self.server_asks(
            "NOTIFY",
            "Event: refer\r\nSubscription-State: active\r\nContent-Type: message/sipfrag\r\n",
            &format!("SIP/2.0 {status}\r\n"),
        );
    }
    fn lines(&mut self) -> Vec<String> {
        let events = self.io.events.iter().filter(|e| e[0] == "line");
        let found = events
            .map(|e| e[1].strip_prefix("multi ").unwrap().to_owned())
            .collect();
        self.io.events.retain(|e| e[0] != "line");
        found
    }
    fn join(&mut self) {
        let now = self.step();
        self.group
            .join(self.owner, now, SERVER, &mut self.io)
            .unwrap();
    }
    /// Both calls on hold and the server answered. 2-2 is asked for first.
    fn called(&mut self) {
        self.join();
        assert!(!self.group.take_dial(), "INVITE before the hold");
        self.respond("INVITE ", 200, &sdp(3, 2, "recvonly"));
        assert_eq!(self.lines(), ["3-3 dialing", "2-2 held"]);
        assert!(!self.io.playing && self.group.take_dial());
        self.io.playing = true;
        self.progress(DialEvent::Connected(server("sendrecv")));
        assert_eq!(self.lines(), ["3-3 active"]);
        let refer = self.refer(1);
        assert!(refer.contains("Call-ID: room\r\n"), "{refer}");
        assert!(refer.contains("Referred-By: <sip:a@example.invalid>\r\n"));
    }
    fn refer(&self, count: usize) -> String {
        let all = self.sent("REFER ");
        assert_eq!(all.len(), count, "requests to the server");
        all.into_iter().last().unwrap()
    }
    /// 2-2 and 1-1 are members.
    fn conference(&mut self) {
        self.called();
        self.respond("REFER ", 202, "");
        self.notify("100 Trying");
        assert!(self.lines().is_empty());
        self.notify("200 OK");
        assert_eq!(self.lines(), ["2-2 joined"]);
        assert_eq!(self.sent("BYE ").len(), 1, "the replaced dialog");
        self.refer(2);
        self.respond("REFER ", 202, "");
        self.notify("200 OK");
        assert_eq!(self.lines(), ["1-1 joined"]);
        assert_eq!((self.group.members(), self.sent("BYE ").len()), (2, 2));
        assert!(self.io.playing);
        self.io.events.clear();
    }
}

// QUEUE-14: the server names each dialog exactly, and nobody is a member
// before its word.
#[test]
fn two_calls_become_one_conversation() {
    for mut l in lines() {
        l.conference();
        // The end of the server is the end of every member.
        l.server_asks("BYE", "", "");
        let ended = l.lines();
        for member in ["1-1", "2-2", "3-3"] {
            assert!(
                ended.contains(&format!("{member} ended remote")),
                "{ended:?}"
            );
        }
        assert!(!l.io.playing && !l.group.active());
    }
}

#[test]
fn the_request_names_the_dialog_of_the_other_side() {
    for mut l in lines() {
        l.called();
        let refer = l.refer(1);
        let to = refer.lines().find(|l| l.starts_with("Refer-To:")).unwrap();
        // The caller's tag first: it is the other side which looks it up.
        assert!(
            to.starts_with(
                "Refer-To: <sip:0000@example.invalid?Replaces=other%3Bto-tag%3Dc%3Bfrom-tag%3D"
            ),
            "{to}"
        );
        assert!(refer.contains("\r\nContact: ") && refer.contains("Require: sec-agree"));
    }
}

// QUEUE-14: the network has no such server. The conversation goes on.
#[test]
fn a_refused_server_returns_to_the_conversation() {
    for mut l in lines() {
        l.join();
        l.respond("INVITE ", 200, &sdp(3, 2, "recvonly"));
        l.lines();
        assert!(l.group.take_dial());
        l.progress(DialEvent::Ended("failed:403".into()));
        assert_eq!(l.lines(), ["3-3 ended failed:403"]);
        let resume = l.sent("INVITE ").pop().unwrap();
        assert!(resume.contains("Call-ID: other") && resume.contains("a=sendrecv"));
        l.respond("INVITE ", 200, &sdp(3, 3, "sendrecv"));
        assert_eq!(l.lines(), ["2-2 active"]);
        assert!(l.io.playing && l.sent("BYE ").is_empty() && l.group.members() == 0);
    }
}

// QUEUE-14: the other side does not allow the hold. No server is called.
#[test]
fn a_refused_hold_calls_no_server() {
    for mut l in lines() {
        l.join();
        l.respond("INVITE ", 488, "");
        assert!(!l.group.take_dial() && l.io.playing);
        assert_eq!(l.lines(), ["3-3 dialing", "3-3 ended failed:hold"]);
        // Nothing of the attempt is left. The calls can still be swapped.
        l.io.events.clear();
        l.command("accept 1-1");
        assert!(l.sent("INVITE ")[0].contains("a=sendonly"));
    }
}

// QUEUE-15: the server may not take the first call. Both stay calls.
#[test]
fn a_refused_first_member_ends_the_attempt_and_no_call() {
    for refusal in ["request", "notify", "silence"] {
        for mut l in lines() {
            l.called();
            match refusal {
                "request" => l.respond("REFER ", 403, ""),
                "notify" => {
                    l.respond("REFER ", 202, "");
                    l.notify("603 Decline");
                }
                _ => {
                    l.respond("REFER ", 202, "");
                    for _ in 0..60 {
                        if !l.sent("BYE ").is_empty() {
                            break;
                        }
                        l.elapse();
                    }
                }
            }
            let lines = l.lines();
            assert!(
                lines.contains(&"2-2 failed join".into()),
                "{refusal} {lines:?}"
            );
            assert!(lines.contains(&"3-3 ended failed-join".into()), "{lines:?}");
            let bye = l.sent("BYE ");
            assert!(
                bye.len() == 1 && bye[0].contains("Call-ID: room"),
                "{bye:?}"
            );
            let resume = l.sent("INVITE ").pop().unwrap();
            assert!(resume.contains("Call-ID: other") && resume.contains("a=sendrecv"));
            l.respond("INVITE ", 200, &sdp(3, 3, "sendrecv"));
            assert_eq!(l.lines(), ["2-2 active"]);
            assert_eq!(l.group.members(), 0);
        }
    }
}

// QUEUE-15: the second invitation is refused. The conference stays as it is.
#[test]
fn a_refused_second_member_changes_nobody_else() {
    for mut l in lines() {
        l.called();
        l.respond("REFER ", 202, "");
        l.notify("200 OK");
        l.lines();
        l.respond("REFER ", 403, "");
        assert_eq!(l.lines(), ["1-1 failed join"]);
        assert!(l.group.members() == 1 && l.io.playing && l.group.active());
        // The call that stayed out is still held and can be taken back.
        l.io.events.clear();
        l.command("accept 1-1");
        assert!(l.sent("INVITE ")[0].contains("Call-ID: room"));
        l.respond("INVITE ", 200, &sdp(4, 2, "recvonly"));
        assert_eq!(l.lines(), ["3-3 held"]);
        assert!(l.sent("INVITE ")[1].contains("Call-ID: first"));
    }
}

// The replaced dialog may end before or after the server's word.
#[test]
fn a_crossed_end_of_the_replaced_dialog_is_no_end_of_the_call() {
    for accepted in [false, true] {
        for refused in [false, true] {
            for mut l in lines() {
                l.called();
                if accepted {
                    l.respond("REFER ", 202, "");
                }
                let to = l.sent("REFER ")[0].clone();
                let ours = to.split("from-tag%3D").nth(1).unwrap();
                let ours = ours.split('>').next().unwrap().to_owned();
                l.packet(&format!("BYE sip:a@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::2]:5060;branch=z9hG4bKbye\r\nCall-ID: other\r\nCSeq: 90 BYE\r\nFrom: <sip:0000@example.invalid>;tag=c\r\nTo: <sip:a@example.invalid>;tag={ours}\r\n\r\n"));
                if accepted {
                    assert_eq!(l.lines(), ["2-2 joined"]);
                    continue;
                }
                assert!(l.lines().is_empty(), "not known yet");
                l.respond("REFER ", if refused { 403 } else { 202 }, "");
                let lines = l.lines();
                if refused {
                    assert_eq!(lines[0], "2-2 ended remote");
                } else {
                    assert_eq!(lines, ["2-2 joined"]);
                }
            }
        }
    }
}

// QUEUE-16: one member is taken out, the others stay. The last one ends it.
#[test]
fn a_single_member_can_be_taken_out() {
    for mut l in lines() {
        l.conference();
        l.command("drop 1-1");
        let refer = l.refer(1);
        assert!(refer.contains(";method=BYE>") && !refer.contains("Replaces"));
        assert!(l.lines().is_empty(), "not before the server agrees");
        l.command("drop 2-2");
        assert_eq!(l.lines(), ["2-2 failed pending"]);
        l.respond("REFER ", 202, "");
        assert_eq!(l.lines(), ["1-1 ended local"]);
        assert!(l.group.members() == 1 && l.io.playing);
        // A late word about the first request has no effect.
        l.notify("200 OK");
        assert!(l.lines().is_empty() && l.group.members() == 1);
        l.command("drop 2-2");
        assert!(l.sent("BYE ")[0].contains("Call-ID: room"));
        let ended = l.lines();
        assert!(ended.contains(&"2-2 ended local".into()), "{ended:?}");
        assert!(!l.group.active() && !l.io.playing);
    }
}

// QUEUE-16: the server refuses to take a member out.
#[test]
fn a_member_who_can_not_be_taken_out_stays() {
    for mut l in lines() {
        l.conference();
        l.command("drop 1-1");
        l.respond("REFER ", 403, "");
        assert_eq!(l.lines(), ["1-1 failed drop"]);
        assert!(l.group.members() == 2 && l.io.playing && l.group.active());
        // A member who is unknown by now changes nothing.
        l.command("drop 1-9");
        assert!(l.lines().is_empty() && l.group.members() == 2);
    }
}

// The members are held and taken back together.
#[test]
fn a_member_stands_for_the_whole_conference() {
    for mut l in lines() {
        l.conference();
        l.command("hold 2-2");
        assert!(l.sent("INVITE ")[0].contains("Call-ID: room"));
        l.respond("INVITE ", 200, &sdp(4, 2, "recvonly"));
        assert_eq!(l.lines(), ["3-3 held manual"]);
        l.command("accept 1-1");
        l.respond("INVITE ", 200, &sdp(4, 3, "sendrecv"));
        assert_eq!(l.lines(), ["3-3 active"]);
        assert!(l.io.playing);
    }
}

// QUEUE-23: the two places of the line are taken by the members.
#[test]
fn a_conference_is_full_with_its_two_members() {
    for mut l in lines() {
        l.conference();
        l.join();
        assert_eq!(l.lines(), ["refused state"]);
        let now = l.step();
        l.group.dial(l.owner, now, &mut l.io).unwrap();
        assert_eq!(l.lines(), ["refused busy"]);
        let caller = incoming("").replace("Call-ID: other", "Call-ID: third");
        l.packet(&caller.replace("z9hG4bKin", "z9hG4bKthird"));
        let busy = l.io.events.iter().any(|e| {
            e[0] == "answer" && e[1].starts_with("SIP/2.0 486 ") && e[1].contains("third")
        });
        assert!(busy && l.lines().is_empty());
        assert!(l.group.members() == 2 && l.io.playing);
    }
}

// QUEUE-14: without two settled calls there is nothing to join.
#[test]
fn a_join_without_two_calls_is_refused() {
    for mut l in lines() {
        l.command("drop 1-1");
        l.lines();
        l.io.events.clear();
        l.join();
        assert_eq!(l.lines(), ["refused state"]);
        assert!(l.sent("INVITE ").is_empty() && l.io.playing && !l.group.take_dial());
    }
    for mut l in lines() {
        l.command("accept 1-1");
        l.join();
        assert_eq!(l.lines(), ["refused pending"]);
    }
}
