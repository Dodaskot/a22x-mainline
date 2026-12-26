// SPDX-License-Identifier: GPL-2.0-or-later
//! D18 call_out.py emits exactly these control operations. The trusted MM
//! caller owns line/worker admission and selects the local media profile.
//! Frame owns the opcode, message type, slot prefix and structural checks.
use super::{Command, Error, Frame, Slot, CAPACITY, INVALID};
use std::net::{Ipv4Addr, Ipv6Addr};

const MAX_BODY: usize = (CAPACITY - b"raw1 160103".len()) / 2;
const RTP: u16 = 1234;

fn call_list(body: &[u8]) -> bool {
    if body == [0] {
        return true;
    }
    let [1, 0, 1, 0, direction, state, 0, count, 0x81, number @ ..] = body else {
        return false;
    };
    if !matches!((*direction, *state), (1, 1 | 3 | 4) | (2, 1 | 5))
        || number.len() != usize::from(*count)
    {
        return false;
    }
    // A terminating call can suppress the calling party's identity.
    if number.is_empty() {
        return *direction == 2;
    }
    let digits = number.strip_prefix(b"+").unwrap_or(number);
    (1..=32).contains(&digits.len()) && digits.iter().all(u8::is_ascii_digit)
}

/// IP version, 1 or 2, and a field of 16 bytes, zero behind an IPv4 address.
fn unicast(data: &[u8]) -> bool {
    let Some((&[version], bytes)) = data.split_first_chunk() else {
        return false;
    };
    let Ok(bytes) = <[u8; 16]>::try_from(bytes) else {
        return false;
    };
    if version == 1 {
        let [a, b, c, d, rest @ ..] = bytes;
        let addr = Ipv4Addr::new(a, b, c, d);
        return rest == [0; 12]
            && a != 0
            && !addr.is_loopback()
            && !addr.is_multicast()
            && !addr.is_broadcast();
    }
    let addr = Ipv6Addr::from(bytes);
    version == 2
        && !addr.is_unspecified()
        && !addr.is_loopback()
        && !addr.is_multicast()
        && addr.to_ipv4_mapped().is_none()
}

fn channel(body: &[u8; 47], sid: u8) -> bool {
    if body[0] != sid {
        return false;
    }
    let word = |i: usize| u16::from_le_bytes([body[i], body[i + 1]]);
    let local = word(2) == RTP + 1 && word(6) == RTP;
    let version = matches!(body[10], 1 | 2) && body[27] == body[10];
    if body[1] != 3 {
        // Reset and deletion are fixed-width, address-free profile records.
        // Never reinterpret a relabelled endpoint as a profile record.
        return !(local && version);
    }
    let remote = word(8);
    local
        && version
        && (1..=65534).contains(&remote)
        && remote + 1 == word(4)
        && unicast(&body[10..27])
        && unicast(&body[27..44])
    // Byte 44 and the little-endian carrier code are owned by the profile.
}

impl Frame {
    pub(super) fn ims(&mut self, slot: Slot, op: Command<'_>) -> Result<(), Error> {
        use Command::*;
        let sid = match slot {
            Slot::One => 0,
            Slot::Two => 8,
        };
        // The default codec, telephone-event and RTCP blobs are opaque.
        // MM must verify their source independently. These bounds are from
        // Profile::from_hex and include the session byte when present.
        let (header, body): (&[u8; 6], &[u8]) = match op {
            ImsCallList(b) if call_list(b) => (b"020603", b),
            ImsChannel(b) if channel(b, sid) => (b"160103", b),
            ImsCodec(b) if b.len() >= 29 && b[0] == sid => (b"160203", b),
            ImsMedia(b) if matches!(b, [1 | 2, id, 3, 1] if *id == sid) => (b"160303", b),
            ImsDtmf(b) if b.first() == Some(&sid) => (b"160403", b),
            ImsRtcp(b) if b.len() >= 8 && b[0] == sid => (b"160503", b),
            // No session substitution in CallInfo. Position of the single
            // address is set by the selected template's <local> field.
            ImsCallInfo(b) if b.len() >= 16 => (b"160603", b),
            ImsRegistration(b) if matches!(b, [0, 0, 0, 0, 6, 0x20 | 2] | [1, 3, 0, 0, 6, 0]) => {
                (b"160803", b)
            }
            ImsNetwork(b) if *b == [1, 0] => (b"160903", b),
            ImsTimestamp(b) if matches!(b, [2, _, _, _, _, _, _, 0, 0, 0]) => (b"160a03", b),
            ImsStatus(b) if matches!(b, [1..=3]) => (b"161105", b),
            ImsActivity(b) if matches!(b, [0 | 1]) => (b"161203", b),
            ImsAccess(b) if matches!(b, [1 | 2, 0xff, 4]) => (b"161903", b),
            _ => return Err(INVALID),
        };
        if body.len() > MAX_BODY {
            return Err(INVALID);
        }
        self.put(header)?;
        self.hex(body)
    }
}

#[cfg(test)]
#[path = "ims_tests.rs"]
mod tests;
