use std::{borrow::Cow, collections::BTreeMap};

/// Stable opaque identifier for a spool path, allocated by the owner.
pub type FileId = u64;
pub const WAP_PUSH: u16 = 2948;
pub const MAX_GROUP_SPAN_NS: u64 = 1_800_000_000_000;
const MMS_MEDIA: &[u8] = b"application/vnd.wap.mms-message\0";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reference {
    Short(u8),
    Long(u16),
}

/// Borrowed SMS-DELIVER fields. Only the parser constructs these, so the
/// index is always within the advertised count and the content is nonempty.
#[derive(Clone, Copy)]
pub struct PushPart<'a> {
    sender: &'a [u8],
    source_port: u16,
    dcs: u8,
    reference: Option<Reference>,
    count: u8,
    part: u8,
    content: &'a [u8],
}

impl<'a> PushPart<'a> {
    pub fn source_port(&self) -> u16 {
        self.source_port
    }
    pub fn dcs(&self) -> u8 {
        self.dcs
    }
    pub fn reference(&self) -> Option<Reference> {
        self.reference
    }
    pub fn count(&self) -> u8 {
        self.count
    }
    pub fn part(&self) -> u8 {
        self.part
    }
    pub fn content(&self) -> &'a [u8] {
        self.content
    }
}

/// Only a fully validated six-byte SIPC envelope + SMSC + TPDU can be
/// claimed by the bridge. All other frames stay on the ordinary SMS path.
pub fn push_part(raw: &[u8]) -> Option<PushPart<'_>> {
    let field = raw.get(6..6 + usize::from(*raw.get(5)?))?;
    let smsc_len = usize::from(*field.first()?);
    if smsc_len > 12 {
        return None;
    }
    let pdu = field.get(1 + smsc_len..)?;
    if pdu.len() < 13 || pdu[0] & 0x43 != 0x40 || !(1..=20).contains(&pdu[1]) {
        return None;
    }
    let index = 3 + usize::from(pdu[1]).div_ceil(2);
    let tail = pdu.get(index..)?;
    if tail.len() < 11 || tail[0] != 0 {
        return None;
    }
    let dcs = tail[1];
    if dcs & 0xac != 4 && dcs & 0xfc != 0xf4 {
        return None;
    }
    let ud = &tail[10..];
    if ud.len() > 140 || ud.len() != usize::from(tail[9]) {
        return None;
    }
    let (mut header, content) = ud[1..].split_at_checked(usize::from(ud[0]))?;
    if content.is_empty() {
        return None;
    }
    let mut port = None;
    let mut reference = None;
    let (mut count, mut part) = (1, 1);
    while !header.is_empty() {
        let ([kind, len], rest) = header.split_first_chunk::<2>()?;
        let (data, rest) = rest.split_at_checked(usize::from(*len))?;
        header = rest;
        match (*kind, data) {
            (5, [a, b, hi, lo]) if port.is_none() && u16::from_be_bytes([*a, *b]) == WAP_PUSH => {
                port = Some(u16::from_be_bytes([*hi, *lo]));
            }
            (0, [value, n, i]) if reference.is_none() => {
                reference = Some(Reference::Short(*value));
                (count, part) = (*n, *i);
            }
            (8, [hi, lo, n, i]) if reference.is_none() => {
                reference = Some(Reference::Long(u16::from_be_bytes([*hi, *lo])));
                (count, part) = (*n, *i);
            }
            _ => return None,
        }
    }
    if !(1..=count).contains(&part) {
        return None;
    }
    Some(PushPart {
        sender: &pdu[1..index],
        source_port: port?,
        dcs,
        reference,
        count,
        part,
        content,
    })
}

/// WSP uintvar has at most five octets. Reject platform-width overflow.
fn uintvar(mut bytes: &[u8]) -> Option<(usize, &[u8])> {
    let mut value = 0u64;
    for _ in 0..5 {
        let (&b, rest) = bytes.split_first()?;
        value = (value << 7) | u64::from(b & 0x7f);
        if b < 0x80 {
            return Some((value.try_into().ok()?, rest));
        }
        bytes = rest;
    }
    None
}

fn media(header: &[u8]) -> Option<bool> {
    let (&tag, rest) = header.split_first()?;
    let media = match tag {
        0..=30 => rest.get(..usize::from(tag))?,
        31 => {
            let (len, rest) = uintvar(rest)?;
            rest.get(..len)?
        }
        _ => header,
    };
    Some(
        media.first() == Some(&0xbe)
            || media
                .get(..MMS_MEDIA.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(MMS_MEDIA)),
    )
}

/// Check only WSP Push and MMS Notification.ind or Delivery.ind. MMS body
/// decoding stays with the recipient of the binary message.
pub fn is_mms_push(payload: &[u8]) -> bool {
    if payload.len() < 7 || payload[1] != 6 {
        return false;
    }
    let Some((header, body)) =
        uintvar(&payload[2..]).and_then(|(len, rest)| rest.split_at_checked(len))
    else {
        return false;
    };
    matches!(body, [0x8c, 0x82 | 0x86, _, ..]) && media(header) == Some(true)
}

pub struct Message<'a> {
    /// Includes identical duplicate fragments in stable part order. The
    /// first ID supplies the metadata. No file is consumed by this crate.
    pub files: Vec<FileId>,
    pub payload: Cow<'a, [u8]>,
}

struct Group<'a> {
    lo: i64,
    hi: i64,
    count: u8,
    parts: Vec<(u8, FileId, &'a [u8])>,
}

impl<'a> Group<'a> {
    fn assemble(mut self) -> Option<Message<'a>> {
        if self.hi.abs_diff(self.lo) > MAX_GROUP_SPAN_NS
            || self.parts.len() < usize::from(self.count)
        {
            return None;
        }
        self.parts.sort_by_key(|row| row.0);
        let mut previous = (0, &[][..]);
        let mut size = 0;
        for &(part, _, content) in &self.parts {
            if part == previous.0 {
                if content != previous.1 {
                    return None; // Never guess between overlapping references.
                }
            } else {
                if part != previous.0 + 1 {
                    return None;
                }
                size += content.len();
                previous = (part, content);
            }
        }
        if previous.0 != self.count {
            return None;
        }
        let payload = if self.count == 1 {
            Cow::Borrowed(previous.1)
        } else {
            // At most 255 distinct parts with an SMS user-data limit of 140.
            let mut payload = Vec::with_capacity(size);
            let mut last = 0;
            for &(part, _, content) in &self.parts {
                if part != last {
                    payload.extend_from_slice(content);
                    last = part;
                }
            }
            Cow::Owned(payload)
        };
        if !is_mms_push(&payload) {
            return None;
        }
        Some(Message {
            files: self.parts.iter().map(|row| row.1).collect(),
            payload,
        })
    }
}

/// A single scan, for one binding only. Preserve the encounter order of
/// groups while keeping sender bytes borrowed and distinct from file IDs.
pub fn messages<'a>(
    rows: impl IntoIterator<Item = (FileId, PushPart<'a>, i64)>,
) -> impl Iterator<Item = Message<'a>> {
    let mut positions = BTreeMap::new();
    let mut groups = Vec::new();
    for (file, chunk, timestamp) in rows {
        let key = (
            chunk.sender,
            chunk.source_port,
            chunk.dcs,
            chunk.reference,
            chunk.count,
            chunk.reference.is_none().then_some(file),
        );
        let pos = positions.entry(key).or_insert_with(|| {
            groups.push(Group {
                lo: timestamp,
                hi: timestamp,
                count: chunk.count,
                parts: Vec::new(),
            });
            groups.len() - 1
        });
        let group = &mut groups[*pos];
        group.lo = group.lo.min(timestamp);
        group.hi = group.hi.max(timestamp);
        group.parts.push((chunk.part, file, chunk.content));
    }
    groups.into_iter().filter_map(Group::assemble)
}
