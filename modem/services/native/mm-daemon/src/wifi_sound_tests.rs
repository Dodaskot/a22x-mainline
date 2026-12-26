// SPDX-License-Identifier: GPL-2.0-or-later
//! The service against the real reader of the other process.
use super::*;
use a22x_ims_rtp::{amr::Codec, stream::Way};
use a22x_ims_runtime::service::dispatch::cp::Selection;
use a22x_wifi_voice::link::{connect, parse, receive, say, Order};
use std::{
    cell::RefCell,
    fs,
    io::ErrorKind,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::net::UnixDatagram,
    },
    path::PathBuf,
    rc::Rc,
    sync::atomic::{AtomicU32, Ordering},
};

struct Port(UnixDatagram);

impl Socket for Port {
    fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
    fn recv(&mut self, _: &mut [u8]) -> io::Result<Option<usize>> {
        Err(ErrorKind::Unsupported.into())
    }
    fn send(&mut self, _: &[u8]) -> io::Result<()> {
        Err(ErrorKind::Unsupported.into())
    }
}

/// The other process. Most tests own the service end as well.
pub(crate) struct Lab {
    voice: Voice,
    path: PathBuf,
    process: Option<OwnedFd>,
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

static NEXT: AtomicU32 = AtomicU32::new(0);

impl Lab {
    fn new() -> Self {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("a22x-voice-{}-{n}", std::process::id());
        let path = std::env::temp_dir().join(name);
        Self {
            voice: Voice::open(&path).unwrap(),
            path,
            process: None,
        }
    }

    /// The service end belongs to somebody else.
    pub(crate) fn shared() -> (Self, Rc<RefCell<Voice>>) {
        let mut lab = Self::with("amrwb,amr");
        let path = std::env::temp_dir().join(format!("{}-2", lab.path.display()));
        let voice = std::mem::replace(&mut lab.voice, Voice::open(&path).unwrap());
        let _ = fs::remove_file(path);
        (lab, Rc::new(RefCell::new(voice)))
    }

    fn with(codecs: &str) -> Self {
        let mut lab = Self::new();
        lab.arrive();
        lab.say(&format!("ready 1 codecs={codecs}"));
        lab
    }

    fn arrive(&mut self) {
        self.process = Some(connect(&self.path).unwrap());
    }

    fn say(&mut self, text: &str) {
        say(self.process.as_ref().unwrap(), text).unwrap();
        self.voice.poll(|_| true);
    }

    /// Everything which the process gets now, and its sockets.
    fn heard(&self) -> Vec<(String, Vec<UnixDatagram>)> {
        self.heard_of(&self.voice)
    }

    fn heard_of(&self, voice: &Voice) -> Vec<(String, Vec<UnixDatagram>)> {
        let mut out = Vec::new();
        let process = self.process.as_ref().unwrap();
        // The service has written already, so a mark ends the reading.
        let link = voice.peer.as_ref().map(|p| &p.link);
        link.unwrap().send("mark", &[]).unwrap();
        loop {
            let (line, sockets) = receive(process).unwrap();
            if line == "mark" {
                return out;
            }
            assert!(parse(&line).is_some(), "{line}");
            out.push((line, sockets));
        }
    }

    pub(crate) fn answer(&self, voice: &mut Voice, text: &str) {
        say(self.process.as_ref().unwrap(), text).unwrap();
        voice.poll(|_| true);
    }

    /// Killed, and started again by the session.
    pub(crate) fn dies(&mut self, voice: &mut Voice) {
        self.process = None;
        voice.poll(|_| true);
    }
    pub(crate) fn returns(&mut self, voice: &mut Voice, path: &std::path::Path) {
        self.process = Some(connect(path).unwrap());
        voice.poll(|_| true);
        self.answer(voice, "ready 1 codecs=amrwb,amr");
    }
    pub(crate) fn place(&self) -> PathBuf {
        self.path.clone()
    }

    fn words(&self) -> Vec<String> {
        self.words_of(&self.voice)
    }

    pub(crate) fn words_of(&self, voice: &Voice) -> Vec<String> {
        let heard = self.heard_of(voice);
        heard.into_iter().map(|(line, _)| line).collect()
    }
}

pub(crate) fn sound() -> Sound {
    Sound {
        local: "2001:db8::1".parse().unwrap(),
        remote: ("2001:db8::9".parse().unwrap(), 4800),
        codec: Some(Selection {
            payload: 116,
            rate: 16000,
            mode_mask: 0x1ff,
            event: Some(111),
        }),
        aligned: false,
        frames: 1,
        reports: true,
        send: true,
        receive: true,
        incoming: false,
    }
}

pub(crate) fn ports() -> (Ports, [UnixDatagram; 2]) {
    let [(a, b), (c, d)] = [(); 2].map(|()| UnixDatagram::pair().unwrap());
    ([Box::new(Port(a)), Box::new(Port(c))], [b, d])
}

#[test]
fn a_call_begins_with_its_terms_and_two_sockets() {
    let mut lab = Lab::with("amrwb,amr");
    assert!(lab.voice.ready() && !lab.voice.plays());
    lab.voice.mute(true);
    let (near, far) = ports();
    assert!(lab.voice.start(&sound(), near));
    let mut heard = lab.heard().into_iter();
    // The place first, so that no word goes to a wrong one.
    assert_eq!(heard.next().unwrap().0, "route quiet");
    let (line, sockets) = heard.next().unwrap();
    let Some(Order::Start(s, way)) = parse(&line) else {
        panic!("{line}")
    };
    assert_eq!((s.format.codec, s.format.aligned), (Codec::Wide, false));
    assert_eq!((s.format.modes, s.limit, s.frames), (0, 8, 1));
    assert_eq!((s.speech, s.tones), ([116; 2], Some([111; 2])));
    assert!(s.reports && s.name.len() == 16);
    let both = Way {
        send: true,
        receive: true,
    };
    assert!(way == both);
    // The first is the one of the media.
    let [media, reports] = <[_; 2]>::try_from(sockets).unwrap();
    for (own, other, text) in [(&media, &far[0], "media"), (&reports, &far[1], "reports")] {
        own.send(text.as_bytes()).unwrap();
        let mut data = [0; 16];
        let size = other.recv(&mut data).unwrap();
        assert_eq!(&data[..size], text.as_bytes());
    }
    let rest: Vec<_> = heard.map(|(line, _)| line).collect();
    assert_eq!(rest, ["mute 1"]);
    // Nothing is settled before the process has opened the microphone.
    assert_eq!(lab.voice.result(), None);
    lab.say("started");
    assert_eq!((lab.voice.result(), lab.voice.result()), (Some(true), None));
    assert!(lab.voice.key(b'#') && !lab.voice.key(b' '));
    lab.voice.hold(true);
    lab.voice.hold(false);
    lab.voice.route(Route::Loud);
    lab.voice.route(Route::Loud);
    lab.voice.stop();
    lab.voice.stop();
    assert!(!lab.voice.key(b'1'));
    let words = lab.words();
    assert_eq!(
        words,
        [
            "key #",
            "way recvonly",
            "way sendrecv",
            "route loud",
            "stop"
        ]
    );
}

#[test]
fn a_restricted_or_unknown_codec_is_said_or_refused() {
    let mut lab = Lab::with("amrwb,amr");
    let mut narrow = sound();
    narrow.codec = Some(Selection {
        payload: 96,
        rate: 8000,
        mode_mask: 0b1001_0101,
        event: None,
    });
    (narrow.aligned, narrow.send, narrow.frames) = (true, false, 2);
    assert!(lab.voice.start(&narrow, ports().0));
    let line = &lab.words()[1];
    let head = "start codec=amr aligned=1 modes=149 send=96 hear=96 send-key=- hear-key=- frames=2 limit=7 reports=1 name=";
    assert!(line.starts_with(head), "{line}");
    assert!(line.ends_with(" way=recvonly"));
    for codec in [
        None,
        narrow.codec.map(|c| Selection { mode_mask: 0, ..c }),
        narrow.codec.map(|c| Selection { rate: 9000, ..c }),
    ] {
        assert!(!lab.voice.start(&Sound { codec, ..narrow }, ports().0));
        assert!(!lab.voice.plays());
    }
}

/// Without both codecs an offer would promise too much.
#[test]
fn only_a_known_user_with_both_codecs_can_serve() {
    for codecs in ["", "amr", "amrwb", "amrwb,evs"] {
        let mut lab = Lab::with(codecs);
        assert!(!lab.voice.ready());
        assert!(!lab.voice.start(&sound(), ports().0));
    }
    let mut lab = Lab::new();
    lab.arrive();
    lab.voice.poll(|_| false);
    assert!(lab.voice.peer.is_none());
    // A name which is no socket belongs to somebody else.
    let path = std::env::temp_dir().join(format!("a22x-voice-file-{}", std::process::id()));
    fs::write(&path, "x").unwrap();
    assert!(Voice::open(&path).is_err() && path.exists());
    fs::remove_file(path).unwrap();
}

#[test]
fn a_failure_or_the_end_of_the_process_is_an_answer() {
    let mut lab = Lab::with("amrwb,amr");
    assert!(lab.voice.start(&sound(), ports().0));
    lab.say("failed microphone");
    assert_eq!(lab.voice.result(), Some(false));
    assert!(!lab.voice.plays() && lab.voice.ready());

    assert!(lab.voice.start(&sound(), ports().0));
    lab.process = None;
    lab.voice.poll(|_| true);
    assert_eq!(lab.voice.result(), Some(false));
    assert!(!lab.voice.plays() && !lab.voice.ready());
    // A new one is welcome, and a second one during a call is not.
    lab.arrive();
    lab.say("ready 1 codecs=amr,amrwb");
    assert!(lab.voice.start(&sound(), ports().0));
    let _second = connect(&lab.path).unwrap();
    lab.voice.poll(|_| true);
    assert!(lab.voice.plays() && lab.voice.ready());
}

#[test]
fn the_ringing_tone_gives_way_to_the_call_or_ends_with_it() {
    let mut lab = Lab::with("amrwb,amr");
    lab.voice.ring(true);
    lab.voice.ring(true);
    lab.voice.ring(false);
    lab.voice.ring(false);
    assert_eq!(lab.words(), ["route quiet", "ring 1", "stop"]);
    lab.voice.ring(true);
    assert!(lab.voice.start(&sound(), ports().0));
    // The controller ends the tone after the media have begun.
    lab.voice.ring(false);
    let words = lab.words();
    assert_eq!(words[0], "ring 1");
    assert!(words[1].starts_with("start ") && words.len() == 2);
}

#[test]
fn the_health_belongs_to_the_present_call_only() {
    let mut lab = Lab::with("amrwb,amr");
    let line = "health played=137 lost=3 late=1 silence=2 dead=0 bye=0 deaf=0";
    lab.say(line);
    assert_eq!(lab.voice.health(), None);
    assert!(lab.voice.start(&sound(), ports().0));
    lab.say("started");
    assert_eq!(lab.voice.health(), None);
    lab.say(line);
    let first = Health {
        played: 137,
        lost: 3,
        late: 1,
        silence: 2,
        ..Health::default()
    };
    assert_eq!(lab.voice.health(), Some(first));
    for bad in ["health", "health played=x", "health lost=1 played=2"] {
        lab.say(bad);
        assert_eq!(lab.voice.health(), Some(first));
    }
    assert!(lab.voice.start(&sound(), ports().0));
    assert_eq!(lab.voice.health(), None);
    lab.voice.stop();
    lab.say(line);
    assert_eq!(lab.voice.health(), None);
}

/// The controller reads the same words as from the helper of the modem.
#[test]
fn a_headset_is_asked_once_and_answers_for_its_own_request() {
    let address = |s: &str| Address::parse(s).unwrap();
    let (a, b) = (address("00:11:22:33:44:55"), address("00:11:22:33:44:66"));
    let mut lab = Lab::with("amrwb,amr");
    // Before there is a sound nothing moves.
    lab.voice.route(Route::Headset(41, a));
    assert!(lab.words().is_empty() && lab.voice.headset().is_none());
    assert!(lab.voice.start(&sound(), ports().0));
    let words = lab.words();
    assert_eq!(words[0], "route headset 41 00:11:22:33:44:55");
    lab.voice.route(Route::Headset(41, a));
    assert!(lab.words().is_empty() && lab.voice.headset().is_none());
    for other in ["route 40 active", "route 41 up", "route active"] {
        lab.say(other);
        assert_eq!(lab.voice.headset(), None);
    }
    lab.say("route 41 active");
    assert_eq!(lab.voice.headset().as_deref(), Some("41 active"));
    // It went out of range: the process has moved the call already.
    lab.say("route 41 reverted");
    assert_eq!(lab.voice.headset().as_deref(), Some("41 reverted"));
    lab.voice.route(Route::Quiet);
    lab.voice.route(Route::Headset(42, b));
    assert_eq!(lab.voice.headset(), None);
    lab.say("route 41 active");
    assert_eq!(lab.voice.headset(), None);
    assert_eq!(
        lab.words(),
        ["route quiet", "route headset 42 00:11:22:33:44:66"]
    );
    lab.voice.route(Route::Rest);
    assert_eq!(lab.voice.end_headset().as_deref(), Some("42 reverted"));
    assert_eq!((lab.voice.end_headset(), lab.voice.headset()), (None, None));
    // Nobody was named: refused at once, and the call stays.
    lab.voice.route(Route::Loud);
    let stays = lab.voice.refuse(43);
    assert!(stays == Route::Loud);
    assert_eq!(lab.voice.headset().as_deref(), Some("43 reverted"));
}

/// The peer still rings: its tone moves to the headset, and the call finds
/// its place there with the answer, without another word about it.
#[test]
fn a_headset_which_comes_while_it_rings_keeps_the_call() {
    let headset = Address::parse("00:11:22:33:44:55").unwrap();
    let mut lab = Lab::with("amrwb,amr");
    lab.voice.ring(true);
    assert_eq!(lab.words(), ["route quiet", "ring 1"]);
    lab.voice.route(Route::Headset(41, headset));
    assert_eq!(lab.words(), ["route headset 41 00:11:22:33:44:55"]);
    lab.say("route 41 active");
    assert_eq!(lab.voice.headset().as_deref(), Some("41 active"));
    lab.voice.ring(false);
    assert!(lab.voice.start(&sound(), ports().0));
    assert!(!lab.words().iter().any(|w| w.starts_with("route")));
    assert_eq!(lab.voice.headset().as_deref(), Some("41 active"));
    // Without an answer the devices go back as after a call.
    lab.voice.stop();
    lab.voice.route(Route::Rest);
    assert_eq!(lab.words().last().map(String::as_str), Some("route rest"));
}

/// The peer still rings when the process ends: its tone comes back.
#[test]
fn a_ringing_peer_is_heard_again_after_a_lost_process() {
    let mut lab = Lab::with("amrwb,amr");
    lab.voice.ring(true);
    assert_eq!(lab.words(), ["route quiet", "ring 1"]);
    lab.process = None;
    lab.voice.poll(|_| true);
    lab.arrive();
    lab.say("ready 1 codecs=amrwb,amr");
    assert_eq!(lab.words(), ["route quiet", "ring 1"]);
    lab.voice.ring(false);
    assert_eq!(lab.words(), ["stop"]);
    // Nothing rings any more.
    lab.process = None;
    lab.voice.poll(|_| true);
    lab.arrive();
    lab.say("ready 1 codecs=amrwb,amr");
    assert!(lab.words().is_empty());
}
