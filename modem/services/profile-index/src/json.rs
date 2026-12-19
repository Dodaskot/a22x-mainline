// SPDX-License-Identifier: GPL-2.0-or-later
//! Validate JSON incrementally. Retain the selected pair and the keys of
//! currently open objects. The scalar scanner is adapted from hfp-select,
//! whose graph projection and last-wins object semantics do not apply here.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

// The Python decoder's recursion failure threshold depends on the runtime
// and thread stack. Use a fixed heap bound independent of the calling thread.
const MAX_NESTING: usize = 32_768;
// Default CPython limit for decimal integers.
const MAX_INTEGER_DIGITS: usize = 4300;

/// Match the byte-oriented Python decoder for UTF-8/16/32 with or without
/// byte order marks. Normal UTF-8 input is borrowed directly.
pub fn decode(bytes: &[u8]) -> Option<Text<'_>> {
    let (width, little, offset) = match bytes {
        [0, 0, 0xfe, 0xff, ..] => (4, false, 4),
        [0xff, 0xfe, 0, 0, ..] => (4, true, 4),
        [0xfe, 0xff, ..] => (2, false, 2),
        [0xff, 0xfe, ..] => (2, true, 2),
        [0, 0, _, _, ..] => (4, false, 0),
        [_, 0, 0, 0, ..] => (4, true, 0),
        [0, _, ..] => (2, false, 0),
        [_, 0, ..] => (2, true, 0),
        _ => {
            return std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
                .ok()
                .map(Text::Borrowed)
        }
    };
    let bytes = &bytes[offset..];
    if !bytes.len().is_multiple_of(width) {
        return None;
    }
    // Reserve the worst-case UTF-8 length once. No prior allocation with
    // partial decoded contents is abandoned on a resize or an invalid unit.
    let bound = bytes.len() / width * if width == 2 { 3 } else { 4 };
    let mut text = Wide(String::with_capacity(bound));
    if width == 2 {
        let units = bytes.as_chunks::<2>().0.iter().map(|&code| {
            if little {
                u16::from_le_bytes(code)
            } else {
                u16::from_be_bytes(code)
            }
        });
        for unit in char::decode_utf16(units) {
            text.0.push(unit.ok()?);
        }
    } else {
        for &code in bytes.as_chunks::<4>().0 {
            let unit = if little {
                u32::from_le_bytes(code)
            } else {
                u32::from_be_bytes(code)
            };
            text.0.push(char::from_u32(unit)?);
        }
    }
    Some(Text::Owned(text))
}

pub enum Text<'a> {
    Borrowed(&'a str),
    Owned(Wide),
}

// Wide input requires a transient UTF-8 buffer, including on an error path.
pub struct Wide(pub String);
impl Drop for Wide {
    fn drop(&mut self) {
        let mut bytes = std::mem::take(&mut self.0).into_bytes();
        bytes.fill(0);
        std::hint::black_box(&bytes);
    }
}

pub struct Reader<'a> {
    rest: &'a str,
}

enum Container<'a> {
    Object(BTreeSet<Cow<'a, str>>),
    Array,
}

impl<'a> Reader<'a> {
    pub fn new(rest: &'a str) -> Self {
        Self { rest }
    }

    pub fn finish(mut self) -> Option<()> {
        self.skip_ws();
        self.rest.is_empty().then_some(())
    }

    fn symbol(&mut self, token: &str) -> Option<()> {
        self.skip_ws();
        self.take(token)
    }

    pub fn null(&mut self) -> bool {
        self.symbol("null").is_some()
    }

    pub fn pair(&mut self) -> Option<(Cow<'a, str>, Cow<'a, str>)> {
        self.symbol("[")?;
        self.skip_ws();
        let first = self.string()?;
        self.symbol(",")?;
        self.skip_ws();
        let second = self.string()?;
        self.symbol("]")?;
        Some((first, second))
    }

    pub fn object(&mut self, mut field: impl FnMut(&mut Self, &str) -> Option<()>) -> Option<()> {
        let mut keys = BTreeSet::new();
        self.fields(|doc, key| {
            field(doc, &key)?;
            keys.insert(key).then_some(())
        })
    }

    /// Keep a sparse bitset for the two fixed-width home namespaces. A
    /// six-digit home with leading zero is distinct from its five-digit tail.
    /// Borrow the exact object bytes only after validating every member.
    pub fn homes(
        &mut self,
        mut field: impl FnMut(&mut Self, &str) -> Option<()>,
    ) -> Option<&'a str> {
        self.skip_ws();
        let start = self.rest;
        let mut seen = BTreeMap::<u32, u64>::new();
        self.fields(|doc, key| {
            if !super::valid_home(&key) {
                return None;
            }
            let offset = if key.len() == 5 { 0 } else { 100_000 };
            let code = offset + key.parse::<u32>().ok()?;
            let word = seen.entry(code / 64).or_default();
            let mask = 1u64 << (code % 64);
            if *word & mask != 0 {
                return None;
            }
            *word |= mask;
            field(doc, &key)
        })?;
        Some(&start[..start.len() - self.rest.len()])
    }

    fn fields(
        &mut self,
        mut field: impl FnMut(&mut Self, Cow<'a, str>) -> Option<()>,
    ) -> Option<()> {
        self.symbol("{")?;
        if self.symbol("}").is_some() {
            return Some(());
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.symbol(":")?;
            field(self, key)?;
            if self.symbol("}").is_some() {
                return Some(());
            }
            self.symbol(",")?;
        }
    }

    fn object_key(&mut self, keys: &mut BTreeSet<Cow<'a, str>>) -> Option<()> {
        self.skip_ws();
        if !keys.insert(self.string()?) {
            return None;
        }
        self.symbol(":")
    }

    /// Validate one value and isolate it for a typed projection. A row
    /// with the wrong schema must not leave the outer document half read.
    pub(super) fn value(&mut self) -> Option<Self> {
        let start = self.rest;
        self.skip_value()?;
        Some(Self::new(&start[..start.len() - self.rest.len()]))
    }

    /// The data index may coexist with other top-level metadata. Parse
    /// those values fully, including duplicate checks in nested objects.
    pub fn skip_value(&mut self) -> Option<()> {
        let mut stack = Vec::new();
        loop {
            self.skip_ws();
            match self.rest.as_bytes().first()? {
                b'{' | b'[' if stack.len() + 1 >= MAX_NESTING => return None,
                b'{' => {
                    self.take("{")?;
                    if self.symbol("}").is_none() {
                        let mut keys = BTreeSet::new();
                        self.object_key(&mut keys)?;
                        stack.push(Container::Object(keys));
                        continue;
                    }
                }
                b'[' => {
                    self.take("[")?;
                    if self.symbol("]").is_none() {
                        stack.push(Container::Array);
                        continue;
                    }
                }
                b'"' => {
                    // Validate every escape without allocating the ignored value.
                    self.string_parts(|_, _| {})?;
                }
                b'f' => self.take("false")?,
                b't' => self.take("true")?,
                b'n' => self.take("null")?,
                _ => self.number()?,
            }

            loop {
                let Some(top) = stack.last_mut() else {
                    return Some(());
                };
                let end = match top {
                    Container::Object(_) => "}",
                    Container::Array => "]",
                };
                if self.symbol(end).is_some() {
                    stack.pop();
                    continue;
                }
                self.symbol(",")?;
                if let Container::Object(keys) = top {
                    self.object_key(keys)?;
                }
                break;
            }
        }
    }

    /// Validate the complete JSON number, then accept only integer syntax
    /// representable by the typed voice policy. Do not coerce other scalars.
    pub(super) fn integer(&mut self) -> Option<i64> {
        self.skip_ws();
        let start = self.rest;
        self.number()?;
        start[..start.len() - self.rest.len()].parse().ok()
    }

    fn number(&mut self) -> Option<()> {
        let _ = self.take("-");
        let start = self.rest.len();
        if self.take("0").is_none() {
            self.digits()?;
        }
        let digits = start - self.rest.len();
        let mut integer = true;
        if self.take(".").is_some() {
            self.digits()?;
            integer = false;
        }
        if self.take("e").or_else(|| self.take("E")).is_some() {
            let _ = self.take("+").or_else(|| self.take("-"));
            self.digits()?;
            integer = false;
        }
        (!integer || digits <= MAX_INTEGER_DIGITS).then_some(())
    }

    fn skip_ws(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\n', '\r', '\t']);
    }

    fn take(&mut self, token: &str) -> Option<()> {
        self.rest = self.rest.strip_prefix(token)?;
        Some(())
    }

    fn digits(&mut self) -> Option<()> {
        let tail = self.rest.trim_start_matches(|c: char| c.is_ascii_digit());
        if self.rest.len() == tail.len() {
            return None;
        }
        self.rest = tail;
        Some(())
    }

    fn hex(&mut self) -> Option<u32> {
        let digits = self.rest.get(..4)?;
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        self.rest = &self.rest[4..];
        u32::from_str_radix(digits, 16).ok()
    }

    fn escape(&mut self) -> Option<char> {
        let c = self.rest.chars().next()?;
        self.rest = &self.rest[c.len_utf8()..];
        Some(match c {
            '"' | '\\' | '/' => c,
            'b' => '\u{8}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'u' => {
                let mut cp = self.hex()?;
                if (0xd800..=0xdbff).contains(&cp) {
                    self.take("\\u")?;
                    let low = self.hex()?;
                    if !(0xdc00..=0xdfff).contains(&low) {
                        return None;
                    }
                    cp = 0x10000 + ((cp - 0xd800) << 10) + (low - 0xdc00);
                }
                char::from_u32(cp)?
            }
            _ => return None,
        })
    }

    /// Only a literal JSON string can be returned as a slice of the input.
    /// Scan escapes without allocating a decoded copy of a rejected value.
    pub(super) fn borrowed_string(&mut self) -> Option<&'a str> {
        self.skip_ws();
        let mut escaped = false;
        let value = self.string_parts(|_, _| escaped = true)?;
        (!escaped).then_some(value)
    }

    /// Project only a known ASCII token. Even a completely escaped spelling
    /// needs at most six JSON bytes per letter and two surrounding quotes.
    pub(super) fn ascii_choice(&mut self, choices: &[&'static str]) -> Option<&'static str> {
        let mut row = self.value()?;
        row.skip_ws();
        let max = choices.iter().map(|s| s.len()).max()?;
        if row.rest.len() > max * 6 + 2 {
            return None;
        }
        let value = row.string()?;
        choices.iter().copied().find(|&s| s == value.as_ref())
    }

    fn string(&mut self) -> Option<Cow<'a, str>> {
        let mut decoded = None::<String>;
        let tail = self.string_parts(|plain, escaped| {
            let text = decoded.get_or_insert_with(String::new);
            text.push_str(plain);
            text.push(escaped);
        })?;
        Some(match decoded {
            None => Cow::Borrowed(tail),
            Some(mut text) => {
                text.push_str(tail);
                Cow::Owned(text)
            }
        })
    }

    fn string_parts(&mut self, mut emit: impl FnMut(&'a str, char)) -> Option<&'a str> {
        self.take("\"")?;
        loop {
            let i = self
                .rest
                .bytes()
                .position(|b| b < 32 || b == b'"' || b == b'\\')?;
            let plain = &self.rest[..i];
            self.rest = &self.rest[i..];
            if self.take("\"").is_some() {
                return Some(plain);
            }
            self.take("\\")?;
            emit(plain, self.escape()?);
        }
    }
}
