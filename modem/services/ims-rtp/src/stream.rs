// SPDX-License-Identifier: GPL-2.0-or-later
//! Both directions of one call: RTP, RTCP and the playout buffer behind two
//! functions for every 20 ms of sound.
use crate::{
    amr::{Codec, Format, Frame},
    jitter::{Buffer, Counts, Play},
    packet::Header,
    rtcp::{self, Block, Report, Sent},
    tone::Keys,
    units, FRAME_NS, SECOND,
};

/// What the SDP exchange and the operator's profile have settled.
#[derive(Clone, Debug)]
pub struct Settings {
    pub format: Format,
    /// Payload types: speech to the other side and from it, and the same of
    /// telephone-event with the clock of this codec.
    pub speech: [u8; 2],
    pub tones: Option<[u8; 2]>,
    /// Frames in one packet, from ptime.
    pub frames: usize,
    /// The highest speech mode of this side, for example from b=AS.
    pub limit: u8,
    /// Without b=RR:0 and b=RS:0.
    pub reports: bool,
    /// Our CNAME, which must not name the user.
    pub name: String,
}

/// Whether sound flows, from the direction attribute of both sides.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Way {
    pub send: bool,
    pub receive: bool,
}

/// Random numbers of this call.
#[derive(Clone, Copy)]
pub struct Seed {
    pub source: u32,
    pub sequence: u16,
    pub timestamp: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Out {
    /// For the port of the media, and for the one of its reports.
    Media,
    Report,
}

/// Received packets of one source (RFC 3550 §A.1, §A.3 and §A.8).
struct Arrivals {
    source: u32,
    base: u32,
    highest: u32,
    received: u32,
    before: (u32, u32),
    transit: Option<i64>,
    /// In 1/16 units.
    jitter: u32,
}

impl Arrivals {
    fn new(h: &Header) -> Self {
        // One cycle up, so that an older packet does not go below zero.
        let first = 0x1_0000 | u32::from(h.sequence);
        Self {
            source: h.source,
            base: first,
            highest: first,
            received: 0,
            before: (0, 0),
            transit: None,
            jitter: 0,
        }
    }

    fn count(&mut self, h: &Header, now_ns: u64, rate: u32) {
        let step = h.sequence.wrapping_sub(self.highest as u16) as i16;
        self.highest = self
            .highest
            .max(self.highest.wrapping_add_signed(step.into()));
        self.received += 1;
        // The difference of two of them does not depend on the start.
        let transit = i64::from((units(now_ns, rate) as u32).wrapping_sub(h.timestamp));
        if let Some(old) = self.transit.replace(transit) {
            let d = ((transit - old) as i32).unsigned_abs();
            let d = d.min(rate);
            self.jitter = (self.jitter + d) - ((self.jitter + 8) >> 4);
        }
    }

    fn block(&mut self) -> Block {
        let expected = self.highest - self.base + 1;
        let (all, got) = (expected - self.before.0, self.received - self.before.1);
        self.before = (expected, self.received);
        let missing = all.saturating_sub(got);
        Block {
            source: self.source,
            fraction: (missing << 8).checked_div(all).unwrap_or(0).min(255) as u8,
            lost: expected as i32 - self.received as i32,
            highest: self.highest - 0x1_0000,
            jitter: self.jitter >> 4,
            last: 0,
            delay: 0,
        }
    }
}

pub struct Stream {
    settings: Settings,
    way: Way,
    seed: Seed,
    began_ns: u64,
    /// Frames of the microphone since the begin, sent or not.
    ticks: u32,
    waiting: Vec<Frame>,
    /// The next packet of speech follows a silence.
    pause: bool,
    packets: u32,
    octets: u32,
    /// Packets since the last report, for the choice of its kind.
    active: bool,
    keys: Keys,
    /// The mode which the other side has asked for.
    mode: Option<u8>,
    arrivals: Option<Arrivals>,
    buffer: Buffer,
    /// The last sender report: its middle time, and when it came.
    report: Option<(u32, u64)>,
    next_ns: Option<u64>,
    first: bool,
    /// The last sign of life of either kind.
    media_ns: u64,
    reports_ns: u64,
    farewell: bool,
}

impl Stream {
    pub fn new(settings: Settings, way: Way, seed: Seed, now_ns: u64) -> Self {
        Self {
            buffer: Buffer::new(settings.format.codec),
            next_ns: settings
                .reports
                .then(|| now_ns + rtcp::pause(true, seed.source)),
            settings,
            way,
            seed,
            began_ns: now_ns,
            ticks: 0,
            waiting: Vec::new(),
            pause: true,
            packets: 0,
            octets: 0,
            active: false,
            keys: Keys::new(6),
            mode: None,
            arrivals: None,
            report: None,
            first: true,
            media_ns: now_ns,
            reports_ns: now_ns,
            farewell: false,
        }
    }

    pub fn codec(&self) -> Codec {
        self.settings.format.codec
    }

    /// The mode of the next encoded frame.
    pub fn mode(&self) -> u8 {
        let limit = self.settings.limit;
        let wanted = self.mode.map_or(limit, |m| m.min(limit));
        self.settings.format.mode(wanted)
    }

    pub fn counts(&self) -> Counts {
        self.buffer.counts()
    }

    /// Hold and its end. Nothing old is played afterwards.
    pub fn turn(&mut self, way: Way, now_ns: u64) {
        if way.receive != self.way.receive {
            self.buffer.restart();
            self.media_ns = now_ns;
        }
        if !way.send {
            self.waiting.clear();
        }
        self.pause = true;
        self.way = way;
    }

    pub fn press(&mut self, key: char) -> bool {
        self.settings.tones.is_some() && self.way.send && self.keys.press(key)
    }

    /// One frame of the encoder. None is a tick without one, as with a muted
    /// microphone or in a silence which the encoder does not describe.
    pub fn speak(&mut self, frame: Option<Frame>) -> Option<Vec<u8>> {
        let step = self.codec().step();
        let now = self
            .seed
            .timestamp
            .wrapping_add(self.ticks.wrapping_mul(step));
        self.ticks = self.ticks.wrapping_add(1);
        if !self.way.send {
            return None;
        }
        if let Some([kind, _]) = self.settings.tones.filter(|_| self.keys.busy()) {
            self.waiting.clear();
            self.pause = true;
            let event = self.keys.next(step)?;
            let began = now.wrapping_sub(u32::from(event.age) * step);
            return Some(self.packet(kind, event.age == 0, began, &event.payload));
        }
        let Some(frame) = frame.filter(Frame::some) else {
            return self.flush(now);
        };
        let quiet = frame.quiet(self.codec());
        self.waiting.push(frame);
        // Comfort noise does not wait for company.
        let full = self.waiting.len() >= self.settings.frames.max(1);
        let out = (full || quiet).then(|| self.flush(now.wrapping_add(step)));
        if quiet {
            self.pause = true;
        }
        out.flatten()
    }

    /// Send what waits. end is the timestamp behind the last frame.
    fn flush(&mut self, end: u32) -> Option<Vec<u8>> {
        let frames = std::mem::take(&mut self.waiting);
        let payload = self.settings.format.pack(None, &frames)?;
        let speech = frames.first()?.speech(self.codec());
        let length = frames.len() as u32 * self.codec().step();
        let marker = speech && std::mem::take(&mut self.pause);
        let kind = self.settings.speech[0];
        Some(self.packet(kind, marker, end.wrapping_sub(length), &payload))
    }

    fn packet(&mut self, kind: u8, marker: bool, timestamp: u32, payload: &[u8]) -> Vec<u8> {
        let header = Header {
            kind,
            marker,
            sequence: self.seed.sequence,
            timestamp,
            source: self.seed.source,
        };
        self.seed.sequence = self.seed.sequence.wrapping_add(1);
        self.packets = self.packets.wrapping_add(1);
        self.octets = self.octets.wrapping_add(payload.len() as u32);
        self.active = true;
        header.write(payload)
    }

    /// One datagram from the port of the media. False: not a packet of this
    /// call. Reports may use the same port (RFC 5761).
    pub fn hear(&mut self, bytes: &[u8], now_ns: u64) -> bool {
        if matches!(bytes, [_, 192..=223, ..]) {
            return self.told(bytes, now_ns);
        }
        let Some((header, payload)) = Header::read(bytes) else {
            return false;
        };
        let tones = self.settings.tones.map(|t| t[1]);
        let speech = header.kind == self.settings.speech[1];
        if !speech && tones != Some(header.kind) || header.source == self.seed.source {
            return false;
        }
        self.media_ns = now_ns;
        let rate = self.codec().rate();
        let arrivals = match &mut self.arrivals {
            Some(a) if a.source == header.source => a,
            // A forwarded call, or another gateway of the operator.
            other => {
                self.buffer.restart();
                self.report = None;
                other.insert(Arrivals::new(&header))
            }
        };
        arrivals.count(&header, now_ns, rate);
        if !speech {
            // A tone of the other side is not played.
            return true;
        }
        let Some(payload) = self.settings.format.unpack(payload) else {
            return false;
        };
        self.mode = payload.request.or(self.mode);
        if self.way.receive {
            self.buffer.push(header.timestamp, payload.frames, now_ns);
        }
        true
    }

    /// One datagram from the port of the reports.
    pub fn told(&mut self, bytes: &[u8], now_ns: u64) -> bool {
        let Some(report) = rtcp::read(bytes, self.seed.source) else {
            return false;
        };
        let Report { source, time, .. } = report;
        self.reports_ns = now_ns;
        self.farewell |= report.goodbye;
        let known = self.arrivals.as_ref().is_some_and(|a| a.source == source);
        if let Some(time) = time.filter(|_| known) {
            self.report = Some((time, now_ns));
        }
        true
    }

    /// For the speaker, exactly once per 20 ms.
    pub fn play(&mut self, now_ns: u64) -> Play {
        if self.way.receive {
            self.buffer.pull(now_ns)
        } else {
            Play::Quiet
        }
    }

    /// Time without media, and without media and reports. The profile of the
    /// operator says how long is too long, and hold stops the first one.
    pub fn silence(&self, now_ns: u64) -> (u64, u64) {
        let media = now_ns.saturating_sub(self.media_ns);
        (media, media.min(now_ns.saturating_sub(self.reports_ns)))
    }

    /// The other side has said BYE in its reports. SIP ends the call.
    pub fn farewell(&self) -> bool {
        self.farewell
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.next_ns
    }

    /// A report if one is due. ntp is the wall clock in the format of
    /// RFC 3550 §4, random is new for every call.
    pub fn report(&mut self, now_ns: u64, ntp: u64, random: u32) -> Option<Vec<u8>> {
        if now_ns < self.next_ns? {
            return None;
        }
        self.first = false;
        self.next_ns = Some(now_ns + rtcp::pause(self.first, random));
        Some(self.compound(now_ns, ntp, false))
    }

    /// The last packet, once the call is over.
    pub fn leave(&mut self, now_ns: u64, ntp: u64) -> Option<Vec<u8>> {
        self.next_ns.take()?;
        Some(self.compound(now_ns, ntp, true))
    }

    fn compound(&mut self, now_ns: u64, ntp: u64, leaving: bool) -> Vec<u8> {
        let codec = self.codec();
        let away = units(now_ns.saturating_sub(self.began_ns), codec.rate()) as u32;
        let sent = std::mem::take(&mut self.active).then_some(Sent {
            ntp,
            timestamp: self.seed.timestamp.wrapping_add(away),
            packets: self.packets,
            octets: self.octets,
        });
        let report = self.report;
        let block = self.arrivals.as_mut().map(|a| {
            let mut block = a.block();
            if let Some((time, at)) = report {
                block.last = time;
                block.delay = units(now_ns.saturating_sub(at), 65_536) as u32;
            }
            block
        });
        rtcp::write(self.seed.source, sent, block, &self.settings.name, leaving)
    }
}

/// The next moment of a steady 20 ms clock, without drift after a delay.
pub fn tick(began_ns: u64, now_ns: u64) -> u64 {
    let passed = now_ns.saturating_sub(began_ns) / FRAME_NS;
    began_ns + (passed + 1) * FRAME_NS
}

/// The time format of a report, from the wall clock since 1970.
pub fn ntp(unix_ns: u64) -> u64 {
    let seconds = unix_ns / SECOND + 2_208_988_800;
    (seconds << 32) | (((unix_ns % SECOND) << 32) / SECOND)
}
