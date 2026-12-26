// SPDX-License-Identifier: GPL-2.0-or-later
//! The wire format used by the shipped Python a22x-voice, derived from
//! Serlk's t2-speechd for the Unihertz Titan 2, GPL-2.0-or-later.
//! https://github.com/Serlk/titan2-tools
use crate::speech::{Given, BLOCK};
use crate::{invalid, Result};

pub const SPEECH_ON: u16 = 0x2f20;
pub const SPEECH_OFF: u16 = 0x2f21;
pub const DL_GAIN: u16 = 0x2f00;
pub const UL_GAIN: u16 = 0x2f01;
pub const UL_MUTE: u16 = 0x2f02;
pub const DL_MUTE: u16 = 0x2f03;
pub const ROUTING: u16 = 0x2f2b;
pub const ACK: u16 = 0x8000;
pub const RATE: u32 = 48_000;

pub fn reply(id: u16) -> Option<u16> {
    match id {
        0xafa0 | 0xaf78 | 0xaf90 | 0xafb5 => Some(id & !ACK),
        _ => None,
    }
}

pub fn mailbox(id: u16, value: i16, word: u32) -> [u8; 16] {
    let mut out = [0; 16];
    out[..4].fill(0xff);
    out[4..6].copy_from_slice(&value.to_le_bytes());
    out[6..8].copy_from_slice(&id.to_le_bytes());
    out[8] = 5;
    out[12..].copy_from_slice(&word.to_le_bytes());
    out
}

pub fn info(id: u16, rate: u32, mute: u8) -> Result<[u8; 150]> {
    let mut out = [0; 150];
    out[4] = 150;
    out[8] = 5;
    out[12] = 134;
    out[14..16].copy_from_slice(&id.to_le_bytes());
    out[16..20].copy_from_slice(&[0xa2, 0xa2, 0x19, 0]);
    out[20] = 128;
    let payload = &mut out[22..];
    payload[2] = match rate {
        8_000 => 0,
        16_000 => 1,
        32_000 => 2,
        RATE => 3,
        _ => return Err(invalid("speech rate")),
    };
    payload[0x11] = mute;
    payload[0x12] = 3;
    payload[0x1e..0x26].copy_from_slice(&[0xbd, 0xda, 0x18, 0x79, 0, 0x2a, 1, 0x80]);
    payload[0x54] = 1;
    Ok(out)
}

/// The same message with a parameter block in the shared memory. The block
/// is announced by its place and length, and "0" in byte 5 (use the built-in
/// defaults) becomes "1". Bit 2 of 0x12 allows the two-microphone processing
/// that the speaker's parameters are made for. The phone's own software sets
/// it on every output.
pub fn info_with(id: u16, rate: u32, mute: u8, given: Option<&Given>) -> Result<[u8; 150]> {
    let mut out = info(id, rate, mute)?;
    if let Some(given) = given {
        let payload = &mut out[22..];
        payload[4] = 2;
        payload[5] = 1;
        payload[0x12] = 7;
        payload[0x14..0x18].copy_from_slice(&(BLOCK as u32).to_le_bytes());
        payload[0x18..0x1c].copy_from_slice(&given.index.to_le_bytes());
        let words = given.common.iter().chain(&given.debug);
        for (to, word) in payload[0x1c..0x54].chunks_exact_mut(2).zip(words) {
            to.copy_from_slice(&word.to_le_bytes());
        }
    }
    Ok(out)
}

fn hex_byte(pair: &[u8]) -> Option<u8> {
    let nibble = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    Some(nibble(pair[0])? * 16 + nibble(pair[1])?)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CallEvent {
    Incoming,
    Connected,
    Released,
}

/// Parse just the fields needed for routing. Never retain or log call payloads.
/// Sequence numbers protect against the same ring being read on every poll.
pub fn rows<T>(text: &str, last: &mut u64, decode: fn(&[u8]) -> Option<T>) -> Result<Vec<T>> {
    let mut seen = Vec::new();
    for row in text.lines().filter(|s| !s.trim().is_empty()) {
        let mut fields = row.split_ascii_whitespace();
        let seq = fields
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| invalid("event sequence"))?;
        if seq <= *last {
            continue;
        }
        let data = fields
            .nth(1)
            .ok_or_else(|| invalid("event record"))?
            .as_bytes();
        if fields.next().is_some() || data.len() % 2 != 0 || !data.iter().all(u8::is_ascii_hexdigit)
        {
            return Err(invalid("event encoding"));
        }
        let mut prefix = [0; 16];
        let n = (data.len() / 2).min(prefix.len());
        for (slot, pair) in prefix.iter_mut().zip(data.chunks_exact(2)) {
            *slot = hex_byte(pair).ok_or_else(|| invalid("event hex"))?;
        }
        *last = seq;
        if let Some(item) = decode(&prefix[..n]) {
            seen.push(item)
        }
    }
    Ok(seen)
}

fn counters(head: &str) -> impl Iterator<Item = (&str, &str)> {
    head.split_whitespace()
        .filter_map(|word| word.split_once('='))
}

/// The first line of the driver's message file says that a message to the
/// modem was accepted from us and has not been sent yet.
pub fn undelivered(head: &str) -> bool {
    counters(head).any(|(name, n)| name == "pending" && n != "0")
}

/// What the journal needs to tell why. Numbers of the driver only.
pub fn mailbox_state(head: &str) -> String {
    let known = |name: &str| {
        matches!(
            name,
            "state" | "on" | "tx" | "pending" | "q0" | "odd" | "full" | "nv_waits"
        )
    };
    let plain = |n: &str| {
        n.len() <= 48
            && n.bytes()
                .all(|c| c.is_ascii_digit() || matches!(c, b'/' | b','))
    };
    let words = counters(head).filter(|(name, n)| known(name) && plain(n));
    let list = words
        .map(|(name, n)| format!("{name} {n}"))
        .collect::<Vec<_>>();
    if list.is_empty() {
        return "no counters".into();
    }
    list.join(", ")
}

pub fn audio_id(bytes: &[u8]) -> Option<u16> {
    let offset = if bytes.starts_with(&[0xff; 4]) { 6 } else { 14 };
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

pub fn call_event(bytes: &[u8]) -> Option<CallEvent> {
    match bytes {
        [2, 2, _, ..] => Some(CallEvent::Incoming),
        [2, 5, _, _, _, _, 3, ..] => Some(CallEvent::Connected),
        [2, 5, _, _, _, _, 4, ..] => Some(CallEvent::Released),
        _ => None,
    }
}

/// Generate only the audible second. The writer streams four seconds of
/// silence from a small reusable buffer instead of allocating 960 kB.
pub fn ringback() -> Vec<u8> {
    let n = RATE as usize;
    let fade = (n / 200) as f64;
    let gain = (32767.0_f64 * 0.12).trunc();
    let w = std::f64::consts::TAU * 425.0 / RATE as f64;
    let mut out = Vec::with_capacity(n * 4);
    for i in 0..n {
        let edge = 1.0_f64.min(i.min(n - 1 - i) as f64 / fade);
        let sample = ((gain * edge * (w * i as f64).sin()) as i16).to_le_bytes();
        out.extend_from_slice(&sample);
        out.extend_from_slice(&sample);
    }
    out
}
