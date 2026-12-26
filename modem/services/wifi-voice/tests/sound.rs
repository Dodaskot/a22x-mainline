// SPDX-License-Identifier: GPL-2.0-or-later
//! Real codecs and threads, but no sound card: a microphone which hears a
//! tone, and a speaker which writes down what it plays, both in real time.
use a22x_ims_rtp::{
    amr::{Codec, Format},
    stream::{Settings, Way},
};
use a22x_wifi_voice::{
    call::{Call, Parts},
    codec::{kits, Kit},
    sound::{Desk, Microphone, Sounds, Speaker},
};
use std::{
    f64::consts::TAU,
    os::unix::net::UnixDatagram,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const FRAME: Duration = Duration::from_millis(20);

struct Clock(Instant, u32);

impl Clock {
    fn new() -> Self {
        Self(Instant::now(), 0)
    }
    fn tick(&mut self) {
        self.1 += 1;
        let at = self.0 + FRAME * self.1;
        std::thread::sleep(at.saturating_duration_since(Instant::now()));
    }
}

struct Tone {
    clock: Clock,
    step: f64,
    phase: f64,
}

impl Microphone for Tone {
    fn read(&mut self, sound: &mut [i16]) -> bool {
        self.clock.tick();
        for s in sound {
            self.phase = (self.phase + self.step) % TAU;
            *s = (self.phase.sin() * 8000.0) as i16;
        }
        true
    }
}

struct Paper(Clock, Arc<Mutex<Vec<i16>>>);

impl Speaker for Paper {
    fn write(&mut self, sound: &[i16]) -> bool {
        self.0.tick();
        self.1.lock().unwrap().extend(sound);
        true
    }
}

/// Opens each of the two once more after a change of the place.
struct Room {
    step: f64,
    paper: Arc<Mutex<Vec<i16>>>,
}

impl Sounds for Room {
    fn microphone(&self, _: u32, _: Option<&str>) -> Option<Box<dyn Microphone>> {
        Some(Box::new(Tone {
            clock: Clock::new(),
            step: self.step,
            phase: 0.0,
        }))
    }
    fn speaker(&self, _: u32, _: Option<&str>) -> Option<Box<dyn Speaker>> {
        Some(Box::new(Paper(Clock::new(), self.paper.clone())))
    }
}

/// The part of the energy which this frequency has (Goertzel).
fn share(sound: &[i16], hertz: f64, rate: u32) -> f64 {
    let step = TAU * hertz / f64::from(rate);
    let (mut a, mut b, mut all) = (0.0, 0.0, 0.0);
    for (i, s) in sound.iter().enumerate() {
        let (x, w) = (f64::from(*s), step * i as f64);
        a += x * w.cos();
        b += x * w.sin();
        all += x * x;
    }
    2.0 * (a * a + b * b) / (all * sound.len() as f64)
}

fn volume(sound: &[i16]) -> f64 {
    let sum: f64 = sound.iter().map(|s| f64::from(*s).powi(2)).sum();
    (sum / sound.len() as f64).sqrt()
}

fn kit(codec: Codec) -> Kit {
    let all = kits();
    let found = all.into_iter().find(|k| k.codec == codec);
    found.expect("the codec libraries are part of this test")
}

fn both(codec: Codec) {
    let rate = codec.rate();
    let wires = [0, 1].map(|_| UnixDatagram::pair().unwrap());
    let [(m0, m1), (r0, r1)] = wires;
    let mut papers = Vec::new();
    let mut side = |hertz: f64, media, reports, flip: bool| {
        let paper = Arc::new(Mutex::new(Vec::new()));
        papers.push(paper.clone());
        let turn = |a: u8, b: u8| if flip { [b, a] } else { [a, b] };
        let settings = Settings {
            format: Format {
                codec,
                aligned: false,
                modes: 0,
            },
            speech: turn(104, 98),
            tones: Some(turn(105, 99)),
            frames: 1,
            limit: codec.best(),
            reports: true,
            name: "lab".into(),
        };
        let parts = Parts {
            kit: kit(codec),
            desk: Arc::new(Desk::new(Box::new(Room {
                step: TAU * hertz / f64::from(rate),
                paper,
            }))),
            media,
            reports,
        };
        let way = Way {
            send: true,
            receive: true,
        };
        Call::start(settings, way, parts).unwrap()
    };
    let a = side(440.0, m0, r0, false);
    let b = side(1000.0, m1, r1, true);
    std::thread::sleep(Duration::from_millis(3000));
    let heard = |i: usize| papers[i].lock().unwrap().clone();
    let last = |sound: &[i16]| sound[sound.len() - rate as usize..].to_vec();
    let at_b = last(&heard(1));
    let at_a = last(&heard(0));
    // The codecs change a pure tone a little, but do not mix up two calls.
    assert!(
        share(&at_b, 440.0, rate) > 0.8,
        "{}",
        share(&at_b, 440.0, rate)
    );
    assert!(
        share(&at_a, 1000.0, rate) > 0.8,
        "{}",
        share(&at_a, 1000.0, rate)
    );
    assert!(share(&at_b, 1000.0, rate) < 0.05);
    assert!(
        (3000.0..9000.0).contains(&volume(&at_b)),
        "{}",
        volume(&at_b)
    );
    let health = b.health();
    assert!(health.counts.lost <= 3 && !health.deaf, "{health:?}");
    assert_eq!(health.silence, (0, 0));
    // Mute is silence with packets, not the end of them.
    a.mute(true);
    std::thread::sleep(Duration::from_millis(1500));
    let sound = heard(1);
    let quiet = &sound[sound.len() - rate as usize / 2..];
    assert!(volume(quiet) < 60.0, "{}", volume(quiet));
    assert_eq!(b.health().silence, (0, 0));
    assert!(a.press('5') && !a.press('x'));
    // The end of one side reaches the other in its last report.
    drop(a);
    std::thread::sleep(Duration::from_millis(1300));
    let health = b.health();
    assert!(health.farewell && health.silence.0 >= 1, "{health:?}");
    // What nobody sends fades away instead of repeating for ever.
    let sound = heard(1);
    assert!(volume(&sound[sound.len() - rate as usize / 5..]) < 300.0);
}

#[test]
fn two_calls_with_amr() {
    both(Codec::Narrow);
}

#[test]
fn two_calls_with_amr_wb() {
    both(Codec::Wide);
}

/// Every mode has the size of its type, and a wrong one is refused.
#[test]
fn every_speech_mode_is_encoded_and_decoded() {
    for codec in [Codec::Narrow, Codec::Wide] {
        let kit = kit(codec);
        let (mut encoder, mut decoder) = (kit.encoder().unwrap(), kit.decoder().unwrap());
        let sound: Vec<i16> = (0..kit.samples()).map(|i| (i as i16 % 40) * 200).collect();
        for mode in 0..=codec.best() {
            let frame = encoder.encode(mode, &sound).unwrap();
            assert!(frame.speech(codec));
            assert_eq!(frame.store()[0] >> 3, mode);
            assert_eq!(decoder.decode(Some(&frame)).len(), kit.samples());
        }
        assert!(encoder.encode(codec.best() + 1, &sound).is_none());
        assert!(encoder.encode(0, &sound[1..]).is_none());
    }
}
