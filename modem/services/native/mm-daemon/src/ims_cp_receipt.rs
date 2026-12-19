//! Classify a row of the existing SEC snapshot. The USSD reader still gets
//! one event per row, including Other. No second read or cursor is needed.
#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
use super::Event;
use super::{decode, Binding, Result, Ring, Row, SecFrame, Slot};
use a22x_ims_runtime::service::dispatch::cp::Command;

const COMMANDS: [Command; 13] = {
    use Command::*;
    [
        CallList,
        Channel,
        Codec,
        Media,
        Dtmf,
        Rtcp,
        CallInfo,
        Registration,
        Network,
        Timestamp,
        Status,
        Activity,
        Access,
    ]
};

fn number(s: &str) -> Option<u32> {
    if s.len() > 10 || !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

// Keep the original text through the two verdict bytes. In particular, never
// format a new receipt from Event metadata or copy any optional modem tail.
fn prefix(bytes: &[u8], owner: Binding, sequence: u32, millis: u32) -> Option<(Command, &str)> {
    if owner.generation == 0 || sequence == 0 || sequence == u32::MAX {
        return None;
    }
    let line = std::str::from_utf8(bytes).ok()?;
    let mut fields = line.split_ascii_whitespace();
    let port = if owner.slot == Slot::One {
        "ipc0"
    } else {
        "ipc1"
    };
    if line.contains(['\n', '\r'])
        || number(fields.next()?)? != sequence
        || number(fields.next()?)? != millis
        || fields.next()? != port
        || fields.next()? != "8001/2"
    {
        return None;
    }
    let hex = fields.next()?;
    if fields.next().is_some()
        || hex.len() < 10
        || !hex.len().is_multiple_of(2)
        || !hex.bytes().all(|c| c.is_ascii_hexdigit())
        || hex[..4].bytes().any(|c| c.is_ascii_uppercase())
        || &hex[4..6] != "03"
    {
        return None;
    }
    let code = u16::from_str_radix(&hex[..4], 16).ok()?;
    let command = COMMANDS.into_iter().find(|&c| c as u16 == code)?;
    let start = line.trim_ascii_end().strip_suffix(hex)?.len();
    Some((command, &line[..start + 10]))
}

/// Called only by Wire::scan_sec for an 8001/2 row on an already bound lane.
pub(super) fn response(
    ring: &Ring,
    row: &Row,
    owner: Binding,
) -> Result<(u16, u8, SecFrame, Vec<u8>)> {
    let hex = ring.fields(row).nth(2).unwrap_or_default();
    if !hex.len().is_multiple_of(2) || !hex.iter().all(u8::is_ascii_hexdigit) {
        return Err(super::Error::Protocol);
    }
    let (frame, data) = if hex.len() >= 10 && hex[..6].eq_ignore_ascii_case(b"0c0703") {
        let code = decode(&hex[6..10])?;
        (
            SecFrame::Management(u16::from_le_bytes([code[0], code[1]])),
            Vec::new(),
        )
    } else if hex
        .get(..4)
        .is_some_and(|s| s.eq_ignore_ascii_case(b"0c08"))
    {
        (SecFrame::Verdict, decode(hex)?)
    } else if cfg!(any(test, all(feature = "service", not(feature = "guest")))) {
        let start = row.start as usize;
        let raw = &ring.input[start..start + row.size as usize];
        let data = prefix(raw, owner, row.sequence, row.millis)
            .map(|(_, text)| text.as_bytes().to_vec())
            .unwrap_or_default();
        (SecFrame::Other, data)
    } else {
        (SecFrame::Other, Vec::new())
    };
    Ok((0x8001, 2, frame, data))
}

/// Only the owner of the matching Sent token may retain this projection.
#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
pub(crate) struct Clip(Box<str>);

#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
impl Clip {
    pub(crate) fn line(&self) -> &str {
        &self.0
    }
}

#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
pub(crate) fn clip(event: &Event, binding: Binding, command: Command, floor: u32) -> Option<Clip> {
    if event.owner != binding
        || event.sequence <= floor
        || event.tag != 0
        || !matches!(event.sec, Some(SecFrame::Other))
        || event.command != 0x8001
        || event.kind != 2
    {
        return None;
    }
    let (seen, text) = prefix(&event.data, binding, event.sequence, event.stamp_ms)?;
    (seen == command && text.len() == event.data.len()).then(|| Clip(text.into()))
}

#[cfg(test)]
pub(crate) fn fixture(owner: Binding, line: &[u8]) -> Option<Event> {
    let ring = Ring::parse(line.to_vec(), super::Kind::Sec).ok()?;
    let [row] = &ring.rows[..ring.count] else {
        return None;
    };
    if row.size as usize + 1 != line.len() {
        return None;
    }
    let mut fields = ring.fields(row);
    let port = if owner.slot == Slot::One {
        b"ipc0"
    } else {
        b"ipc1"
    };
    if fields.next()? != port || fields.next()? != b"8001/2" {
        return None;
    }
    let (command, kind, frame, data) = response(&ring, row, owner).ok()?;
    Some(Event {
        sec: Some(frame),
        owner,
        tag: 0,
        command,
        kind,
        sequence: row.sequence,
        stamp_ms: row.millis,
        data,
    })
}

#[cfg(test)]
#[path = "ims_cp_receipt_tests.rs"]
mod tests;
