// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_ims_rtp::{
    amr::{Codec, Format, Frame, Payload, FRAMES},
    jitter::{Buffer, Play},
    packet::Header,
    rtcp,
    stream::{ntp, tick, Seed, Settings, Stream, Way},
    tone::{self, Keys},
    FRAME_NS,
};

const MS: u64 = 1_000_000;
const SECOND: u64 = 1000 * MS;

fn format(codec: Codec, aligned: bool) -> Format {
    Format {
        codec,
        aligned,
        modes: 0,
    }
}

/// A frame of this type with a pattern of its own.
fn frame(codec: Codec, kind: u8, seed: u8) -> Frame {
    let size = match (codec, kind) {
        (_, 14 | 15) => 0,
        (Codec::Narrow, _) => [12, 13, 15, 17, 19, 20, 26, 31, 5][usize::from(kind)],
        (Codec::Wide, _) => [17, 23, 32, 36, 40, 46, 50, 58, 60, 5][usize::from(kind)],
    };
    let mut bytes = vec![kind << 3 | 4];
    bytes.extend((0..size).map(|i| (i as u8).wrapping_mul(37) ^ seed));
    Frame::stored(codec, &bytes).unwrap()
}

/// Payloads which tests/amr.py has made from the text of RFC 4867.
#[test]
fn payloads_of_another_implementation() {
    let unhex = |text: &str| -> Vec<u8> {
        let digits = text.as_bytes().chunks(2);
        digits
            .map(|d| u8::from_str_radix(std::str::from_utf8(d).unwrap(), 16).unwrap())
            .collect()
    };
    let mut count = 0;
    for row in include_str!("amr.tsv").lines() {
        let fields: Vec<&str> = row.split('\t').collect();
        let [codec, aligned, request, frames, payload] = fields[..] else {
            panic!("{row}")
        };
        let codec = match codec {
            "nb" => Codec::Narrow,
            _ => Codec::Wide,
        };
        let format = format(codec, aligned == "1");
        let request = Some(request.parse().unwrap()).filter(|m| *m != 15);
        let frames: Vec<Frame> = frames
            .split(',')
            .map(|f| Frame::stored(codec, &unhex(f)).unwrap())
            .collect();
        let payload = unhex(payload);
        assert_eq!(format.pack(request, &frames).unwrap(), payload, "{row}");
        let read = format.unpack(&payload).unwrap();
        assert_eq!(read, Payload { request, frames });
        // Every shorter packet is refused, as is one octet more.
        for size in 0..payload.len() {
            assert!(format.unpack(&payload[..size]).is_none());
        }
        assert!(format.unpack(&[&payload[..], &[0]].concat()).is_none());
        count += 1;
    }
    assert_eq!(count, 62);
}

#[test]
fn a_frame_has_exactly_its_size() {
    let good = frame(Codec::Narrow, 7, 1).store();
    assert_eq!(good.len(), 32);
    assert!(Frame::stored(Codec::Narrow, &good[..31]).is_none());
    assert!(Frame::stored(Codec::Wide, &good).is_none());
    for head in [9 << 3, 13 << 3, 0x80, 1, 2] {
        assert!(Frame::stored(Codec::Narrow, &[head]).is_none());
    }
    assert!(Frame::stored(Codec::Narrow, &[]).is_none());
    // Only the padding of the last octet is dropped: 244 bits are 30.5.
    assert_eq!(good[31] & 15, 0);
    let wide = format(Codec::Wide, false);
    let nothing = Frame::stored(Codec::Wide, &[15 << 3 | 4]).unwrap();
    assert!(
        wide.pack(None, std::slice::from_ref(&nothing)).is_none() && wide.pack(None, &[]).is_none()
    );
    let many = vec![frame(Codec::Wide, 0, 3); FRAMES + 1];
    assert!(wide.pack(None, &many).is_none());
    assert!(wide.pack(None, &many[1..]).is_some());
}

#[test]
fn the_mode_set_of_the_operator_limits_both_sides() {
    let mut f = format(Codec::Narrow, false);
    assert_eq!([f.mode(7), f.mode(3), f.mode(99)], [7, 3, 7]);
    f.modes = 0b1001_0100;
    assert_eq!([f.mode(7), f.mode(6), f.mode(3), f.mode(1)], [7, 4, 2, 2]);
    // A request for a forbidden mode is no request (RFC 4867 §4.3.1).
    let sent = format(Codec::Narrow, false).pack(Some(5), &[frame(Codec::Narrow, 7, 0)]);
    assert_eq!(f.unpack(&sent.unwrap()).unwrap().request, None);
    let sent = f.pack(Some(5), &[frame(Codec::Narrow, 7, 0)]).unwrap();
    assert_eq!(sent[0] >> 4, 15);
}

#[test]
fn an_rtp_packet_may_have_more_than_we_send() {
    let h = Header {
        kind: 97,
        marker: true,
        sequence: 0xfffe,
        timestamp: 0x8000_0001,
        source: 0xdead_beef,
    };
    let plain = h.write(b"speech");
    assert_eq!(plain[..2], [0x80, 0x80 | 97]);
    assert_eq!(Header::read(&plain), Some((h, &b"speech"[..])));
    let mut rich = plain[..12].to_vec();
    rich[0] = 0x80 | 0x20 | 0x10 | 2;
    rich.extend([1; 8]);
    rich.extend([0xbe, 0xde, 0, 1, 9, 9, 9, 9]);
    rich.extend(b"speech\0\0\x03");
    assert_eq!(Header::read(&rich), Some((h, &b"speech"[..])));
    for size in 0..28 {
        assert!(Header::read(&rich[..size]).is_none(), "{size}");
    }
    *rich.last_mut().unwrap() = 0;
    assert!(Header::read(&rich).is_none());
    assert!(Header::read(&[&[0x40], &plain[1..]].concat()).is_none());
}

/// RFC 4733 §2.5.1: one timestamp, a growing duration, the end three times.
#[test]
fn a_digit_is_one_event() {
    let mut keys = Keys::new(0);
    assert!(!keys.press('x') && !keys.busy() && keys.next(160).is_none());
    assert!(keys.press('5') && keys.press('#'));
    let mut sent = Vec::new();
    while keys.busy() {
        sent.push(keys.next(160));
    }
    let row = |key: u8, i: u8| {
        let (end, frames) = if i < 3 { (0, i + 1) } else { (0x80, 4) };
        (i < 6).then(|| {
            let [a, b] = (u16::from(frames) * 160).to_be_bytes();
            (i, [key, end | 10, a, b])
        })
    };
    let expected: Vec<_> = (0..10)
        .map(|i| row(5, i))
        .chain((0..10).map(|i| row(11, i)))
        .collect();
    let sent: Vec<_> = sent
        .into_iter()
        .map(|e| e.map(|e| (e.age, e.payload)))
        .collect();
    assert_eq!(sent, expected);
    assert_eq!((tone::event('D'), tone::event('*')), (Some(15), Some(10)));
    let mut keys = Keys::new(5);
    assert_eq!((0..99).filter(|_| keys.press('1')).count(), 32);
}

/// Speech with silences over a network with this delay per packet. Returns
/// what was played per tick.
fn listen(count: u32, delay: impl Fn(u32) -> Option<u64>) -> (Vec<Play>, Buffer) {
    let codec = Codec::Wide;
    let mut buffer = Buffer::new(codec);
    let mut arrivals: Vec<(u64, u32, Frame)> = Vec::new();
    for i in 0..count {
        // 2 s of speech, then 1 s of comfort noise every 160 ms.
        let kind = match i % 150 {
            0..100 => 8,
            n if (n - 100) % 8 == 0 => 9,
            _ => continue,
        };
        if let Some(delay) = delay(i) {
            let at = SECOND + u64::from(i) * FRAME_NS + delay;
            let stamp = 0xffff_f000u32.wrapping_add(i * codec.step());
            arrivals.push((at, stamp, frame(codec, kind, i as u8)));
        }
    }
    arrivals.sort_by_key(|a| a.0);
    let mut arrivals = arrivals.into_iter().peekable();
    let mut out = Vec::new();
    for t in 0..u64::from(count) + 20 {
        let now = SECOND + t * FRAME_NS + 7 * MS;
        while let Some((at, stamp, frame)) = arrivals.next_if(|a| a.0 <= now) {
            buffer.push(stamp, vec![frame], at);
        }
        out.push(buffer.pull(now));
    }
    (out, buffer)
}

/// Longest delay between a frame and its sound, in ticks.
fn lag(out: &[Play]) -> Vec<usize> {
    let speech = out.iter().enumerate().filter_map(|(at, p)| match p {
        Play::Frame(f) if f.speech(Codec::Wide) => Some((at, f.clone())),
        _ => None,
    });
    let all: Vec<Frame> = (0..=255).map(|i| frame(Codec::Wide, 8, i)).collect();
    speech
        .map(|(at, f)| {
            let i = all.iter().position(|x| *x == f).unwrap();
            (at + 1024 - i) % 256
        })
        .collect()
}

#[test]
fn a_calm_network_costs_40_ms_and_loses_nothing() {
    let (out, buffer) = listen(3000, |_| Some(10 * MS));
    assert_eq!((buffer.target(), buffer.counts().lost), (2, 0));
    assert_eq!((buffer.counts().late, buffer.counts().moved), (0, 0));
    let lags = lag(&out);
    assert_eq!(lags.len(), 2000);
    assert!(
        lags.iter().all(|l| *l <= 3 && *l == lags[0]),
        "{:?}",
        lags[0]
    );
    // A silence is no loss.
    assert!(!out.contains(&Play::Lost));
}

/// The second minute of a bad Wi-Fi is better than its first second.
#[test]
fn the_delay_follows_the_jitter_and_goes_back() {
    let noise = |i: u32| u64::from(i.wrapping_mul(2_654_435_761) >> 24);
    let bad = |i: u32| Some((10 + noise(i) * 110 / 256) * MS);
    let (_, buffer) = listen(3000, bad);
    assert!((5..=8).contains(&buffer.target()), "{}", buffer.target());
    let counts = buffer.counts();
    assert!(counts.lost < 40 && counts.moved >= 3, "{counts:?}");
    // Bad for 20 s, then calm: the reserve is given back.
    let (out, buffer) = listen(3000, |i| if i < 1000 { bad(i) } else { Some(10 * MS) });
    assert_eq!(buffer.target(), 2);
    let lags = lag(&out);
    let (middle, end) = (lags[lags.len() / 3], *lags.last().unwrap());
    assert!(middle > end && end <= 4, "{middle} {end}");
}

#[test]
fn lost_and_late_frames_are_covered_one_by_one() {
    let (out, buffer) = listen(140, |i| match i {
        40 | 41 => None,
        60 => Some(400 * MS),
        _ => Some(5 * MS),
    });
    let counts = buffer.counts();
    assert_eq!((counts.lost, counts.late), (3, 1));
    assert_eq!(out.iter().filter(|p| **p == Play::Lost).count(), 3);
    let speech = lag(&out);
    assert_eq!(speech.len(), 97);
}

#[test]
fn a_dead_line_and_a_new_clock_do_not_confuse_the_buffer() {
    let codec = Codec::Narrow;
    let mut buffer = Buffer::new(codec);
    let (mut now, mut stamp) = (SECOND, 5000u32);
    let mut run = |buffer: &mut Buffer, stamp: &mut u32, n: u32, send: bool| {
        let mut heard = (0, 0);
        for i in 0..n {
            if send {
                buffer.push(*stamp, vec![frame(codec, 7, i as u8)], now);
                *stamp = stamp.wrapping_add(160);
            }
            match buffer.pull(now + MS) {
                Play::Frame(_) => heard.0 += 1,
                Play::Lost => heard.1 += 1,
                Play::Quiet => {}
            }
            now += FRAME_NS;
        }
        heard
    };
    assert_eq!(run(&mut buffer, &mut stamp, 100, true), (98, 0));
    // The radio is gone for 2 s: conceal a moment, then silence.
    let (heard, lost) = run(&mut buffer, &mut stamp, 100, false);
    assert!(heard == 2 && (10..40).contains(&lost), "{heard} {lost}");
    stamp += 100 * 160;
    assert!(run(&mut buffer, &mut stamp, 50, true).0 >= 46);
    // Another gateway takes over, with a timestamp far behind.
    stamp = stamp.wrapping_sub(90_000);
    let (heard, _) = run(&mut buffer, &mut stamp, 200, true);
    assert!(heard > 160, "{heard}");
    stamp = stamp.wrapping_add(900_000);
    let (heard, _) = run(&mut buffer, &mut stamp, 100, true);
    assert!(heard > 90, "{heard}");
}

fn settings(codec: Codec, frames: usize) -> Settings {
    Settings {
        format: format(codec, false),
        speech: [104, 98],
        tones: Some([105, 99]),
        frames,
        limit: 8,
        reports: true,
        name: "lab".into(),
    }
}

const BOTH: Way = Way {
    send: true,
    receive: true,
};

fn seed(source: u32) -> Seed {
    Seed {
        source,
        sequence: 0xfff0,
        timestamp: 0xffff_ff00,
    }
}

/// Each side as the other one sees it.
fn pair() -> [Stream; 2] {
    let (a, mut b) = (settings(Codec::Wide, 1), settings(Codec::Wide, 2));
    b.speech = [98, 104];
    b.tones = Some([99, 105]);
    [
        Stream::new(a, BOTH, seed(1), SECOND),
        Stream::new(b, BOTH, seed(2), SECOND),
    ]
}

#[test]
fn two_streams_talk_and_report() {
    let [mut a, mut b] = pair();
    let (mut heard, mut told) = ([0; 2], [0; 2]);
    let mut markers = 0;
    for t in 0..1000u64 {
        let now = SECOND + t * FRAME_NS;
        let one = a.speak(Some(frame(Codec::Wide, a.mode(), t as u8)));
        let one = one.unwrap();
        markers += u32::from(one[1] >> 7);
        // Every 50th packet is lost on the way to b.
        if t % 50 != 9 {
            assert!(b.hear(&one, now));
        }
        if let Some(two) = b.speak(Some(frame(Codec::Wide, 2, t as u8))) {
            assert_eq!(t % 2, 1);
            assert!(a.hear(&two, now));
        }
        for (i, side) in [&mut a, &mut b].into_iter().enumerate() {
            heard[i] += u32::from(matches!(side.play(now + MS), Play::Frame(_)));
        }
        let wall = ntp(now);
        if let Some(r) = a.report(now, wall, (t as u32).wrapping_mul(77_777_777)) {
            assert!(b.told(&r, now));
            told[0] += 1;
        }
        if let Some(r) = b.report(now + MS, wall, (t as u32).wrapping_mul(99_999_999)) {
            let about = rtcp::read(&r, 1).unwrap().about;
            if let Some(about) = about.filter(|_| t > 300) {
                assert!((1..=20).contains(&about.lost));
                assert!((1..=12).contains(&about.fraction), "{about:?}");
                assert!(about.jitter < 32 && about.last != 0);
                assert!(about.delay < 8 * 65_536);
            }
            // The same port for both kinds.
            assert!(a.hear(&r, now + MS));
            told[1] += 1;
        }
    }
    assert_eq!(markers, 1);
    assert!(heard[0] > 990 && heard[1] > 970, "{heard:?}");
    assert!(told.iter().all(|n| (3..=10).contains(n)), "{told:?}");
    let end = SECOND + 1000 * FRAME_NS;
    assert_eq!(a.silence(end + SECOND).0 / MS, 1000 + 20);
    assert!(!a.farewell());
    let bye = b.leave(end, ntp(end)).unwrap();
    assert!(a.told(&bye, end) && a.farewell());
    assert!(b.leave(end, 0).is_none() && b.deadline_ns().is_none());
}

#[test]
fn digits_replace_the_speech_and_have_one_timestamp() {
    let [mut a, mut b] = pair();
    let say = |a: &mut Stream| a.speak(Some(frame(Codec::Wide, 8, 1)));
    let first = Header::read(&say(&mut a).unwrap()).unwrap().0;
    assert!(a.press('7') && !a.press('?'));
    let mut events = Vec::new();
    for _ in 0..12 {
        if let Some(p) = say(&mut a) {
            assert!(b.hear(&p, SECOND));
            let (h, payload) = Header::read(&p).unwrap();
            assert_eq!((h.kind, payload.len(), payload[0]), (105, 4, 7));
            events.push((h.timestamp, h.marker));
        }
    }
    let began = first.timestamp.wrapping_add(320);
    assert_eq!(events.len(), 8);
    assert!(events.iter().all(|e| e.0 == began));
    assert_eq!(events.iter().filter(|e| e.1).count(), 1);
    // Speech goes on where the clock is now, as a new talk spurt.
    let next = Header::read(&say(&mut a).unwrap()).unwrap().0;
    assert_eq!(next.timestamp, began.wrapping_add(12 * 320));
    assert!(next.marker && next.kind == 104);
    let mut plain = settings(Codec::Wide, 1);
    plain.tones = None;
    assert!(!Stream::new(plain, BOTH, seed(3), 0).press('1'));
}

#[test]
fn hold_stops_the_sound_but_not_the_reports() {
    let [mut a, mut b] = pair();
    let packet = a.speak(Some(frame(Codec::Wide, 8, 0))).unwrap();
    let hold = Way {
        send: false,
        receive: false,
    };
    b.turn(hold, SECOND);
    assert!(b.speak(Some(frame(Codec::Wide, 8, 0))).is_none() && !b.press('1'));
    assert!(b.hear(&packet, SECOND));
    assert_eq!(b.play(2 * SECOND), Play::Quiet);
    let report = b.report(9 * SECOND, 1, 0).unwrap();
    assert!(a.told(&report, 9 * SECOND));
    assert_eq!(a.silence(10 * SECOND), (9 * SECOND, SECOND));
    // Nothing old is heard after it, and the first new packet has a marker.
    b.turn(BOTH, 10 * SECOND);
    assert_eq!(b.play(11 * SECOND), Play::Quiet);
    assert!(b.speak(Some(frame(Codec::Wide, 8, 0))).is_none());
    let packet = b.speak(Some(frame(Codec::Wide, 8, 0))).unwrap();
    assert!(Header::read(&packet).unwrap().0.marker);
}

#[test]
fn the_other_side_chooses_the_mode_of_our_speech() {
    let [mut a, _] = pair();
    assert_eq!(a.mode(), 8);
    let f = format(Codec::Wide, false);
    for (sequence, request, mode) in [(1, Some(2), 2), (2, None, 2), (3, Some(8), 8)] {
        let payload = f.pack(request, &[frame(Codec::Wide, 0, 0)]).unwrap();
        let h = Header {
            kind: 98,
            marker: false,
            sequence,
            timestamp: 320 * u32::from(sequence),
            source: 9,
        };
        assert!(a.hear(&h.write(&payload), SECOND));
        assert_eq!(a.mode(), mode);
        // Neither another payload type nor our own source is accepted.
        assert!(!a.hear(&Header { kind: 100, ..h }.write(&payload), SECOND));
        assert!(!a.hear(&Header { source: 1, ..h }.write(&payload), SECOND));
        assert!(!a.hear(&h.write(&payload[..9]), SECOND));
    }
}

#[test]
fn reports_are_read_strictly() {
    let sent = rtcp::Sent {
        ntp: 0x0102_0304_0506_0708,
        timestamp: 9,
        packets: 10,
        octets: 11,
    };
    let block = rtcp::Block {
        source: 7,
        fraction: 3,
        lost: -2,
        highest: 5,
        jitter: 6,
        last: 8,
        delay: 9,
    };
    for name in ["", "a", "abc", "abcde"] {
        let bytes = rtcp::write(1, Some(sent), Some(block), name, true);
        let read = rtcp::read(&bytes, 7).unwrap();
        assert_eq!((read.source, read.time), (1, Some(0x0304_0506)));
        assert!(read.about == Some(block) && read.goodbye);
        assert_eq!(rtcp::read(&bytes, 8).unwrap().about, None);
        for size in 0..bytes.len() {
            // A cut behind a complete packet is a shorter compound.
            let ok = rtcp::read(&bytes[..size], 7).is_some();
            assert_eq!(ok, size == 52 || size == bytes.len() - 8, "{size}");
        }
    }
    let empty = rtcp::write(1, None, None, "a", false);
    assert_eq!(rtcp::read(&empty, 7).unwrap().time, None);
    // A description alone, and a count which is larger than the packet.
    assert!(rtcp::read(&empty[8..], 7).is_none());
    assert!(rtcp::read(&[0x81, 201, 0, 1, 0, 0, 0, 1], 7).is_none());
    let mean: u64 = (0..64).map(|i| rtcp::pause(false, i << 26)).sum::<u64>() / 64;
    assert!((4 * SECOND..5 * SECOND).contains(&mean));
    assert!(rtcp::pause(true, 0) >= SECOND && rtcp::pause(false, u32::MAX) < 7 * SECOND);
}

#[test]
fn clocks() {
    assert_eq!(tick(100, 100), 100 + FRAME_NS);
    assert_eq!(tick(100, 100 + 7 * FRAME_NS + 5), 100 + 8 * FRAME_NS);
    // 2026-12-23 00:00 and a half second.
    let wall = ntp(1_798_000_000 * SECOND + SECOND / 2);
    assert_eq!(wall, (1_798_000_000 + 2_208_988_800) << 32 | 1 << 31);
}
