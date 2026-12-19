// SPDX-License-Identifier: GPL-2.0-or-later
use crate::Kind;

/// D18 introspection metadata only. Publishing any supported interfaces is
/// the MM owner's job. There are no argument or handler types for changes.
pub const fn xml_extension(sim_interface: bool) -> &'static str {
    if sim_interface {
        concat!(
            r#"<method name="SendPin"><arg name="pin" type="s" direction="in"/></method>"#,
            r#"<method name="EnablePin"><arg name="pin" type="s" direction="in"/>"#,
            r#"<arg name="enabled" type="b" direction="in"/></method>"#,
        )
    } else {
        ""
    }
}

/// A value-only log record. The owner may supply the public counter text.
/// The record never stores paths, arbitrary text, IDs or method arguments.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Note {
    Ready,
    Start(Kind),
    Reply(Kind, Option<(u8, u8)>),
    Available,
    Unavailable,
    Verified,
    Unconfirmed,
}

fn counter(input: Option<&[u8]>) -> Option<u128> {
    let line = input?;
    let line = &line[..line.len().min(8192)];
    if !line.is_ascii() {
        return None;
    }
    let mut values = line
        .split(|c| matches!(c, 9..=13 | 28..=32))
        .filter_map(|word| word.strip_prefix(b"fs_total="))
        .filter(|v| (1..=20).contains(&v.len()) && v.iter().all(u8::is_ascii_digit))
        .map(|v| v.iter().fold(0u128, |n, &b| n * 10 + u128::from(b - b'0')));
    let number = values.next()?;
    values.next().is_none().then_some(number)
}

impl Note {
    pub fn render(self, counters: Option<&[u8]>) -> String {
        let (label, op) = match self {
            Self::Ready => ("ready", 0),
            Self::Start(kind) => ("start", (kind as u8).min(4)),
            Self::Reply(kind, _) => ("reply", (kind as u8).min(4)),
            Self::Available => ("available", 1),
            Self::Unavailable => ("unavailable", 0),
            Self::Verified => ("verified", 1),
            Self::Unconfirmed => ("unconfirmed", 0),
        };
        let (reg, act) = match self {
            Self::Reply(Kind::Packet | Kind::Circuit, Some((r, a))) => (i16::from(r), i16::from(a)),
            _ => (-1, -1),
        };
        let total = counter(counters).map_or(-1, |n| n as i128);
        format!("SIM2 control {label} {op} {reg} {act} {total}")
    }
}
