// SPDX-License-Identifier: GPL-2.0-or-later
//! The devices of a call: a sound server with the cards of the phone, and a
//! helper process with the words and the socket of the real one.
use a22x_wifi_voice::{
    headset::Link,
    route::{Pace, Router, Target, Tools, PACE},
    sound::{Desk, Microphone, Sounds, Speaker},
};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{channel, Receiver, Sender},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// What `pactl` of PipeWire prints for this phone.
struct Card {
    profile: String,
    plugged: bool,
    asked: Vec<String>,
    /// Another shape: one output with ports.
    ports: bool,
    port: String,
}

impl Card {
    fn device(&self) -> &str {
        let list = self.profile.split_once('(').unwrap().1;
        ["Speaker", "Earpiece", "Headphones"]
            .into_iter()
            .find(|d| list.contains(d))
            .unwrap()
    }

    fn cards(&self) -> String {
        let wired = if self.plugged { "yes" } else { "no" };
        let profiles = if self.ports {
            "\t\tHiFi: Play (sinks: 1, sources: 1, priority: 8000, available: yes)\n".into()
        } else {
            format!(
                "\t\tHiFi (Headphones, Headset): Play (sinks: 1, sources: 1, priority: 8400, available: {wired})\n\
                 \t\tHiFi (Mic, Speaker): Play (sinks: 1, sources: 1, priority: 8200, available: yes)\n\
                 \t\tHiFi (Earpiece, Mic): Play (sinks: 1, sources: 1, priority: 8150, available: yes)\n"
            )
        };
        format!(
            "Card #50\n\tName: alsa_card.platform-sound\n\tDriver: alsa\n\tProperties:\n\
             \t\tdevice.name = \"alsa_card.platform-sound\"\n\tProfiles:\n\t\toff: Off (sinks: 0, sources: 0, priority: 0, available: yes)\n\
             {profiles}\tActive Profile: {}\n\tPorts:\n\t\t[Out] Speaker: Speaker (type: Speaker, priority: 100, available)\n\n\
             Card #80\n\tName: bluez_card.00_11_22_33_44_55\n\tProfiles:\n\t\ta2dp-sink: Music (sinks: 1, sources: 0, priority: 16, available: yes)\n\
             \tActive Profile: a2dp-sink\n",
            self.profile
        )
    }

    fn sinks(&self) -> String {
        let music = "Sink #81\n\tState: IDLE\n\tName: bluez_output.00_11_22_33_44_55.1\n\tPorts:\n\
                     \t\theadset-output: Headset (type: Headset, priority: 0, available)\n\tActive Port: headset-output\n";
        if self.ports {
            return format!(
                "{music}\nSink #60\n\tName: alsa_output.platform-sound.HiFi__sink\n\tPorts:\n\
                 \t\t[Out] Headphones: H (type: Headphones, priority: 200, not available)\n\
                 \t\t[Out] Speaker: S (type: Speaker, priority: 100, availability unknown)\n\
                 \t\t[Out] Earpiece: E (type: Earpiece, priority: 50, availability unknown)\n\
                 \tActive Port: {}\n",
                self.port
            );
        }
        let d = self.device();
        format!(
            "{music}\nSink #60\n\tName: alsa_output.platform-sound.HiFi__{d}__sink\n\tPorts:\n\
             \t\t[Out] {d}: {d} (type: {d}, priority: 100, available)\n\tActive Port: [Out] {d}\n"
        )
    }
}

type Shared = Arc<Mutex<Card>>;

struct Fake(Shared);

impl Tools for Fake {
    fn ask(&mut self, words: &[&str]) -> Option<String> {
        let mut card = self.0.lock().unwrap();
        match words {
            ["list", "cards"] => Some(card.cards()),
            ["list", "sinks"] => Some(card.sinks()),
            ["list", "short", "sources"] => Some(
                "1\tbluez_input.00:11:22:33:44:55\tPipeWire\ts16le 1ch 16000Hz\tIDLE\n\
                 2\talsa_output.platform-sound.HiFi__Speaker__sink.monitor\tPipeWire\ts32le 2ch 48000Hz\tIDLE\n\
                 3\talsa_input.platform-sound.HiFi__Mic__source\tPipeWire\ts32le 2ch 48000Hz\tIDLE\n"
                    .into(),
            ),
            ["set-card-profile", name, profile] => {
                assert_eq!(*name, "alsa_card.platform-sound");
                card.asked.push((*profile).into());
                card.profile = (*profile).into();
                Some(String::new())
            }
            ["set-sink-port", _, port] => {
                card.asked.push((*port).into());
                card.port = (*port).into();
                Some(String::new())
            }
            other => panic!("{other:?}"),
        }
    }
    fn link(&mut self, address: &str) -> Option<Link> {
        Link::start(&helper(), address).ok()
    }
}

fn helper() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/helper.py")
}

/// The names under which the streams were opened, in order.
struct Room(Arc<Mutex<Vec<String>>>);
struct Dull;

impl Microphone for Dull {
    fn read(&mut self, sound: &mut [i16]) -> bool {
        std::thread::sleep(Duration::from_millis(20));
        sound.fill(7);
        true
    }
}
impl Speaker for Dull {
    fn write(&mut self, _: &[i16]) -> bool {
        std::thread::sleep(Duration::from_millis(20));
        true
    }
}
impl Sounds for Room {
    fn microphone(&self, _: u32, _: Option<&str>) -> Option<Box<dyn Microphone>> {
        Some(Box::new(Dull))
    }
    fn speaker(&self, _: u32, device: Option<&str>) -> Option<Box<dyn Speaker>> {
        let name = device.unwrap_or("default");
        self.0.lock().unwrap().push(name.into());
        Some(Box::new(Dull))
    }
}

struct Phone {
    card: Shared,
    opened: Arc<Mutex<Vec<String>>>,
    orders: Option<Sender<Target>>,
    words: Receiver<(u64, &'static str)>,
    router: Option<JoinHandle<()>>,
    over: Arc<AtomicBool>,
    streams: Vec<JoinHandle<()>>,
    /// The last sample of the microphone.
    heard: Arc<AtomicU32>,
}

impl Phone {
    fn new(rate: u32, change: impl FnOnce(&mut Card)) -> Self {
        let mut card = Card {
            profile: "HiFi (Mic, Speaker)".into(),
            plugged: false,
            asked: Vec::new(),
            ports: false,
            port: "[Out] Speaker".into(),
        };
        change(&mut card);
        let card = Arc::new(Mutex::new(card));
        let opened = Arc::new(Mutex::new(Vec::new()));
        let desk = Arc::new(Desk::new(Box::new(Room(opened.clone()))));
        let (orders, targets) = channel();
        let (say, words) = channel();
        let pace = Pace {
            step: Duration::from_millis(10),
            headset: [
                Duration::from_secs(5),
                Duration::from_millis(400),
                Duration::from_secs(2),
            ],
            ..PACE
        };
        let tell = move |number, word| {
            let _ = say.send((number, word));
        };
        let router = Router::new(Fake(card.clone()), desk.clone(), tell, pace);
        let router = std::thread::spawn(move || router.run(&targets));
        let over = Arc::new(AtomicBool::new(false));
        let heard = Arc::new(AtomicU32::new(0));
        let samples = rate as usize / 50;
        let mut mouth = desk.microphone(rate).unwrap();
        let mut ear = desk.speaker(rate).unwrap();
        let (end, last) = (over.clone(), heard.clone());
        let microphone = std::thread::spawn(move || {
            let mut sound = vec![0; samples];
            while !end.load(Ordering::Relaxed) && mouth.read(&mut sound) {
                last.store(sound[samples - 1] as u32, Ordering::Relaxed);
            }
            assert!(end.load(Ordering::Relaxed), "the microphone is gone");
        });
        let end = over.clone();
        let speaker = std::thread::spawn(move || {
            while !end.load(Ordering::Relaxed) && ear.write(&vec![9; samples]) {}
            assert!(end.load(Ordering::Relaxed), "the speaker is gone");
        });
        Self {
            card,
            opened,
            orders: Some(orders),
            words,
            router: Some(router),
            over,
            streams: vec![microphone, speaker],
            heard,
        }
    }

    fn go(&self, target: Target) {
        self.orders.as_ref().unwrap().send(target).unwrap();
    }

    fn headset(&self, number: u64, fault: &str) {
        self.go(Target::Headset(number, format!("00:11:22:33:44:{fault}")));
    }

    fn word(&self) -> (u64, &'static str) {
        self.words.recv_timeout(Duration::from_secs(8)).unwrap()
    }

    fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !done(self) {
            assert!(
                Instant::now() < end,
                "{what}: {:?}",
                self.opened.lock().unwrap()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn on(&self, name: &str) {
        self.until(name, |p| {
            p.opened.lock().unwrap().last().unwrap().contains(name)
        });
    }

    fn hears(&self, sample: u32) {
        self.until("microphone", |p| p.heard.load(Ordering::Relaxed) == sample);
    }

    /// Every change of the phone's card.
    fn end(mut self) -> Vec<String> {
        self.over.store(true, Ordering::Relaxed);
        self.streams.drain(..).for_each(|s| s.join().unwrap());
        self.orders = None;
        self.router.take().unwrap().join().unwrap();
        let card = self.card.lock().unwrap();
        card.asked.clone()
    }
}

const SPEAKER: &str = "HiFi (Mic, Speaker)";
const EARPIECE: &str = "HiFi (Earpiece, Mic)";

#[test]
fn earpiece_and_loudspeaker_are_profiles_of_one_card() {
    let p = Phone::new(16_000, |_| {});
    p.go(Target::Quiet);
    p.on("__Earpiece__");
    p.go(Target::Loud);
    p.on("__Speaker__");
    p.go(Target::Quiet);
    p.on("__Earpiece__");
    p.go(Target::Rest);
    p.on("default");
    // Music has its loudspeaker again.
    assert_eq!(p.end(), [EARPIECE, SPEAKER, EARPIECE, SPEAKER]);
}

#[test]
fn what_is_plugged_in_takes_the_place_of_the_earpiece() {
    let p = Phone::new(16_000, |c| c.plugged = true);
    p.go(Target::Quiet);
    p.on("__Headphones__");
    p.go(Target::Loud);
    p.on("__Speaker__");
    assert_eq!(p.end()[..2], ["HiFi (Headphones, Headset)", SPEAKER]);
}

#[test]
fn one_output_with_ports_works_as_well() {
    let p = Phone::new(16_000, |c| c.ports = true);
    p.go(Target::Quiet);
    p.until("port", |p| p.card.lock().unwrap().port == "[Out] Earpiece");
    p.go(Target::Loud);
    p.until("port", |p| p.card.lock().unwrap().port == "[Out] Speaker");
    p.on("HiFi__sink");
    drop(p.end());
}

fn a_headset(rate: u32, last: u32) {
    let p = Phone::new(rate, |_| {});
    p.go(Target::Quiet);
    p.on("__Earpiece__");
    p.hears(7);
    p.headset(41, "55");
    assert_eq!(p.word(), (41, "active"));
    p.hears(last);
    // The same request again changes nothing.
    p.headset(41, "55");
    p.go(Target::Loud);
    assert_eq!(p.word(), (41, "reverted"));
    p.on("__Speaker__");
    p.hears(7);
    // From one headset to another one.
    p.headset(42, "66");
    assert_eq!(p.word(), (42, "active"));
    p.headset(43, "77");
    assert_eq!(p.word(), (42, "reverted"));
    assert_eq!(p.word(), (43, "active"));
    p.go(Target::Rest);
    assert_eq!(p.word(), (43, "reverted"));
    drop(p.end());
}

#[test]
fn a_headset_takes_the_call_and_gives_it_back() {
    let log = std::env::temp_dir().join(format!("a22x-heard-{}", std::process::id()));
    std::env::set_var("A22X_TEST_HEARD", &log);
    a_headset(16_000, 319);
    // The narrow codec: two samples become one, and one becomes two.
    a_headset(8_000, 318);
    let heard = std::fs::read_to_string(&log).unwrap();
    std::fs::remove_file(log).unwrap();
    let mut heard = heard.lines().map(|l| l.parse::<u32>().unwrap());
    assert!(heard.clone().count() == 6 && heard.all(|n| n > 0 && n % 4 == 0));
}

/// Whatever breaks, the call is on the phone, and never on the loudspeaker.
#[test]
fn a_headset_which_fails_leaves_the_call_on_the_earpiece() {
    for fault in ["01", "02", "03"] {
        let p = Phone::new(16_000, |_| {});
        p.go(Target::Quiet);
        p.on("__Earpiece__");
        p.headset(7, fault);
        assert_eq!(p.word(), (7, "reverted"), "{fault}");
        p.on("__Earpiece__");
        p.hears(7);
        drop(p.end());
    }
    let p = Phone::new(16_000, |_| {});
    p.go(Target::Loud);
    p.headset(8, "04");
    assert_eq!(p.word(), (8, "active"));
    // Out of range in the middle of a word.
    assert_eq!(p.word(), (8, "reverted"));
    p.on("__Earpiece__");
    p.hears(7);
    drop(p.end());
}

#[test]
fn a_newer_order_does_not_wait_for_a_slow_headset() {
    let p = Phone::new(16_000, |_| {});
    p.headset(9, "02");
    std::thread::sleep(Duration::from_millis(150));
    let begin = Instant::now();
    p.go(Target::Loud);
    assert_eq!(p.word(), (9, "reverted"));
    p.on("__Speaker__");
    assert!(begin.elapsed() < Duration::from_secs(2));
    drop(p.end());
}
