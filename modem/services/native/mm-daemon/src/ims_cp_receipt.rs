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
    } else if [b"0c01", b"0c02", b"0c05"]
        .into_iter()
        .any(|command| hex.starts_with(command))
    {
        (SecFrame::LineService, decode(hex)?)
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

/// The CP's unsolicited first received RTP event, separate from a command
/// response. Keep only the exact row for this slot's audio session.
fn first_rtp(bytes: &[u8], owner: Binding, sequence: u32, millis: u32) -> Option<&str> {
    if owner.generation == 0 || matches!(sequence, 0 | u32::MAX) {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let mut fields = text.split_ascii_whitespace();
    let (port, data) = if owner.slot == Slot::One {
        ("ipc0", "0600")
    } else {
        ("ipc1", "0608")
    };
    (!text.contains(['\n', '\r'])
        && number(fields.next()?)? == sequence
        && number(fields.next()?)? == millis
        && fields.next()? == port
        && fields.next()? == "1605/3"
        && fields.next()? == data
        && fields.next().is_none())
    .then_some(text)
}

/// Number and session of an option event of the CP. The option command asks
/// for a report after some seconds without RTP or RTCP; stock names 1 and 2
/// its RTP and RTCP timeout and 6 the first RTP. Nothing else is kept.
#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
fn media_note(field: &[u8], owner: Binding) -> Option<(u8, bool)> {
    let head = std::str::from_utf8(field.get(..4)?).ok()?;
    if !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let event = u8::from_str_radix(&head[..2], 16).ok()?;
    let session = if owner.slot == Slot::One { "00" } else { "08" };
    Some((event, &head[2..] == session))
}

pub(super) fn media_event(ring: &Ring, row: &Row, owner: Binding) -> (u16, u8, SecFrame, Vec<u8>) {
    let from = row.start as usize;
    let bytes = &ring.input[from..from + row.size as usize];
    if cfg!(any(test, all(feature = "service", not(feature = "guest"))))
        && first_rtp(bytes, owner, row.sequence, row.millis).is_some()
    {
        (0x1605, 3, SecFrame::Other, bytes.to_vec())
    } else {
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if let Some((event, ours)) = ring.fields(row).nth(2).and_then(|s| media_note(s, owner)) {
            eprintln!(
                "a22x-modemd: IMS command SIM{} Media event {event} {}{}",
                owner.slot.number(),
                match event {
                    1 => "no RTP",
                    2 => "no RTCP",
                    6 => "RTP",
                    _ => "other",
                },
                if ours { "" } else { " of another session" }
            );
            if (event, ours) == (1, true) {
                return (0x1605, 3, SecFrame::Silence, Vec::new());
            }
        }
        (0, 0, SecFrame::Other, Vec::new())
    }
}

/// Result of the ordinary passive SEC read. This is diagnostic only.
/// Never carry payload, a row or a second cursor into the IMS scheduler.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[derive(Clone, Copy)]
pub(crate) enum Scan {
    Queued,
    Incomplete,
    Complete(u32),
}

/// Only the owner of the matching Sent token may retain this projection.
#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
pub(crate) struct Clip(Box<str>);

#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
impl Clip {
    /// The answer to a step which this side has carried out itself. It has
    /// the form of the modem's, because the plan reads only that one.
    pub(crate) fn own(owner: Binding, command: Command, floor: u32, done: bool) -> Option<Self> {
        let sequence = floor.checked_add(1)?;
        let port = if owner.slot == Slot::One {
            "ipc0"
        } else {
            "ipc1"
        };
        let verdict = if done { "0080" } else { "0180" };
        let text = format!(
            "{sequence} 0 {port} 8001/2 {:04x}03{verdict}",
            command as u16
        );
        Some(Self(text.into()))
    }

    pub(crate) fn is_first_rtp(&self) -> bool {
        self.0.split_ascii_whitespace().nth(3) == Some("1605/3")
    }

    pub(crate) fn line(&self) -> &str {
        &self.0
    }

    /// The code of a verdict other than success, for the journal.
    pub(crate) fn refused(&self) -> Option<u16> {
        let code = self.0.split_ascii_whitespace().nth(4)?.get(6..10)?;
        let code = u16::from_str_radix(code, 16).ok()?.swap_bytes();
        (code != 0x8000).then_some(code)
    }
}

#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
pub(crate) fn received(event: &Event, binding: Binding, floor: u32) -> Option<Clip> {
    if event.owner != binding
        || event.sequence <= floor
        || event.tag != 0
        || !matches!(event.sec, Some(SecFrame::Other))
        || event.command != 0x1605
        || event.kind != 3
    {
        return None;
    }
    first_rtp(&event.data, binding, event.sequence, event.stamp_ms).map(|s| Clip(s.into()))
}

#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
pub(crate) fn matching(
    event: &Event,
    binding: Binding,
    command: Command,
    floor: u32,
) -> Option<&str> {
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
    (seen == command && text.len() == event.data.len()).then_some(text)
}

#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
pub(crate) fn clip(event: &Event, binding: Binding, command: Command, floor: u32) -> Option<Clip> {
    matching(event, binding, command, floor).map(|text| Clip(text.into()))
}

/// Whether packets of the other side arrive, as far as this row tells.
#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
pub(crate) fn packets(event: &Event) -> Option<bool> {
    match event.sec {
        Some(SecFrame::Silence) => Some(false),
        Some(SecFrame::Other) if (event.command, event.kind) == (0x1605, 3) => {
            (!event.data.is_empty()).then_some(true)
        }
        _ => None,
    }
}

#[cfg(any(test, all(feature = "service", not(feature = "guest"))))]
pub(crate) fn for_live_ims(
    event: &Event,
    current: impl FnOnce(super::Slot) -> Option<Binding>,
) -> bool {
    event.tag == 0
        && matches!(event.sec, Some(SecFrame::Other))
        && matches!((event.command, event.kind), (0x8001, 2) | (0x1605, 3))
        && !event.data.is_empty()
        && current(event.owner.slot) == Some(event.owner)
}

#[cfg(test)]
pub(crate) fn passive_events(
    owners: [Option<(Binding, u32)>; 2],
    floor: u32,
    raw: &str,
) -> Vec<Event> {
    let ring = super::Ring::passive(Ok(raw.as_bytes().to_vec()), super::Kind::Sec, floor)
        .unwrap()
        .unwrap();
    let mut batch = std::collections::VecDeque::new();
    super::Wire::collect_sec(&ring, floor, owners, &mut batch).unwrap();
    batch.into()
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
    if fields.next()? != port {
        return None;
    }
    let (command, kind, frame, data) = match fields.next()? {
        b"8001/2" => response(&ring, row, owner).ok()?,
        b"1605/3" => media_event(&ring, row, owner),
        _ => return None,
    };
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
