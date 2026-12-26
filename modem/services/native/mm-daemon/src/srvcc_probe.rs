// SPDX-License-Identifier: GPL-2.0-or-later
//! Watch the modem move a VoLTE call to 2G or 3G. Nothing is sent and no
//! state of a call changes: this only writes lines for the journal, without
//! a number or an address.
use super::voice::wire::parse_list;
use a22x_ims_runtime::Slot;

/// CALL_SRVCC. One byte of state, as the stock library reads it.
const SRVCC: u16 = 0x0214;
/// What the modem says about its own calls is written for so long after it.
const AFTER_NS: u64 = 60_000_000_000;

#[derive(Default)]
struct Line {
    access: Option<u32>,
    calls: Option<String>,
    until_ns: u64,
}

#[derive(Default)]
pub(crate) struct Probe([Line; 2]);

pub(crate) fn technology(access: u32) -> &'static str {
    match access {
        0 => "none",
        a if a & (1 << 15) != 0 => "5G",
        a if a & (1 << 14) != 0 => "LTE",
        a if a & 0x3e0 != 0 => "3G",
        a if a & 0x1e != 0 => "2G",
        _ => "other",
    }
}

/// Direction and state of each call, never its number.
fn list(data: &[u8]) -> String {
    let Ok(rows) = parse_list(data) else {
        return format!("not readable, {} bytes", data.len());
    };
    let mut text = rows.entries().len().to_string();
    for row in rows.entries() {
        text += &format!(" [{:?} state {}]", row.direction, row.state);
    }
    text
}

impl Probe {
    /// The technology of the line, seen at every turn of its client.
    pub(crate) fn access(
        &mut self,
        slot: Slot,
        access: u32,
        ims: bool,
        now: u64,
    ) -> Option<String> {
        let line = &mut self.0[slot as usize];
        let old = line.access.replace(access)?;
        (technology(old) != technology(access) && (ims || now < line.until_ns)).then(|| {
            format!(
                "SIM{} technology {} to {}, IMS call {ims}",
                slot.number(),
                technology(old),
                technology(access)
            )
        })
    }

    /// Every frame of the call group which nobody has asked for.
    pub(crate) fn frame(
        &mut self,
        slot: Slot,
        (command, kind, data): (u16, u8, &[u8]),
        ims: bool,
        now: u64,
    ) -> Option<String> {
        let line = &mut self.0[slot as usize];
        let number = slot.number();
        let at = line.access.map_or("unknown", technology);
        if command == SRVCC {
            line.until_ns = now.saturating_add(AFTER_NS);
            let state = match (kind, data.first()) {
                (3, Some(0)) => "started",
                (3, Some(1)) => "completed",
                (3, Some(2)) => "failed",
                _ => "unknown",
            };
            let calls = line.calls.as_deref().unwrap_or("not told");
            return Some(format!(
                "SIM{number} SRVCC {state}: kind {kind}, {} bytes, first {:?}, on {at}, IMS call {ims}, modem calls before: {calls}",
                data.len(),
                data.first()
            ));
        }
        if (command, kind) == (0x0206, 2) {
            line.calls = Some(list(data));
        }
        if !(0x0200..=0x02ff).contains(&command) || now >= line.until_ns {
            return None;
        }
        let told = match (command, kind, data) {
            (0x0206, 2, _) => format!(", calls {}", list(data)),
            (0x0205, _, [_, _, _, code, ..]) => format!(", status {code}"),
            _ => String::new(),
        };
        Some(format!(
            "SIM{number} after SRVCC: {command:#06x} kind {kind}, {} bytes{told}, on {at}, IMS call {ims}",
            data.len()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LTE: u32 = 1 << 14;
    const EDGE: u32 = 1 << 4;

    #[test]
    fn a_transfer_is_written_with_the_line_before_and_after_it() {
        for slot in Slot::ALL {
            let peer = Slot::ALL.into_iter().find(|s| *s != slot).unwrap();
            let mut p = Probe::default();
            assert_eq!(p.access(slot, LTE, true, 1), None);
            assert_eq!(p.frame(slot, (0x0206, 2, &[0]), true, 2), None);
            for (state, name) in [
                (0, "started"),
                (1, "completed"),
                (2, "failed"),
                (9, "unknown"),
            ] {
                let text = p.frame(slot, (SRVCC, 3, &[state]), true, 3).unwrap();
                assert!(text.contains(name) && text.contains("on LTE"), "{text}");
                assert!(text.contains("IMS call true, modem calls before: 0"));
                assert!(text.starts_with(&format!("SIM{}", slot.number())));
            }
            let text = p.access(slot, EDGE, true, 4).unwrap();
            assert!(text.contains("LTE to 2G"), "{text}");
            // The number in the list stays out of the journal.
            let row = [1, 0, 0, 1, 1, 1, 0, 4, 0x81, b'7', b'7', b'7', b'7'];
            let text = p.frame(slot, (0x0206, 2, &row), false, 5).unwrap();
            assert!(
                text.contains("Outgoing state 1") && !text.contains("7777"),
                "{text}"
            );
            assert!(p.frame(peer, (0x0206, 2, &row), false, 5).is_none());
            assert!(p
                .frame(slot, (0x0205, 3, &[0, 0, 1, 5]), false, AFTER_NS)
                .is_some());
            assert!(p
                .frame(slot, (0x0205, 3, &[0, 0, 1, 5]), false, AFTER_NS + 3)
                .is_none());
        }
    }

    #[test]
    fn an_ordinary_day_writes_nothing() {
        let mut p = Probe::default();
        for (at, access) in [(1, LTE), (2, EDGE), (3, 0), (4, LTE)] {
            assert_eq!(p.access(Slot::One, access, false, at), None);
            assert_eq!(p.frame(Slot::One, (0x0202, 3, &[1, 2]), false, at), None);
        }
        // Of an unexpected shape, and still no failure.
        assert!(p
            .frame(Slot::One, (SRVCC, 1, &[]), false, 9)
            .unwrap()
            .contains("unknown"));
        assert!(p
            .frame(Slot::One, (0x0206, 2, &[3, 1]), false, 10)
            .unwrap()
            .contains("not readable"));
    }
}
