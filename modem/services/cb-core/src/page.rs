use std::collections::VecDeque;

const SIZE: usize = 90;
const PAGE_NS: u64 = 300_000_000_000;
const SEEN_NS: u64 = 86_400_000_000_000;
const MAX_PENDING: usize = 32;
pub(crate) const MAX_SEEN: usize = 256;

/// Decode CBS data using the D11 coding groups. The default GSM case also
/// covers codes that the separate USSD decoder would treat as Latin-1.
pub fn cb_text(dcs: u8, content: &[u8]) -> String {
    let ucs2 = matches!(dcs >> 4, 4..=7 | 9) && (dcs >> 2) & 3 == 2;
    if dcs == 0x11 || ucs2 {
        let bytes = if dcs == 0x11 {
            content.get(2..).unwrap_or_default()
        } else {
            content
        };
        a22x_gsm_codec::unicode(bytes)
    } else {
        let n = content.len().saturating_mul(8) / 7;
        let mut text = a22x_gsm_codec::unpack(content, n, 0)
            .expect("whole septets within the supplied byte slice");
        if dcs == 0x10 {
            let end = text
                .char_indices()
                .nth(3)
                .map_or(text.len(), |(pos, _)| pos);
            text.drain(..end);
        }
        text
    }
}

pub struct Page {
    pub serial: u16,
    pub channel: u16,
    pub number: u8,
    pub total: u8,
    pub text: String,
}

struct Frame<'a> {
    raw: &'a [u8; SIZE],
    key: (u16, u16),
    number: u8,
    total: u8,
}

fn parse(data: &[u8]) -> Option<Frame<'_>> {
    let raw: &[u8; SIZE] = data.get(..SIZE)?.try_into().ok()?;
    if raw[1] != 88 {
        return None;
    }
    let serial = u16::from_be_bytes([raw[2], raw[3]]);
    let channel = u16::from_be_bytes([raw[4], raw[5]]);
    let (number, total) = match raw[7] {
        0 => (1, 1),
        pp => (pp >> 4, pp & 15),
    };
    if number == 0 || number > total {
        return None;
    }
    Some(Frame {
        raw,
        key: (serial, channel),
        number,
        total,
    })
}

fn page_text(raw: &[u8; SIZE]) -> String {
    let mut text = cb_text(raw[6], &raw[8..]);
    let padding = ['\0', '\r', '\n'];
    let trimmed = text
        .trim_end_matches(padding)
        .trim_end_matches('@')
        .trim_end_matches(padding);
    text.truncate(trimmed.len());
    text
}

/// Parse the first complete frame, ignoring trailing transport padding.
pub fn cb_page_parse(data: &[u8]) -> Option<Page> {
    let p = parse(data)?;
    Some(Page {
        serial: p.key.0,
        channel: p.key.1,
        number: p.number,
        total: p.total,
        text: page_text(p.raw),
    })
}

/// Completed content. Deliberately has no Debug implementation.
pub struct Alert {
    pub serial: u16,
    pub channel: u16,
    pub body: String,
}

impl Alert {
    pub fn is_test(&self) -> bool {
        matches!(self.channel, 4380 | 4393 | 4398 | 4399)
    }

    pub fn title(&self) -> &'static str {
        if self.is_test() {
            "Екстрене сповіщення (тест)"
        } else {
            "Екстрене сповіщення"
        }
    }
}

struct Pending {
    key: (u16, u16),
    start: u64,
    kind: u8,
    dcs: u8,
    // Preserve all 90 bytes for exact duplicate checks. Decode just once,
    // after completion, so incomplete and conflicting pages hold no text.
    parts: Vec<Option<[u8; SIZE]>>,
    count: u8,
}

#[derive(Default)]
pub struct Reassembler {
    pending: VecDeque<Pending>,
    seen: VecDeque<((u16, u16), u64)>,
}

fn recent(now: u64, stamp: u64, lifetime: u64) -> bool {
    now.checked_sub(stamp).is_some_and(|age| age < lifetime)
}

impl Reassembler {
    pub(crate) fn receiving(&self, now_ns: u64) -> impl Iterator<Item = (u16, u16)> + '_ {
        self.pending
            .iter()
            .filter(move |item| recent(now_ns, item.start, PAGE_NS))
            .map(|item| item.key)
    }

    pub(crate) fn seen(&self) -> impl Iterator<Item = ((u16, u16), u64)> + '_ {
        self.seen.iter().copied()
    }

    pub(crate) fn restore_seen(&mut self, now: u64, key: (u16, u16), stamp: u64) -> bool {
        if stamp > now || self.seen.iter().any(|(k, _)| *k == key) {
            return false;
        }
        if recent(now, stamp, SEEN_NS) {
            self.seen.push_back((key, stamp));
        }
        true
    }

    /// Discontinuities invalidate partial pages only. Completed messages
    /// remain suppressed across a ring wrap or a source switch.
    pub fn gap(&mut self) {
        self.pending.clear();
    }

    pub fn push(&mut self, now_ns: u64, data: &[u8]) -> Option<Alert> {
        self.push_with(|| now_ns, data)
    }

    pub(crate) fn push_with(&mut self, clock: impl FnOnce() -> u64, data: &[u8]) -> Option<Alert> {
        let Some(p) = parse(data) else {
            self.gap();
            return None;
        };
        let now_ns = clock();
        self.seen
            .retain(|(_, stamp)| recent(now_ns, *stamp, SEEN_NS));
        self.pending.retain(|v| recent(now_ns, v.start, PAGE_NS));
        if self.seen.iter().any(|(key, _)| *key == p.key) {
            return None;
        }
        let index = self.pending.iter().position(|v| v.key == p.key);
        if index.is_none() && self.pending.len() == MAX_PENDING {
            self.pending.pop_front();
        }
        let mut body = if index.is_none() && p.total == 1 {
            page_text(p.raw)
        } else {
            let at = index.unwrap_or_else(|| {
                self.pending.push_back(Pending {
                    key: p.key,
                    start: now_ns,
                    kind: p.raw[0],
                    dcs: p.raw[6],
                    parts: vec![None; p.total as usize],
                    count: 0,
                });
                self.pending.len() - 1
            });
            let item = &mut self.pending[at];
            let slot = (p.number - 1) as usize;
            if item.kind != p.raw[0]
                || item.dcs != p.raw[6]
                || item.parts.len() != p.total as usize
                || item.parts[slot].as_ref().is_some_and(|old| old != p.raw)
            {
                self.pending.remove(at);
                return None;
            }
            if item.parts[slot].is_some() {
                return None;
            }
            item.parts[slot] = Some(*p.raw);
            item.count += 1;
            if item.count != p.total {
                return None;
            }
            let mut out = String::with_capacity(93 * p.total as usize);
            for part in self.pending.remove(at)?.parts.into_iter().flatten() {
                out.push_str(&page_text(&part));
            }
            out
        };
        if self.seen.len() == MAX_SEEN {
            self.seen.pop_front();
        }
        self.seen.push_back((p.key, now_ns));
        if body.contains('\0') {
            body = body.replace('\0', "\u{fffd}");
        }
        Some(Alert {
            serial: p.key.0,
            channel: p.key.1,
            body,
        })
    }
}
