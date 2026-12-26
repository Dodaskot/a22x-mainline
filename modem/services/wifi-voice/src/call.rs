// SPDX-License-Identifier: GPL-2.0-or-later
//! One call: three threads around one RTP stream. The microphone and the
//! speaker block in the sound server and so give the pace. The third one
//! listens to the network.
use crate::{
    codec::{Decoder, Encoder, Kit},
    sound::{Desk, Microphone, Seat, Speaker},
};
use a22x_ims_rtp::{
    jitter::{Counts, Play},
    stream::{ntp, Seed, Settings, Stream, Way},
};
use std::{
    fs::File,
    io::{self, ErrorKind, Read},
    os::unix::net::UnixDatagram,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime},
};

/// The network thread looks after the reports and the end this often.
const PACE: Duration = Duration::from_millis(100);
/// More than any packet of a call.
const PACKET: usize = 2048;

struct Shared {
    stream: Mutex<Stream>,
    began: Instant,
    muted: AtomicBool,
    over: AtomicBool,
    /// The sound server went away, or never let us in.
    deaf: AtomicBool,
}

impl Shared {
    fn stream(&self) -> MutexGuard<'_, Stream> {
        // A panic elsewhere ends the call anyway.
        self.stream.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn now(&self) -> u64 {
        self.began.elapsed().as_nanos() as u64 + 1
    }
    fn over(&self) -> bool {
        self.over.load(Ordering::Relaxed)
    }
    fn fail(&self) {
        self.deaf.store(true, Ordering::Relaxed);
        self.over.store(true, Ordering::Relaxed);
    }
}

pub struct Call {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

/// How the call goes, for the service. No sound and no address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Health {
    pub counts: Counts,
    /// Seconds without media, and without media and reports.
    pub silence: (u64, u64),
    pub farewell: bool,
    pub deaf: bool,
}

fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut out = [0; N];
    File::open("/dev/urandom")?.read_exact(&mut out)?;
    Ok(out)
}

fn wall() -> u64 {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    ntp(now.map_or(0, |d| d.as_nanos() as u64))
}

pub struct Parts {
    pub kit: Kit,
    pub desk: Arc<Desk>,
    pub media: UnixDatagram,
    pub reports: UnixDatagram,
}

impl Call {
    pub fn start(settings: Settings, way: Way, parts: Parts) -> io::Result<Self> {
        let missing = || io::Error::from(ErrorKind::Unsupported);
        if parts.kit.codec != settings.format.codec {
            return Err(missing());
        }
        let [a, b, c, d, e, f, g, h, i, j] = random()?;
        let seed = Seed {
            source: u32::from_ne_bytes([a, b, c, d]),
            sequence: u16::from_ne_bytes([e, f]),
            timestamp: u32::from_ne_bytes([g, h, i, j]),
        };
        let shared = Arc::new(Shared {
            stream: Mutex::new(Stream::new(settings, way, seed, 1)),
            began: Instant::now(),
            muted: AtomicBool::new(false),
            over: AtomicBool::new(false),
            deaf: AtomicBool::new(false),
        });
        let encoder = parts.kit.encoder().ok_or_else(missing)?;
        let decoder = parts.kit.decoder().ok_or_else(missing)?;
        let rate = parts.kit.codec.rate();
        let ear = parts.desk.speaker(rate).ok_or_else(missing)?;
        let mouth = parts.desk.microphone(rate).ok_or_else(missing)?;
        parts.media.set_read_timeout(Some(PACE))?;
        parts.reports.set_nonblocking(true)?;
        let media = parts.media.try_clone()?;
        media.set_write_timeout(Some(PACE))?;
        let mut call = Self {
            shared,
            threads: Vec::new(),
        };
        let samples = parts.kit.samples();
        call.thread("speaker", move |s| {
            speaker(s, decoder, ear);
        })?;
        call.thread("microphone", move |s| {
            microphone(s, encoder, mouth, samples, &media);
        })?;
        call.thread("network", move |s| {
            network(s, &parts.media, &parts.reports);
        })?;
        Ok(call)
    }

    fn thread(&mut self, name: &str, run: impl FnOnce(&Shared) + Send + 'static) -> io::Result<()> {
        let shared = self.shared.clone();
        let thread = std::thread::Builder::new().name(name.into());
        self.threads.push(thread.spawn(move || run(&shared))?);
        Ok(())
    }

    pub fn mute(&self, muted: bool) {
        self.shared.muted.store(muted, Ordering::Relaxed);
    }

    pub fn turn(&self, way: Way) {
        let now = self.shared.now();
        self.shared.stream().turn(way, now);
    }

    /// False if the other side has not agreed to digits.
    pub fn press(&self, key: char) -> bool {
        self.shared.stream().press(key)
    }

    pub fn health(&self) -> Health {
        let now = self.shared.now();
        let stream = self.shared.stream();
        let (media, both) = stream.silence(now);
        Health {
            counts: stream.counts(),
            silence: (media / 1_000_000_000, both / 1_000_000_000),
            farewell: stream.farewell(),
            deaf: self.shared.deaf.load(Ordering::Relaxed),
        }
    }
}

impl Drop for Call {
    /// Every thread wakes up by itself within one frame or PACE.
    fn drop(&mut self) {
        self.shared.over.store(true, Ordering::Relaxed);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn speaker(s: &Shared, mut decoder: Decoder, mut speaker: Seat<dyn Speaker>) {
    while !s.over() {
        let now = s.now();
        let play = s.stream().play(now);
        let sound = match &play {
            Play::Frame(frame) => decoder.decode(Some(frame)),
            Play::Lost | Play::Quiet => decoder.decode(None),
        };
        if !speaker.write(&sound) {
            return s.fail();
        }
    }
}

fn microphone(
    s: &Shared,
    mut encoder: Encoder,
    mut microphone: Seat<dyn Microphone>,
    samples: usize,
    media: &UnixDatagram,
) {
    let mut sound = vec![0; samples];
    while !s.over() {
        if !microphone.read(&mut sound) {
            return s.fail();
        }
        if s.muted.load(Ordering::Relaxed) {
            // The other side hears silence, and not that we are gone.
            sound.fill(0);
        }
        let mode = s.stream().mode();
        let frame = encoder.encode(mode, &sound);
        let packet = s.stream().speak(frame);
        if let Some(packet) = packet {
            // A full or closed tunnel loses a packet, like any network.
            let _ = media.send(&packet);
        }
    }
}

fn network(s: &Shared, media: &UnixDatagram, reports: &UnixDatagram) {
    let mut buffer = [0; PACKET];
    let mut random = File::open("/dev/urandom").ok();
    while !s.over() {
        match media.recv(&mut buffer) {
            Ok(0) => {}
            Ok(size) => {
                let now = s.now();
                s.stream().hear(&buffer[..size], now);
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            // The service has closed the tunnel. It also ends the call.
            Err(_) => std::thread::sleep(PACE),
        }
        while let Ok(size @ 1..) = reports.recv(&mut buffer) {
            let now = s.now();
            s.stream().told(&buffer[..size], now);
        }
        let mut word = [0; 4];
        let fresh = random.as_mut().map(|f| f.read_exact(&mut word));
        if fresh.is_some_and(|r| r.is_ok()) {
            let now = s.now();
            let report = s.stream().report(now, wall(), u32::from_ne_bytes(word));
            if let Some(report) = report {
                let _ = reports.send(&report);
            }
        }
    }
    let now = s.now();
    let last = s.stream().leave(now, wall());
    if let Some(last) = last {
        let _ = reports.send(&last);
    }
}
