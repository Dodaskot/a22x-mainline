//! The group of an owner whose control plans finish later. The fixture owns
//! one audio channel and fails on a second start or a start before the stop
//! of the previous call was confirmed.
#[path = "../../ims-call-out/tests/common/mod.rs"]
mod plans;
#[allow(dead_code)]
#[path = "../../ims-multi/tests/support/mod.rs"]
mod support;

use a22x_ims_adapters::{outgoing as mo, packet, sip};
use a22x_ims_group_driver::{
    cp, multi,
    queued::{mo::Outcome, Config, Effect, Input},
    voice,
    worker::{registration::Loss, wire::Control, Slot},
    Binding, Error, Queued, Voice,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use support::{config, SECOND};

const DIALOG: u64 = 72;

fn fresh() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0x1000);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn session(call: u64) -> mo::Session {
    mo::Session {
        me: config().me,
        pcscf: "2001:db8::8".parse().unwrap(),
        port: 5060,
        proxy_port: 5081,
        routes: vec![],
        identity: "sip:local@example.invalid".into(),
        contact: config().contact,
        server: config().server,
        pani: None,
        rtp_port: cp::RTP,
        sdp_id: 1,
        call_id: call,
        from_tag: 5 + call as u32,
        fresh_branch: fresh,
    }
}

fn answer(offer: &str, id: u64) -> String {
    voice::answer_sdp("2001:db8::8".parse().unwrap(), id, offer).unwrap()
}

fn body(packet: &str) -> &str {
    packet.split_once("\r\n\r\n").unwrap().1
}

fn reply(request: &str, status: u16, tag: &str, body: &str) -> String {
    let get = |name| sip::header(request, name);
    let to = get("To");
    let tag = if to.contains("tag=") { "" } else { tag };
    let kind = if body.is_empty() {
        ""
    } else {
        "Content-Type: application/sdp\r\n"
    };
    format!("SIP/2.0 {status} Test\r\nVia: {}\r\nFrom: {}\r\nTo: {to}{tag}\r\nCall-ID: {}\r\nCSeq: {}\r\nContact: <sip:remote@[2001:db8::8]:5081>\r\n{kind}Content-Length: {}\r\n\r\n{body}",
        get("Via"), get("From"), get("Call-ID"), get("CSeq"), body.len())
}

struct World {
    owner: Binding,
    driver: Queued,
    profile: Arc<cp::Profile>,
    cp: plans::Driver,
    now: u64,
    playing: bool,
    starts: usize,
    stops: usize,
    /// The number and terms which the last channel was opened with.
    codec: Vec<u8>,
    plans: VecDeque<(u64, cp::Plan)>,
    waiting: VecDeque<u64>,
    packets: Vec<String>,
    lines: Vec<String>,
    /// Peer SDP of the first call and its last version.
    peer: String,
    version: u32,
    /// The first call as its other side names it: Call-ID, From and To.
    dialog: [String; 3],
}

impl World {
    fn new(slot: Slot) -> Self {
        Self::placed(slot, |offer| answer(offer, 10)).0
    }

    /// We called, and the other side answered our offer like this. The offer
    /// comes along.
    fn placed(slot: Slot, answers: impl Fn(&str) -> String) -> (Self, String) {
        let (mut original, _) =
            voice::outgoing(0, Some("+12025550123"), sip::VoicePolicy::default(), true);
        original.observe(0, mo::Event::Ready(session(4))).unwrap();
        original.observe(SECOND, mo::Event::Tick).unwrap();
        let actions = original.observe(SECOND, mo::Event::Prepared(true)).unwrap();
        let mo::Intent::Send(invite) = &actions[0] else {
            panic!("no primary INVITE")
        };
        let peer = answers(body(invite));
        let offer = body(invite).to_owned();
        let ok = reply(invite, 200, ";tag=peer", &peer);
        let mut routes = Vec::new();
        let ok = packet::response(&ok, &mut routes).unwrap();
        original.observe(SECOND, mo::Event::Response(ok)).unwrap();
        let mut started = original
            .observe(SECOND, mo::Event::MediaStarted(true))
            .unwrap();
        let Some(mo::Intent::Handoff(first)) = started.pop() else {
            panic!("no primary handoff")
        };
        let get = |name| sip::header(invite, name).to_owned();
        let dialog = [get("Call-ID"), get("To") + ";tag=peer", get("From")];
        let first = voice::outgoing_handoff(*first);
        (Self::with(slot, first, peer, dialog), offer)
    }

    /// The other side called with this offer.
    fn called(slot: Slot, offer: &str) -> Self {
        let head = "Via: SIP/2.0/UDP [2001:db8::8]:5060;branch=z9hG4bKmt\r\nCall-ID: mt\r\nCSeq: 1 INVITE\r\nFrom: <sip:peer@example.invalid>;tag=peer\r\nTo: <sip:local@example.invalid>";
        let kind = "Content-Type: application/sdp\r\n";
        let local = voice::answer_sdp(config().me, 1, offer).unwrap();
        let first = multi::Handoff::Incoming {
            invite: format!("INVITE sip:local@example.invalid SIP/2.0\r\n{head}\r\nContact: <sip:remote@[2001:db8::8]:5081>\r\n{kind}Content-Length: {}\r\n\r\n{offer}", offer.len()),
            primary_final: format!("SIP/2.0 200 OK\r\n{head};tag=ours\r\nContact: <sip:local@example.invalid>\r\n{kind}Content-Length: {}\r\n\r\n{local}", local.len()),
            number: String::new(),
            local_identity: "sip:local@example.invalid".into(),
            local_sdp: local,
            peer_body: offer.into(),
            tag: "ours".into(),
            early_replies: vec![],
        };
        let dialog = [
            "mt",
            "<sip:peer@example.invalid>;tag=peer",
            "<sip:local@example.invalid>;tag=ours",
        ];
        Self::with(slot, first, offer.into(), dialog.map(str::to_owned))
    }

    fn with(slot: Slot, first: multi::Handoff, peer: String, dialog: [String; 3]) -> Self {
        let owner = plans::owner(slot);
        let profile = Arc::new(plans::profile(slot, 0));
        let (driver, effects) = Queued::new(
            owner,
            DIALOG,
            SECOND,
            Config {
                path: config(),
                server_port: 5062,
                last_serial: 40,
                profile: Arc::clone(&profile),
                fresh,
            },
            first,
        )
        .unwrap();
        let mut world = Self {
            owner,
            driver,
            profile,
            cp: plans::Driver::new(slot),
            now: SECOND,
            playing: true,
            starts: 0,
            stops: 0,
            codec: vec![],
            plans: VecDeque::new(),
            waiting: VecDeque::new(),
            packets: vec![],
            lines: vec![],
            peer,
            version: 1,
            dialog,
        };
        world.absorb(effects);
        assert_eq!(world.lines(), ["1-41 active"]);
        world
    }

    fn absorb(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Line(line) => self
                    .lines
                    .push(line.strip_prefix("multi ").unwrap().to_owned()),
                Effect::Plan { serial, plan } => self.plans.push_back((serial, plan)),
                Effect::Packet { serial, text, .. } => {
                    self.waiting.push_back(serial);
                    self.packets.push(text);
                }
                Effect::Refused(_) => self.lines.push("caller refused".into()),
                Effect::Idle(text) => panic!("unrelated {}", text.lines().next().unwrap()),
                Effect::Failed { uncertain, .. } => {
                    assert!(!uncertain);
                    self.lines.push("fault".into());
                }
            }
        }
        assert!(self.plans.len() <= 1, "two plans at once");
    }

    fn step(&mut self, input: Input<'_>) {
        let effects = self
            .driver
            .step(self.owner, DIALOG, self.now, input)
            .unwrap();
        self.absorb(effects);
    }

    /// Give every sent packet its receipt.
    fn deliver(&mut self) {
        while let Some(serial) = self.waiting.pop_front() {
            self.step(Input::Complete {
                serial,
                outcome: Outcome::Confirmed,
            });
        }
    }

    /// Run exactly one plan at the modem.
    fn plan(&mut self, accept: bool) {
        let (serial, plan) = self.plans.pop_front().expect("a plan");
        let mut playing = self.playing;
        let (mut starts, mut stops) = (0, 0);
        let mut codec = self.codec.clone();
        let report = self.cp.drive(plan, |intent| {
            if intent.command == cp::Command::Codec {
                codec = intent.data.to_vec();
            }
            if intent.command == cp::Command::Media {
                match intent.data[0] {
                    1 => {
                        assert!(!playing, "two calls on one channel");
                        playing = accept;
                        starts += 1;
                    }
                    2 => {
                        playing = playing && !accept;
                        stops += 1;
                    }
                    _ => panic!("media command"),
                }
            }
            if accept {
                cp::Verdict::Accepted
            } else {
                cp::Verdict::Refused
            }
        });
        self.codec = codec;
        self.playing = playing;
        self.starts += starts;
        self.stops += stops;
        let outcome = if report.failure.is_none() {
            Outcome::Confirmed
        } else {
            Outcome::Rejected
        };
        self.step(Input::Complete { serial, outcome });
    }

    fn settle(&mut self) {
        while !self.plans.is_empty() || !self.waiting.is_empty() {
            self.deliver();
            if !self.plans.is_empty() {
                self.plan(true);
            }
        }
    }

    fn command(&mut self, text: &str) {
        let action = Voice::Multi(text.into());
        self.step(Input::Control {
            action: &action,
            rejected: false,
        });
        self.deliver();
    }

    fn dial(&mut self, call: u64) {
        let config = mo_config(&self.profile, call);
        self.step(Input::Dial(Some(Box::new(config))));
        self.deliver();
    }

    fn packet(&mut self, text: &str) {
        self.step(Input::Packet(text));
        self.deliver();
    }

    fn elapse(&mut self) {
        self.now = self.driver.deadline_ns().expect("a deadline").max(self.now);
        self.step(Input::Tick);
        self.deliver();
    }

    fn last(&self, method: &str) -> String {
        self.packets
            .iter()
            .rev()
            .find(|p| p.starts_with(method))
            .unwrap_or_else(|| panic!("no {method}"))
            .clone()
    }

    fn count(&self, prefix: &str) -> usize {
        self.packets
            .iter()
            .filter(|p| p.starts_with(prefix))
            .count()
    }

    /// Answer the newest re-INVITE of the first call.
    fn first(&mut self, mode: &str) {
        let request = self.last("INVITE ");
        self.version += 1;
        let sdp = self
            .peer
            .replace(" 1 IN IP6", &format!(" {} IN IP6", self.version))
            .replace("a=sendrecv", &format!("a={mode}"));
        self.packet(&reply(&request, 200, "", &sdp));
    }

    /// An offer of the other side inside the first call, up to its ACK.
    fn offered(&mut self, seq: u32, sdp: &str) -> String {
        let (answer, ack) = self.asked(seq, sdp);
        // The dispatcher keeps the ACK until the plan of the modem is done.
        self.settle();
        self.packet(&ack);
        self.settle();
        answer
    }

    /// The answer to such an offer, and the ACK which is still to come.
    fn asked(&mut self, seq: u32, sdp: &str) -> (String, String) {
        let [call, from, to] = &self.dialog;
        let head = format!("Via: SIP/2.0/UDP [2001:db8::8]:5060;branch=z9hG4bKo{seq}\r\nCall-ID: {call}\r\nFrom: {from}\r\nTo: {to}\r\n");
        let request = format!("INVITE sip:local@example.invalid SIP/2.0\r\n{head}CSeq: {seq} INVITE\r\nContact: <sip:remote@[2001:db8::8]:5081>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}", sdp.len());
        self.packet(&request);
        let answer = self.last("SIP/2.0 ");
        assert_eq!(sip::header(&answer, "CSeq"), format!("{seq} INVITE"));
        let ack = format!("ACK sip:local@example.invalid SIP/2.0\r\n{head}CSeq: {seq} ACK\r\nContent-Length: 0\r\n\r\n");
        (answer, ack)
    }

    fn lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.lines)
    }

    /// Dial, hold and INVITE. The new call has the key 2-42.
    fn invited(&mut self) -> String {
        self.dial(9);
        assert_eq!(self.lines(), ["2-42 dialing"]);
        assert!(self.last("INVITE ").contains("a=sendonly\r\n"));
        self.first("recvonly");
        assert_eq!(self.lines(), ["1-41 held"]);
        let before = self.count("INVITE ");
        self.settle();
        assert!(!self.playing);
        self.elapse();
        self.settle();
        assert_eq!(self.count("INVITE "), before + 1);
        let invite = self.last("INVITE ");
        assert_ne!(sip::header(&invite, "Call-ID"), "");
        assert!(sip::header(&invite, "To").contains("+12025550199"));
        assert_eq!((self.starts, self.stops), (0, 1));
        invite
    }

    /// The first call returns with one offer and gets the channel back.
    fn returned(&mut self) {
        assert!(self.last("INVITE ").contains("a=sendrecv\r\n"));
        self.first("sendrecv");
        assert!(!self.lines.iter().any(|l| l == "1-41 active"));
        self.settle();
        assert_eq!(self.lines(), ["1-41 active"]);
        assert!(self.playing);
    }
}

fn mo_config(profile: &Arc<cp::Profile>, call: u64) -> a22x_ims_group_driver::queued::mo::Config {
    a22x_ims_group_driver::queued::mo::Config {
        session: session(call),
        normalized: Some("+12025550199".into()),
        policy: sip::VoicePolicy::default(),
        multi: true,
        profile: Arc::clone(profile),
    }
}

fn waiting_invite() -> String {
    let sdp = "v=0\r\no=- 9 1 IN IP6 2001:db8::9\r\ns=-\r\nc=IN IP6 2001:db8::9\r\nt=0 0\r\nm=audio 2304 RTP/AVP 116 111\r\na=rtpmap:116 AMR-WB/16000/1\r\na=rtpmap:111 telephone-event/16000\r\na=sendrecv\r\n";
    format!("INVITE sip:local@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bKw1\r\nFrom: <sip:0009@example.invalid>;tag=w\r\nTo: <sip:local@example.invalid>\r\nContact: <sip:w@example.invalid>\r\nCall-ID: waiting\r\nCSeq: 1 INVITE\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}", sdp.len())
}

fn worlds() -> impl Iterator<Item = World> {
    Slot::ALL.into_iter().map(World::new)
}

#[test]
fn the_next_call_starts_only_after_the_confirmed_stop() {
    for mut w in worlds() {
        w.packet(&waiting_invite());
        w.command("accept 2-42");
        w.first("recvonly");
        assert_eq!(w.lines(), ["2-42 waiting 0009", "1-41 held"]);
        assert!(w.driver.blocked() && w.plans.len() == 1);
        // A packet or a second tap waits for the channel.
        assert!(matches!(
            w.driver
                .step(w.owner, DIALOG, w.now, Input::Packet("ACK x")),
            Err(Error::InProgress)
        ));
        assert_eq!(w.count("SIP/2.0 200 "), 0);
        w.plan(true); // stop
        assert!(!w.playing && w.count("SIP/2.0 200 ") == 0);
        w.settle();
        assert!(w.playing);
        assert_eq!((w.starts, w.stops), (1, 1));
        let ok = w.last("SIP/2.0 200 ");
        let ack = format!("ACK sip:local@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bKw2\r\nFrom: <sip:0009@example.invalid>;tag=w\r\nTo: {}\r\nCall-ID: waiting\r\nCSeq: 1 ACK\r\n\r\n", sip::header(&ok, "To"));
        w.packet(&ack);
        assert_eq!(w.lines(), ["2-42 active"]);
        w.command("drop 2-42");
        w.settle();
        assert_eq!(w.lines(), ["2-42 ended local"]);
        w.returned();
        assert_eq!((w.starts, w.stops), (2, 2));
        w.command("drop-all");
        assert_eq!(w.lines(), ["1-41 ended local"], "done only after the stop");
        assert!(!w.driver.done());
        w.settle();
        assert_eq!(w.lines(), ["done"]);
        assert!(w.driver.done() && !w.playing);
    }
}

#[test]
fn a_refused_start_returns_and_a_refused_stop_fences_the_channel() {
    for mut w in worlds() {
        w.packet(&waiting_invite());
        w.command("accept 2-42");
        w.first("recvonly");
        w.plan(true);
        w.plan(false);
        w.settle();
        assert_eq!(
            w.lines(),
            ["2-42 waiting 0009", "1-41 held", "2-42 ended failed-media"]
        );
        assert_eq!(w.count("SIP/2.0 480 "), 1);
        w.returned();

        w.command("hold 1-41");
        w.first("recvonly");
        w.plan(false);
        assert_eq!(
            w.lines(),
            ["1-41 held manual", "fault", "1-41 ended failed-media"]
        );
        w.settle();
        assert_eq!(w.lines(), ["done"], "after the last receipt");
        assert!(w.plans.is_empty() && w.driver.done());
        assert_eq!(w.count("BYE "), 1);
    }
}

#[test]
fn a_second_call_connects_and_both_ends_release_once() {
    for mut w in worlds() {
        let invite = w.invited();
        w.packet(&reply(&invite, 180, ";tag=d", ""));
        w.settle();
        assert_eq!(w.lines(), ["2-42 alerting"]);
        assert!(!w.playing, "no channel before the answer");
        // Both places are taken. The third side is refused and reported.
        w.packet(&waiting_invite());
        w.packet(&waiting_invite());
        assert_eq!(w.lines(), ["caller refused"]);
        assert!(w.count("SIP/2.0 486 ") >= 1);
        let sdp = answer(body(&invite), 20);
        w.packet(&reply(&invite, 200, ";tag=d", &sdp));
        w.settle();
        assert_eq!(w.lines(), ["2-42 active"]);
        assert!(w.playing);
        assert_eq!((w.starts, w.stops), (1, 1));
        assert_eq!(w.count("ACK "), 2, "one for the hold, one for the call");
        // The answered call is an ordinary leg: a remote end now leaves the
        // held call to the user.
        w.packet(&format!("BYE sip:local@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bKe\r\nFrom: {};tag=d\r\nTo: {}\r\nCall-ID: {}\r\nCSeq: 7 BYE\r\n\r\n",
            sip::header(&invite, "To"), sip::header(&invite, "From"), sip::header(&invite, "Call-ID")));
        w.settle();
        assert_eq!(w.lines(), ["2-42 ended remote", "1-41 held kept"]);
        assert!(!w.playing);
        w.command("accept 1-41");
        w.returned();
        assert_eq!((w.starts, w.stops), (2, 2));
    }
}

#[test]
fn a_refused_second_call_returns_to_the_first() {
    for (status, cause) in [(486, "busy"), (603, "declined"), (503, "failed:503")] {
        for mut w in worlds() {
            let invite = w.invited();
            w.packet(&reply(&invite, status, ";tag=d", ""));
            w.settle();
            assert_eq!(w.lines(), [format!("2-42 ended {cause}")]);
            w.returned();
            assert_eq!((w.starts, w.stops), (1, 1));
        }
    }
}

#[test]
fn a_cancelled_second_call_returns_and_absorbs_a_late_answer() {
    for ringing in [false, true] {
        for mut w in worlds() {
            let invite = w.invited();
            if ringing {
                w.packet(&reply(&invite, 180, ";tag=d", ""));
                w.settle();
                assert_eq!(w.lines(), ["2-42 alerting"]);
            }
            w.command("drop 2-42");
            w.command("drop 2-42");
            w.settle();
            assert_eq!(w.lines(), ["2-42 ended local"]);
            assert_eq!(w.count("CANCEL "), usize::from(ringing));
            w.returned();
            // The callee answered in the same moment: acknowledged and
            // released without touching the running conversation.
            let byes = w.count("BYE ");
            let sdp = answer(body(&invite), 20);
            w.packet(&reply(&invite, 200, ";tag=d", &sdp));
            assert_eq!(w.count("BYE "), byes + 1);
            assert!(w.lines().is_empty() && w.plans.is_empty() && w.playing);
            // The group can end while that transaction still lingers. It then
            // no longer occupies the line.
            w.command("drop-all");
            w.settle();
            assert_eq!(w.lines(), ["1-41 ended local", "done"]);
            assert!(w.driver.detached() && !w.driver.done());
            assert!(w.driver.owns_late(sip::header(&invite, "Call-ID")));
            w.packet(&reply(&invite, 200, ";tag=d", &sdp));
            while !w.driver.done() {
                w.elapse();
                w.settle();
            }
            assert!(w.lines().is_empty() && !w.playing);
        }
    }
}

#[test]
fn a_dial_without_a_configuration_or_place_changes_nothing() {
    for mut w in worlds() {
        w.step(Input::Dial(None));
        assert_eq!(w.lines(), ["refused unavailable"]);
        w.packet(&waiting_invite());
        w.dial(9);
        assert_eq!(w.lines(), ["2-42 waiting 0009", "refused busy"]);
        assert!(w.playing && w.count("INVITE ") == 0 && w.plans.is_empty());
        // The registration was withdrawn: the call stays, a new one does not.
        w.command("drop 2-42");
        let removed = Voice::BindingRemoved(Loss::Deactivated);
        w.step(Input::Control {
            action: &removed,
            rejected: false,
        });
        w.deliver();
        w.dial(10);
        assert_eq!(w.lines(), ["2-42 ended busy", "refused unavailable"]);
        assert!(w.playing);
    }
}

#[test]
fn a_lost_session_releases_the_channel_without_reports() {
    for quit in [false, true] {
        for stage in 0..3 {
            for mut w in worlds() {
                match stage {
                    // While the channel is being given to the second call.
                    0 => {
                        w.packet(&waiting_invite());
                        w.command("accept 2-42");
                        w.first("recvonly");
                        w.plan(true);
                        w.plan(true);
                    }
                    // While the second call rings.
                    1 => {
                        let invite = w.invited();
                        w.packet(&reply(&invite, 180, ";tag=d", ""));
                        w.settle();
                    }
                    // Before the hold was answered.
                    _ => w.dial(9),
                }
                w.lines();
                let action = if quit {
                    Voice::Quit
                } else {
                    Voice::SessionLost
                };
                w.step(Input::Control {
                    action: &action,
                    rejected: false,
                });
                w.settle();
                assert!(w.lines().is_empty(), "stage {stage}");
                assert!(!w.playing, "stage {stage}");
                for _ in 0..80 {
                    if w.driver.done() {
                        break;
                    }
                    w.elapse();
                    w.settle();
                }
                assert!(w.driver.done(), "stage {stage}");
                assert_eq!(w.starts + 1, w.stops, "stage {stage}");
            }
        }
    }
}

#[test]
fn an_old_hangup_ends_the_only_call() {
    for mut w in worlds() {
        let action = Voice::Control(Control::Hangup);
        w.step(Input::Control {
            action: &action,
            rejected: false,
        });
        w.settle();
        assert_eq!(w.lines(), ["1-41 ended local", "done"]);
        assert!(w.driver.done() && !w.playing);
    }
}

#[test]
fn receipts_of_another_owner_or_time_are_refused() {
    for mut w in worlds() {
        w.command("hold 1-41");
        w.first("recvonly");
        let (serial, _) = w.plans.front().map(|(s, _)| (*s, ())).unwrap();
        let foreign = Binding {
            generation: w.owner.generation + 1,
            ..w.owner
        };
        let done = |serial| Input::Complete {
            serial,
            outcome: Outcome::Confirmed,
        };
        for (owner, dialog, at, serial) in [
            (foreign, DIALOG, w.now, serial),
            (w.owner, DIALOG + 1, w.now, serial),
            (w.owner, DIALOG, w.now - 1, serial),
            (w.owner, DIALOG, w.now, serial + 1),
        ] {
            assert!(matches!(
                w.driver.step(owner, dialog, at, done(serial)),
                Err(Error::Stale)
            ));
        }
        assert!(w.driver.blocked());
        w.settle();
        assert_eq!(w.lines(), ["1-41 held manual"]);
        let _ = multi::Acquired::Ready;
    }
}

const SERVER: &str = "sip:mmtel@conf-factory.ims.example.invalid";

impl World {
    /// Answer the newest re-INVITE inside the dialog of `invite`.
    fn answered(&mut self, sdp: &str, mode: &str) {
        let request = self.last("INVITE ");
        self.version += 1;
        let sdp = sdp
            .replace(" 1 IN IP6", &format!(" {} IN IP6", self.version))
            .replace("a=sendrecv", &format!("a={mode}"));
        self.packet(&reply(&request, 200, "", &sdp));
        self.settle();
    }

    fn server_asks(&mut self, invite: &str, n: u32, method: &str, extra: &str, body: &str) {
        self.packet(&format!("{method} sip:local@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bKs{n}\r\nFrom: {};tag=room\r\nTo: {}\r\nCall-ID: {}\r\nCSeq: {n} {method}\r\n{extra}Content-Length: {}\r\n\r\n{body}",
            sip::header(invite, "To"), sip::header(invite, "From"), sip::header(invite, "Call-ID"), body.len()));
        self.settle();
    }

    /// The server took over the call which the newest REFER names.
    fn took_over(&mut self, invite: &str, n: u32) {
        let refer = self.last("REFER ");
        self.packet(&reply(&refer, 202, "", ""));
        let event = "Event: refer\r\nContent-Type: message/sipfrag\r\n";
        self.server_asks(invite, n, "NOTIFY", event, "SIP/2.0 200 OK\r\n");
    }
}

#[test]
fn a_join_calls_the_server_of_the_operator_and_reports_the_members() {
    for mut w in worlds() {
        w.packet(&waiting_invite());
        w.command("accept 2-42");
        w.first("recvonly");
        w.settle();
        let ok = w.last("SIP/2.0 200 ");
        let ack = format!("ACK sip:local@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bKw2\r\nFrom: <sip:0009@example.invalid>;tag=w\r\nTo: {}\r\nCall-ID: waiting\r\nCSeq: 1 ACK\r\n\r\n", sip::header(&ok, "To"));
        w.packet(&ack);
        w.lines();

        w.step(Input::Join(None));
        assert_eq!(w.lines(), ["refused unavailable"], "no server");

        let mut config = mo_config(&w.profile, 9);
        config.normalized = Some(SERVER.into());
        w.step(Input::Join(Some(Box::new(config))));
        w.deliver();
        let waiting = waiting_invite();
        w.answered(body(&waiting), "recvonly");
        assert_eq!(w.lines(), ["3-43 dialing", "2-42 held"]);
        w.elapse();
        w.settle();
        let invite = w.last("INVITE ");
        assert!(invite.starts_with(&format!("INVITE {SERVER} SIP/2.0\r\n")));
        assert_eq!(sip::header(&invite, "To"), format!("<{SERVER}>"));
        assert!(!w.playing);
        let sdp = answer(body(&invite), 30);
        w.packet(&reply(&invite, 200, ";tag=room", &sdp));
        w.settle();
        assert_eq!(w.lines(), ["3-43 active"]);
        assert!(w.playing);

        w.took_over(&invite, 1);
        w.took_over(&invite, 2);
        assert_eq!(w.lines(), ["2-42 joined", "1-41 joined"]);
        assert_eq!(w.count("REFER "), 2);

        // Hold and return happen once with the server and to both members.
        let starts = w.starts;
        w.command("hold 1-41");
        w.answered(&sdp, "recvonly");
        assert_eq!(w.lines(), ["2-42 held manual", "1-41 held manual"]);
        assert!(!w.playing);
        w.command("accept 1-41");
        w.answered(&sdp, "sendrecv");
        assert_eq!(w.lines(), ["2-42 active", "1-41 active"]);
        assert!(w.playing && w.starts == starts + 1);

        // One leaves by the word of the server; then the server ends it all.
        w.command("drop 2-42");
        assert!(w.last("REFER ").contains("method=BYE"));
        let refer = w.last("REFER ");
        w.packet(&reply(&refer, 202, "", ""));
        assert_eq!(w.lines(), ["2-42 ended local"]);
        w.server_asks(&invite, 9, "BYE", "", "");
        assert_eq!(
            w.lines(),
            ["3-43 ended remote", "1-41 ended remote", "done"]
        );
        assert!(!w.playing && w.driver.done());
    }
}

/// Everything can stop at any moment of the join, and the channel stays right.
#[test]
fn a_join_can_be_given_up() {
    for mut w in worlds() {
        w.packet(&waiting_invite());
        w.command("accept 2-42");
        w.first("recvonly");
        w.settle();
        let ok = w.last("SIP/2.0 200 ");
        w.packet(&format!("ACK sip:local@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bKw2\r\nFrom: <sip:0009@example.invalid>;tag=w\r\nTo: {}\r\nCall-ID: waiting\r\nCSeq: 1 ACK\r\n\r\n", sip::header(&ok, "To")));
        w.lines();
        let mut config = mo_config(&w.profile, 9);
        config.normalized = Some(SERVER.into());
        w.step(Input::Join(Some(Box::new(config))));
        w.deliver();
        let waiting = waiting_invite();
        w.answered(body(&waiting), "recvonly");
        w.elapse();
        w.settle();
        w.lines();
        let invite = w.last("INVITE ");
        // The operator has no such service for this card.
        w.packet(&reply(&invite, 403, ";tag=no", ""));
        w.settle();
        assert_eq!(w.lines(), ["3-43 ended failed:403"]);
        w.answered(body(&waiting), "sendrecv");
        assert_eq!(w.lines(), ["2-42 active"]);
        assert!(w.playing);
        w.command("drop-all");
        w.settle();
        assert!(w.driver.done() && !w.playing);
    }
}

/// A description of the other side. `formats` are payload number, name and
/// parameters, in its order.
fn describe(version: u32, mode: &str, formats: &[(u8, &str, &str)]) -> String {
    let list: String = formats.iter().map(|(pt, ..)| format!(" {pt}")).collect();
    let mut body = format!("v=0\r\no=- 77 {version} IN IP6 2001:db8::8\r\ns=-\r\nc=IN IP6 2001:db8::8\r\nt=0 0\r\nm=audio 4800 RTP/AVP{list}\r\nb=AS:50\r\n");
    for (pt, name, terms) in formats {
        body += &format!("a=rtpmap:{pt} {name}\r\n");
        if !terms.is_empty() {
            body += &format!("a=fmtp:{pt} {terms}\r\n");
        }
    }
    body + &format!("a=ptime:20\r\na=maxptime:240\r\na={mode}\r\n")
}

/// The list of the live call: EVS first, wideband with and without padding.
fn full(wide: u8) -> Vec<(u8, &'static str, &'static str)> {
    vec![
        (126, "EVS/16000", "br=5.9-24.4;bw=nb-swb"),
        (wide, "AMR-WB/16000", "mode-change-capability=2;max-red=0"),
        (
            110,
            "AMR-WB/16000",
            "octet-align=1;mode-change-capability=2;max-red=0",
        ),
        (102, "AMR/8000", "mode-change-capability=2;max-red=0"),
        (
            108,
            "AMR/8000",
            "octet-align=1;mode-change-capability=2;max-red=0",
        ),
        (9, "G722/8000", ""),
        (8, "PCMA/8000", ""),
        (105, "telephone-event/16000", "0-15"),
        (100, "telephone-event/8000", "0-15"),
    ]
}

fn narrow(wide: u8) -> Vec<(u8, &'static str, &'static str)> {
    let mut list = full(wide);
    list.retain(|(pt, ..)| [wide, 105].contains(pt));
    list
}

/// Both directions of the first call on both SIMs, with the number under
/// which it carries wideband.
fn talks() -> impl Iterator<Item = (World, u8)> {
    [Slot::One, Slot::Two].into_iter().flat_map(|slot| {
        let placed = World::new(slot);
        let wide = wideband(&placed.peer);
        let called = World::called(slot, &describe(100, "sendrecv", &full(104)));
        [(placed, wide), (called, 104)]
    })
}

fn wideband(sdp: &str) -> u8 {
    let line = |l: &str| {
        Some(
            l.strip_prefix("a=rtpmap:")?
                .split_once(" AMR-WB/")?
                .0
                .parse(),
        )
    };
    sdp.lines().find_map(line).unwrap().unwrap()
}

/// Accepted with this one codec under this number, in this direction.
fn agreed(answer: &str, pt: u8, name: &str, mode: &str) {
    assert!(answer.starts_with("SIP/2.0 200 "), "{answer}");
    let sdp = body(answer);
    let media = sdp.lines().find(|l| l.starts_with("m=audio ")).unwrap();
    let first = media.split(' ').nth(3).unwrap();
    assert_eq!(first, pt.to_string(), "{sdp}");
    assert!(sdp.contains(&format!("a=rtpmap:{pt} {name}/")), "{sdp}");
    assert!(sdp.contains(&format!("a={mode}\r\n")), "{sdp}");
}

/// Live 25.12.2026, Vodafone: held with the whole list, then with wideband
/// only, and the return with the whole list was refused with 488. The network
/// had gone back to its earlier description, whose version is not higher.
#[test]
fn a_held_call_returns_with_the_whole_list_whatever_the_origin_says() {
    for back in [100, 101, 102, 103] {
        for (mut w, wide) in talks() {
            w.lines();
            let held = w.offered(2, &describe(101, "sendonly", &full(wide)));
            agreed(&held, wide, "AMR-WB", "recvonly");
            let less = w.offered(3, &describe(102, "sendonly", &narrow(wide)));
            agreed(&less, wide, "AMR-WB", "recvonly");
            let talk = w.offered(4, &describe(back, "sendrecv", &full(wide)));
            agreed(&talk, wide, "AMR-WB", "sendrecv");
            assert_eq!(
                w.lines(),
                ["1-41 active held-by-peer", "1-41 active resumed-by-peer"]
            );
            // The same codec under the same number keeps its channel. The
            // placed call had another address before, so it moves once.
            assert!(w.playing && w.starts == w.stops && w.starts <= 1);
            // A new session of the network is no obstacle either.
            let other = describe(7, "sendrecv", &full(wide)).replace("o=- 77", "o=sbc 5");
            agreed(&w.offered(5, &other), wide, "AMR-WB", "sendrecv");
            assert!(w.playing && w.lines().is_empty());
        }
    }
}

/// Live 25.12.2026, 18:10:22, Vodafone, with the origin no obstacle any more:
/// held twice as here, and the return still got a 488. The journal had the
/// same codecs in both whole lists, and not what else a description can have.
/// Nothing of that is a reason: an answer declines what it does not name.
#[test]
fn a_held_call_returns_whatever_else_the_description_has() {
    let above = |sdp: &str, line: &str| sdp.replace("t=0 0\r\n", &format!("t=0 0\r\n{line}\r\n"));
    let with = |sdp: &str, line: &str| format!("{sdp}{line}\r\n");
    let changes: Vec<(&str, Box<dyn Fn(&str) -> String>)> = vec![
        ("as it was", Box::new(|s| s.to_owned())),
        ("direction above", Box::new(move |s| above(s, "a=sendrecv"))),
        (
            "another direction above",
            Box::new(move |s| above(s, "a=inactive")),
        ),
        (
            "same direction twice",
            Box::new(move |s| with(s, "a=sendrecv")),
        ),
        (
            "address with the stream",
            Box::new(move |s| {
                let s = s.replace("c=IN IP6 2001:db8::8", "c=IN IP6 2001:db8::9");
                s.replace("b=AS:50", "c=IN IP6 2001:db8::8\r\nb=AS:50")
            }),
        ),
        ("rtcp", Box::new(move |s| with(s, "a=rtcp:4801"))),
        ("rtcp-mux", Box::new(move |s| with(s, "a=rtcp-mux"))),
        ("ice", Box::new(move |s| with(s, "a=ice-ufrag:abcd"))),
        (
            "crypto",
            Box::new(move |s| with(s, "a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:x")),
        ),
        (
            "a spare name",
            Box::new(move |s| with(s, "a=rtpmap:99 opus/48000/2")),
        ),
        (
            "formats known by number alone",
            Box::new(|s| {
                s.replace("a=rtpmap:8 PCMA/8000\r\n", "")
                    .replace("a=rtpmap:9 G722/8000\r\n", "")
            }),
        ),
    ];
    for (what, change) in &changes {
        for (mut w, wide) in talks() {
            let held = w.offered(2, &describe(101, "sendonly", &full(wide)));
            agreed(&held, wide, "AMR-WB", "recvonly");
            let less = w.offered(3, &describe(102, "sendonly", &narrow(wide)));
            agreed(&less, wide, "AMR-WB", "recvonly");
            w.lines();
            let offer = change(&describe(103, "sendrecv", &full(wide)));
            let talk = w.offered(4, &offer);
            assert!(talk.starts_with("SIP/2.0 200 "), "{what}: {talk}");
            agreed(&talk, wide, "AMR-WB", "sendrecv");
            for foreign in ["rtcp", "ice", "crypto", "opus"] {
                assert!(!body(&talk).contains(foreign), "{what}");
            }
            assert_eq!(w.lines(), ["1-41 active resumed-by-peer"], "{what}");
            assert!(w.playing && w.starts == w.stops && w.starts <= 1, "{what}");
            // Held and back once more with it.
            let held = w.offered(5, &offer.replace("a=sendrecv", "a=sendonly"));
            agreed(&held, wide, "AMR-WB", "recvonly");
            agreed(&w.offered(6, &offer), wide, "AMR-WB", "sendrecv");
        }
    }
    // Two directions with one stream say nothing.
    let (mut w, wide) = talks().next().unwrap();
    let both = with(&describe(101, "sendrecv", &full(wide)), "a=sendonly");
    assert!(w.offered(2, &both).starts_with("SIP/2.0 488 "));
}

/// The offer of the network after a hold, as the journal had it.
fn renumbered() -> Vec<(u8, &'static str, &'static str)> {
    let wide = "mode-change-capability=2;max-red=0";
    let padded = "octet-align=1;mode-change-capability=2;max-red=0";
    vec![
        (126, "EVS/16000", "br=5.9-24.4;bw=nb-swb"),
        (99, "AMR-WB/16000", wide),
        (9, "G722/8000", ""),
        (98, "AMR/8000", wide),
        (8, "PCMA/8000", ""),
        (103, "AMR-WB/16000", padded),
        (105, "AMR/8000", padded),
        (96, "telephone-event/16000", "0-15"),
        (106, "telephone-event/8000", "0-15"),
    ]
}

/// Live 25.12.2026, 18:57:58, Vodafone: AMR-WB was 104, and 99 in the offer
/// which resumes the call: "the codec in use is not offered". The answer takes
/// the new number, and after the ACK the call gets a channel for it, closed
/// and opened as between two calls. Back to the old number it goes the same way.
#[test]
fn a_call_returns_with_its_codec_under_another_number() {
    for padded_first in [false, true] {
        for (mut w, wide) in talks() {
            let mut list = renumbered();
            if padded_first {
                list.swap(1, 5);
            }
            // The address of the other side first, which is not the point.
            w.offered(2, &describe(101, "sendrecv", &full(wide)));
            w.lines();
            let mut seq = 2;
            for (number, back) in [(99, &list), (wide, &full(wide)), (99, &list)] {
                let before = (w.starts, w.stops);
                let used = if number == 99 { wide } else { 99 };
                let whole = if used == 99 { &list } else { &full(wide) };
                for offer in [whole.clone(), only(whole, used)] {
                    seq += 1;
                    let held = w.offered(seq, &describe(100 + seq, "sendonly", &offer));
                    agreed(&held, used, "AMR-WB", "recvonly");
                }
                assert_eq!((w.starts, w.stops), before, "a hold moves nothing");
                seq += 1;
                let (talk, ack) = w.asked(seq, &describe(100 + seq, "sendrecv", back));
                agreed(&talk, number, "AMR-WB", "sendrecv");
                assert!(!body(&talk).contains(&format!(":{used} ")), "{talk}");
                assert_eq!((w.starts, w.stops), before, "the answer is not there yet");
                w.packet(&ack);
                w.settle();
                assert_eq!((w.starts, w.stops), (before.0 + 1, before.1 + 1));
                assert!(w.playing);
                assert!(w.codec.contains(&number), "{number}: {:?}", w.codec);
                assert!(!w.codec.contains(&used), "{used}: {:?}", w.codec);
                assert_eq!(
                    w.lines(),
                    ["1-41 active held-by-peer", "1-41 active resumed-by-peer"]
                );
                // A second ACK, and the same offer again, are nothing new.
                w.packet(&ack);
                seq += 1;
                w.offered(seq, &describe(100 + seq, "sendrecv", back));
                assert_eq!((w.starts, w.stops), (before.0 + 1, before.1 + 1));
            }
            assert_eq!(w.count("BYE "), 0);
            w.command("drop-all");
            w.settle();
            assert!(w.driver.done() && !w.playing);
        }
    }
}

/// The new number can come with the hold already. The channel waits for the
/// voice then, and moves once.
#[test]
fn a_hold_with_another_number_moves_the_channel_with_the_voice_only() {
    for (mut w, wide) in talks() {
        w.offered(2, &describe(101, "sendrecv", &full(wide)));
        let before = (w.starts, w.stops);
        let held = w.offered(3, &describe(102, "sendonly", &renumbered()));
        agreed(&held, 99, "AMR-WB", "recvonly");
        assert_eq!((w.starts, w.stops), before);
        let talk = w.offered(4, &describe(103, "sendrecv", &renumbered()));
        agreed(&talk, 99, "AMR-WB", "sendrecv");
        assert_eq!((w.starts, w.stops), (before.0 + 1, before.1 + 1));
        // Held and back under the old number: nothing to do, nothing done.
        w.offered(5, &describe(104, "sendonly", &full(wide)));
        w.offered(6, &describe(105, "sendrecv", &renumbered()));
        assert_eq!((w.starts, w.stops), (before.0 + 1, before.1 + 1));
        assert!(w.playing && w.count("BYE ") == 0);
    }
}

/// A modem which refuses the end of the old sound gets no new one: the call
/// ends, and so does one whose new sound is refused.
#[test]
fn a_channel_which_does_not_move_ends_the_call_honestly() {
    for stops in [false, true] {
        for (mut w, wide) in talks() {
            w.offered(2, &describe(101, "sendrecv", &full(wide)));
            w.offered(3, &describe(102, "sendonly", &full(wide)));
            w.lines();
            let starts = w.starts;
            let (talk, ack) = w.asked(4, &describe(103, "sendrecv", &renumbered()));
            agreed(&talk, 99, "AMR-WB", "sendrecv");
            w.packet(&ack);
            w.deliver();
            if stops {
                w.plan(true);
                w.deliver();
            }
            w.plan(false);
            w.settle();
            assert_eq!(w.starts, starts, "no new sound");
            assert!(!w.playing || !stops);
            let lines = w.lines();
            assert!(
                lines.iter().any(|l| l.starts_with("1-41 ended")),
                "{lines:?}"
            );
            assert_eq!(w.count("BYE "), 1);
        }
    }
}

fn only(
    list: &[(u8, &'static str, &'static str)],
    pt: u8,
) -> Vec<(u8, &'static str, &'static str)> {
    let tone = |name: &str| name == "telephone-event/16000";
    list.iter()
        .filter(|(n, name, _)| *n == pt || tone(name))
        .copied()
        .collect()
}

/// Another codec would need a new channel in the middle of the call, and no
/// source shows how. It is refused without one command to the modem, and the
/// call goes on, held or not, with whatever the next offer says.
#[test]
fn an_offer_without_the_codec_in_use_changes_nothing() {
    let slim: &[_] = &[(102, "AMR/8000", ""), (100, "telephone-event/8000", "0-15")];
    for (mut w, wide) in talks() {
        // The address of the other side first, which is not the point here.
        w.offered(2, &describe(101, "sendrecv", &full(wide)));
        w.lines();
        let padded = [(wide, "AMR-WB/16000", "octet-align=1")];
        let foreign = [(126, "EVS/16000", ""), (8, "PCMA/8000", "")];
        let before = (w.starts, w.stops);
        let mut seq = 2;
        for mode in ["sendrecv", "sendonly"] {
            for other in [slim, &padded, &foreign] {
                seq += 2;
                let refused = w.offered(seq, &describe(100 + seq, "sendrecv", other));
                assert!(refused.starts_with("SIP/2.0 488 "), "{refused}");
                assert!(w.lines().is_empty() && w.count("BYE ") == 0);
                assert_eq!((w.starts, w.stops, w.playing), (before.0, before.1, true));
                let next = w.offered(seq + 1, &describe(101 + seq, mode, &full(wide)));
                let mirrored = if mode == "sendrecv" { mode } else { "recvonly" };
                agreed(&next, wide, "AMR-WB", mirrored);
                w.lines();
            }
        }
        assert_eq!((w.starts, w.stops, w.playing), (before.0, before.1, true));
    }
}

/// The codec in use wins over the order of the offer, and the answer names no
/// other one.
#[test]
fn the_codec_in_use_goes_before_the_order_of_the_offer() {
    for (mut w, wide) in talks() {
        let mut list = full(wide);
        let at = list.iter().position(|(pt, ..)| *pt == wide).unwrap();
        let used = list.remove(at);
        list.push(used);
        for (seq, mode, mirrored) in [(2, "sendonly", "recvonly"), (3, "sendrecv", "sendrecv")] {
            let answer = w.offered(seq, &describe(100 + seq, mode, &list));
            agreed(&answer, wide, "AMR-WB", mirrored);
        }
        assert!(w.playing);
    }
}

/// The other side did not take the first codec of our offer. When it offers our
/// own list back, the answer still is the one it chose.
#[test]
fn the_choice_of_the_other_side_outlives_a_hold() {
    for slot in [Slot::One, Slot::Two] {
        let (mut w, offer) = World::placed(slot, |offer| {
            let line = |l: &str| {
                Some(
                    l.strip_prefix("a=rtpmap:")?
                        .split_once(" AMR/")?
                        .0
                        .to_owned(),
                )
            };
            let pt = offer.lines().find_map(line).unwrap();
            // The answer to a list which has narrowband only.
            let media = offer.lines().find(|l| l.starts_with("m=audio ")).unwrap();
            answer(
                &offer.replace(media, &format!("m=audio 1234 RTP/AVP {pt}")),
                10,
            )
        });
        assert!(offer.contains(" AMR-WB/"), "{offer}");
        let chosen = body_format(&w.peer);
        assert_ne!(chosen, body_format(&offer));
        for (seq, mode, mirrored) in [(2, "sendonly", "recvonly"), (3, "sendrecv", "sendrecv")] {
            let back = offer
                .replace("2001:db8::1", "2001:db8::8")
                .replace("a=sendrecv", &format!("a={mode}"));
            let answer = w.offered(seq, &back);
            agreed(&answer, chosen, "AMR", mirrored);
        }
        assert!(w.playing);
    }
}

fn body_format(sdp: &str) -> u8 {
    let media = sdp.lines().find(|l| l.starts_with("m=audio ")).unwrap();
    media.split(' ').nth(3).unwrap().parse().unwrap()
}

/// Our own hold, with offers of the other side in between, and a network
/// which answers with the version it already had.
#[test]
fn a_hold_from_both_sides_ends_with_the_codec_in_use() {
    for answered in [1, 200] {
        for (mut w, wide) in talks() {
            w.lines();
            let reply_with = |w: &mut World, mode: &str| {
                let request = w.last("INVITE ");
                let sdp = answer(body(&request), 77)
                    .replace(" 1 IN IP6", &format!(" {answered} IN IP6"))
                    .replace("a=sendrecv", &format!("a={mode}"));
                w.packet(&reply(&request, 200, "", &sdp));
                w.settle();
            };
            w.command("hold 1-41");
            assert!(w.last("INVITE ").contains("a=sendonly\r\n"));
            reply_with(&mut w, "recvonly");
            assert_eq!(w.lines(), ["1-41 held manual"]);
            assert!(!w.playing);
            // The other side holds as well, and lets go again.
            let both = w.offered(3, &describe(101, "sendonly", &full(wide)));
            agreed(&both, wide, "AMR-WB", "inactive");
            let less = w.offered(4, &describe(102, "sendonly", &narrow(wide)));
            agreed(&less, wide, "AMR-WB", "inactive");
            let free = w.offered(5, &describe(101, "sendrecv", &full(wide)));
            agreed(&free, wide, "AMR-WB", "sendonly");
            assert!(!w.playing, "our hold stays");
            w.lines();
            w.command("accept 1-41");
            let resume = w.last("INVITE ");
            assert!(resume.contains("a=sendrecv\r\n"));
            reply_with(&mut w, "sendrecv");
            assert_eq!(w.lines(), ["1-41 active"]);
            assert!(w.playing && w.count("BYE ") == 0);
            agreed(
                &w.offered(6, &describe(101, "sendrecv", &full(wide))),
                wide,
                "AMR-WB",
                "sendrecv",
            );
            assert!(w.playing);
        }
    }
}
