use crate::context::{lines, unsigned, words};

pub fn cb_head(head: &str) -> Option<u64> {
    let mut fields = words(head);
    if !head.ends_with('\n') || fields.next()? != "v1" {
        return None;
    }
    let high = unsigned(fields.next()?, 20)?;
    unsigned(fields.next()?, 20)?;
    fields.next().is_none().then_some(high)
}

#[derive(Clone, Copy)]
pub(crate) enum Kind<'a> {
    Page(&'a [u8]),
    Response(&'a [u8]),
    Other,
}

#[derive(Clone, Copy)]
pub(crate) struct Row<'a> {
    pub seq: u64,
    pub ms: u32,
    pub kind: Kind<'a>,
}

fn nybble(c: u8) -> u8 {
    // All callers have already validated the entire hexadecimal field.
    if c.is_ascii_digit() {
        c - b'0'
    } else {
        c.to_ascii_lowercase() - b'a' + 10
    }
}

pub(crate) fn decode<const N: usize>(hex: &[u8]) -> Option<[u8; N]> {
    let mut result = [0; N];
    for (out, pair) in result.iter_mut().zip(hex.get(..2 * N)?.as_chunks::<2>().0) {
        *out = nybble(pair[0]) << 4 | nybble(pair[1]);
    }
    Some(result)
}

fn row(line: &str, dedicated: bool) -> Option<Row<'_>> {
    let mut fields = words(line);
    let seq = unsigned(fields.next()?, if dedicated { 20 } else { 10 })?;
    let ms = u32::try_from(unsigned(fields.next()?, 10)?).ok()?;
    let ipc = fields.next()?;
    let tag = fields.next()?;
    let hex = fields.next().unwrap_or("").as_bytes();
    if seq == 0 || fields.next().is_some() || !hex.len().is_multiple_of(2) {
        return None;
    }
    if dedicated {
        if ipc != "ipc0"
            || !matches!(
                (tag, hex.len()),
                ("040d/3", 0 | 180) | ("041a/3", 2) | ("8001/2", 10)
            )
            || !hex.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        {
            return None;
        }
    } else {
        if seq > u32::MAX as u64 || !hex.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        // A legacy cursor follows all complete SEC events, including USSD.
        if tag == "0c08/3" && usize::from(decode::<3>(hex)?[2]) > hex.len() / 2 - 3 {
            return None;
        }
    }
    let kind = match (ipc, tag) {
        ("ipc0", "040d/3") => Kind::Page(hex),
        ("ipc0", "8001/2") if dedicated => Kind::Response(hex),
        _ => Kind::Other,
    };
    Some(Row { seq, ms, kind })
}

/// Validate the complete retained suffix before mutating any cursor.
pub(crate) fn snapshot(text: &str, high: u64) -> Option<Vec<Row<'_>>> {
    if !text.ends_with('\n') {
        return None;
    }
    let mut rows = Vec::with_capacity(32);
    for line in lines(text) {
        if rows.len() == 32 {
            return None;
        }
        rows.push(row(line, true)?);
    }
    let last = rows.last()?.seq;
    let count = rows.len() as u64;
    if last < high
        || count != last.min(32)
        || rows
            .iter()
            .enumerate()
            .any(|(i, r)| r.seq != last - count + i as u64 + 1)
    {
        return None;
    }
    Some(rows)
}

/// Ignore malformed legacy rows and the unterminated tail, as _new_events does.
pub(crate) fn legacy(text: &str) -> impl Iterator<Item = Row<'_>> {
    let mut seen = 0;
    text.split_inclusive('\n').filter_map(move |line| {
        let r = row(line.strip_suffix('\n')?, false)?;
        if r.seq <= seen {
            return None;
        }
        seen = r.seq;
        Some(r)
    })
}

/// For dispatch the final token sequence must match the last accepted
/// record, including the case of a repeated identical tail. The owner
/// checks the other consumers' cursors too.
pub(crate) fn legacy_head(text: &str) -> Option<u64> {
    if text.is_empty() {
        return Some(0);
    }
    let complete = text.strip_suffix('\n')?;
    let mut head = 0;
    let mut last_accepted = None;
    for line in complete.split('\n') {
        if let Some(r) = row(line, false).filter(|r| r.seq > head) {
            head = r.seq;
            last_accepted = Some(line);
        }
    }
    let last = complete.rsplit('\n').next()?;
    words(last_accepted?).eq(words(last)).then_some(head)
}
