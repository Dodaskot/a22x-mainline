//! Requests inside the answered dialog: hold, resume, refresh and refusal.
//! None of them may stay without a final response.
use a22x_ims_volte_in::incoming::{Config, Event, Incoming, Intent, Phase, Report};
use a22x_ims_volte_in::Session;
use a22x_telephony::subscription::{Binding, Slot};

const SECOND: u64 = 1_000_000_000;
const SDP: &str = "v=0\r\no=- 5 1 IN IP6 2001:db8::8\r\nc=IN IP6 2001:db8::8\r\nm=audio 2304 RTP/AVP 96 97\r\na=rtpmap:96 AMR-WB/16000\r\na=rtpmap:97 telephone-event/16000\r\n";
const NARROW_FIRST: &str = "v=0\r\nc=IN IP6 2001:db8::8\r\nm=audio 2304 RTP/AVP 100 96 97\r\na=rtpmap:100 AMR/8000\r\na=rtpmap:96 AMR-WB/16000\r\na=rtpmap:97 telephone-event/16000\r\n";

struct Line {
    call: Incoming,
    owner: Binding,
    now: u64,
}

fn packet(method: &str, seq: u32, extra: &str, body: &str) -> String {
    let ct = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/sdp\r\n"
    };
    format!(
        "{method} sip:target@example.invalid SIP/2.0\r\nVia: SIP/2.0/TCP peer.invalid;branch=z9hG4bK{seq}\r\n\
         From: <sip:456@example.invalid>;tag=peer\r\nTo: <sip:local@example.invalid>;tag=local\r\n\
         Contact: <sip:contact@example.invalid>\r\nCall-ID: example\r\nCSeq: {seq} {method}\r\n\
         {extra}{ct}Content-Length: {}\r\n\r\n{body}",
        body.len(),
    )
}

fn first() -> String {
    packet("INVITE", 1, "", SDP).replace(";tag=local", "")
}

fn body(reply: &str) -> &str {
    reply.split_once("\r\n\r\n").unwrap().1
}

fn version(reply: &str) -> u64 {
    let line = body(reply).lines().find(|l| l.starts_with("o=")).unwrap();
    line.split(' ').nth(2).unwrap().parse().unwrap()
}

impl Line {
    fn new(slot: Slot) -> Self {
        let owner = Binding {
            slot,
            generation: 1,
        };
        let config = Config {
            owner,
            session: Session {
                me: "2001:db8::1".parse().unwrap(),
                sdp_id: 7,
                sdp_ver: 1,
            },
            tag: "local".into(),
            contact: "<sip:local@example.invalid>".into(),
            ringing_secs: 40,
            multi: false,
        };
        let (call, _) = Incoming::new(config, 0, &first()).unwrap();
        Self {
            call,
            owner,
            now: 0,
        }
    }
    fn talking(slot: Slot) -> Self {
        let mut l = Self::new(slot);
        l.see(Event::Prepared(true));
        l.see(Event::Answer);
        l.see(Event::MediaStarted(true));
        l.see(Event::Request(&packet("ACK", 1, "", "")));
        assert!(l.call.phase() == Phase::Talking);
        l
    }
    fn see(&mut self, event: Event<'_>) -> Vec<Intent> {
        self.call.observe(self.owner, self.now, event).unwrap()
    }
    /// Replies in order and the number of channel starts.
    fn send(&mut self, text: &str) -> (Vec<String>, usize) {
        let out = self.see(Event::Request(text));
        let starts = out
            .iter()
            .filter(|i| matches!(i, Intent::MediaStart(_)))
            .count();
        assert!(!out
            .iter()
            .any(|i| matches!(i, Intent::Report(_))
                || matches!(i, Intent::MediaStop | Intent::Bye(_))));
        let replies = out.into_iter().filter_map(|i| match i {
            Intent::Reply(r) => Some(r.to_string()),
            _ => None,
        });
        (replies.collect(), starts)
    }
    /// 100 first, then this final response, and the modem is not touched.
    fn renew(&mut self, seq: u32, extra: &str, offer: &str, code: &str) -> String {
        let (mut replies, starts) = self.send(&packet("INVITE", seq, extra, offer));
        assert_eq!((replies.len(), starts), (2, 0), "{replies:?}");
        assert!(replies[0].starts_with("SIP/2.0 100 "));
        assert!(
            replies[1].starts_with(&format!("SIP/2.0 {code} ")),
            "{}",
            replies[1]
        );
        self.see(Event::Request(&packet("ACK", seq, "", "")));
        replies.remove(1)
    }
}

/// The live failure of 22.12.2026: "add call" on the other phone.
#[test]
fn a_peer_can_hold_and_resume_without_touching_the_modem() {
    for slot in [Slot::One, Slot::Two] {
        let mut l = Line::talking(slot);
        let mut last = 1;
        for (seq, attribute, answer) in [
            (2, "a=sendonly\r\n", "a=recvonly"),
            (3, "a=sendrecv\r\n", "a=sendrecv"),
            (4, "a=inactive\r\n", "a=inactive"),
            (5, "", "a=sendrecv"),
            (6, "a=recvonly\r\n", "a=sendonly"),
            (7, "a=sendrecv\r\n", "a=sendrecv"),
        ] {
            let ok = l.renew(seq, "", &format!("{SDP}{attribute}"), "200");
            let directions: Vec<_> = body(&ok)
                .lines()
                .filter(|l| ["a=sendrecv", "a=sendonly", "a=recvonly", "a=inactive"].contains(l))
                .collect();
            assert_eq!(directions, [answer]);
            assert!(body(&ok).contains("m=audio 1234 RTP/AVP 96 97\r\n"));
            assert!(ok.contains("Contact: <sip:local@example.invalid>\r\n"));
            assert!(ok.contains(&format!("CSeq: {seq} INVITE\r\n")));
            assert!(version(&ok) > last);
            // recvonly and inactive: this side must stay silent.
            assert_eq!(
                l.call.peer_holds(),
                matches!(answer, "a=recvonly" | "a=inactive")
            );
            last = version(&ok);
        }
        assert!(matches!(
            l.see(Event::Request(&packet("BYE", 8, "", "")))[..],
            [
                Intent::Reply(_),
                Intent::Report(Report::Ended(_)),
                Intent::MediaStop,
                Intent::Clear
            ]
        ));
    }
}

#[test]
fn update_follows_the_same_rules_after_the_answer() {
    let mut l = Line::talking(Slot::One);
    for (seq, attribute, answer) in [
        (2, "a=sendonly\r\n", "a=recvonly\r\n"),
        (3, "a=inactive\r\n", "a=inactive\r\n"),
        (4, "", "a=sendrecv\r\n"),
    ] {
        let (r, starts) = l.send(&packet("UPDATE", seq, "", &format!("{SDP}{attribute}")));
        assert!(r.len() == 1 && starts == 0);
        assert!(r[0].starts_with("SIP/2.0 200 ") && r[0].contains(answer));
        assert_eq!(l.call.peer_holds(), seq != 4);
    }
    let (r, starts) = l.send(&packet("UPDATE", 5, "Session-Expires: 1800\r\n", ""));
    assert!(r.len() == 1 && starts == 0);
    assert!(r[0].contains("Require: timer\r\nSession-Expires: 1800;refresher=uac\r\n"));
}

#[test]
fn the_codec_in_use_wins_and_only_a_real_move_restarts_the_channel() {
    let mut l = Line::talking(Slot::Two);
    let ok = l.renew(2, "", NARROW_FIRST, "200");
    assert!(body(&ok).contains("RTP/AVP 96 97\r\na=rtpmap:96 AMR-WB/16000"));
    // A hold may name no address or another one; the return names ours.
    for (seq, c) in [
        (3, "c=IN IP4 0.0.0.0"),
        (4, "c=IN IP6 ::"),
        (5, "c=IN IP6 2001:db8::9"),
    ] {
        let hold = SDP.replace("c=IN IP6 2001:db8::8", c) + "a=sendonly\r\n";
        assert!(l.renew(seq, "", &hold, "200").contains("a=recvonly\r\n"));
        assert!(l.call.peer_holds());
    }
    // A refusal in between changes nothing, the return does.
    l.renew(6, "", &SDP.replace("AMR-WB", "EVS"), "488");
    assert!(l.call.peer_holds());
    l.renew(7, "", SDP, "200");
    assert!(!l.call.peer_holds());
    let moved = SDP.replace("2304", "2306");
    let (r, starts) = l.send(&packet("INVITE", 8, "", &moved));
    assert!(r[1].starts_with("SIP/2.0 200 ") && starts == 1);
    // The channel is moving: the next offer has to wait.
    let (r, starts) = l.send(&packet("INVITE", 9, "", SDP));
    assert!(r[1].starts_with("SIP/2.0 491 ") && starts == 0);
    l.see(Event::MediaStarted(true));
    let (_, starts) = l.send(&packet("INVITE", 10, "", SDP));
    assert_eq!(starts, 1);
}

#[test]
fn an_unusable_offer_is_refused_and_the_conversation_stays() {
    let mut l = Line::talking(Slot::One);
    for (seq, offer) in [
        (2, SDP.replace("AMR-WB", "EVS")),
        (3, SDP.replace("audio 2304", "audio 0")),
        (4, SDP.replace("c=IN IP6 2001:db8::8", "c=IN IP4 192.0.2.1")),
        (5, "v=0\r\n".into()),
    ] {
        let no = l.renew(seq, "", &offer, "488");
        assert!(body(&no).is_empty());
    }
    let ok = l.renew(6, "", SDP, "200");
    assert_eq!(version(&ok), 2, "a refused offer spends no version");
    let video = format!("{SDP}m=video 5000 RTP/AVP 34\r\na=inactive\r\n");
    let ok = l.renew(7, "", &video, "200");
    assert!(!l.call.peer_holds());
    assert!(ok.contains("a=sendrecv\r\n") && ok.ends_with("m=video 0 RTP/AVP 34\r\n"));
}

#[test]
fn an_invite_without_an_offer_gets_ours_and_the_ack_carries_the_answer() {
    let mut l = Line::talking(Slot::One);
    let timer = "Session-Expires: 1800;refresher=uac\r\n";
    let held = format!("{SDP}a=sendonly\r\n");
    let before = l.renew(2, timer, &held, "200");
    assert!(before.contains("Require: timer\r\nSession-Expires: 1800;refresher=uac\r\n"));
    let (r, starts) = l.send(&packet(
        "INVITE",
        3,
        "Session-Expires: 90;refresher=uas\r\n",
        "",
    ));
    assert!(starts == 0 && !r[1].contains("Session-Expires"));
    assert!(r[1].starts_with("SIP/2.0 200 ") && r[1].contains("a=sendrecv\r\n"));
    assert!(version(&r[1]) > version(&before));
    // Until the ACK this offer is open.
    let (busy, _) = l.send(&packet("UPDATE", 4, "", SDP));
    assert!(busy[0].starts_with("SIP/2.0 491 "));
    let ack = packet("ACK", 3, "", &SDP.replace("2304", "2310"));
    assert!(l.call.peer_holds(), "the offer alone is no return");
    assert_eq!(l.send(&ack), (vec![], 1));
    assert!(!l.call.peer_holds());
    l.see(Event::MediaStarted(true));
    let (again, _) = l.send(&packet("INVITE", 5, "", ""));
    assert_eq!(body(&again[1]), body(&r[1]), "unchanged session");
}

#[test]
fn the_final_response_goes_out_until_its_ack_and_never_ends_the_call() {
    let mut l = Line::talking(Slot::One);
    let hold = packet("INVITE", 2, "", &format!("{SDP}a=sendonly\r\n"));
    let (first, _) = l.send(&hold);
    l.now = SECOND / 2;
    assert!(matches!(&l.see(Event::Tick)[..], [Intent::Reply(r)] if **r == *first[1]));
    // The same request again: the same answer, no second version.
    assert_eq!(l.send(&hold).0, [first[1].clone()]);
    let cancel = packet("CANCEL", 2, "", "").replace(";tag=local", "");
    assert!(l.send(&cancel).0[0].starts_with("SIP/2.0 200 "));
    l.send(&packet("ACK", 2, "", ""));
    l.now = 2 * SECOND;
    assert!(l.see(Event::Tick).is_empty());
    let (_, _) = l.send(&packet("INVITE", 3, "", SDP));
    for step in 1..60 {
        l.now = (2 + step) * SECOND;
        let out = l.see(Event::Tick);
        assert!(!out
            .iter()
            .any(|i| matches!(i, Intent::Bye(_) | Intent::Report(_))));
    }
    assert!(l.call.phase() == Phase::Talking);
}

/// Every request that names the call gets exactly one final response at
/// once, in every phase. ACK is the only one without a response, and a
/// repeat of the first INVITE belongs to a transaction that has its answer.
#[test]
fn no_request_of_the_dialog_stays_unanswered() {
    let held = format!("{SDP}a=sendonly\r\n");
    let bodies = ["", SDP, &held, "v=0\r\n"];
    let methods = [
        "INVITE", "UPDATE", "PRACK", "OPTIONS", "INFO", "MESSAGE", "NOTIFY", "REFER", "CANCEL",
        "BYE",
    ];
    let phases = [
        Phase::Preparing,
        Phase::Ringing,
        Phase::Starting,
        Phase::Talking,
    ];
    for (stage, phase) in phases.into_iter().enumerate() {
        for method in methods {
            for body in bodies {
                for (from, to) in [
                    ("peer", ";tag=local"),
                    ("other", ";tag=local"),
                    ("peer", ""),
                ] {
                    let mut l = Line::new(Slot::One);
                    if stage > 0 {
                        l.see(Event::Prepared(true));
                    }
                    if stage > 1 {
                        l.see(Event::Answer);
                    }
                    if stage > 2 {
                        l.see(Event::MediaStarted(true));
                    }
                    assert!(l.call.phase() == phase);
                    let text = packet(method, 5, "RAck: 9 9 INVITE\r\n", body)
                        .replace("tag=peer", &format!("tag={from}"))
                        .replace(";tag=local", to);
                    let out = l.see(Event::Request(&text));
                    let finals = out
                        .iter()
                        .filter(|i| {
                            matches!(i, Intent::Reply(r) if !r.starts_with("SIP/2.0 1")
                                && r.contains(&format!("CSeq: 5 {method}\r\n")))
                        })
                        .count();
                    assert_eq!(finals, 1, "{method} in stage {stage} from {from}{to}");
                }
            }
        }
    }
}
