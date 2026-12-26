// SPDX-License-Identifier: GPL-2.0-or-later
//! pw-dump is UTF-8 JSON. Borrow unescaped strings and number tokens. Validate
//! the whole document, but only keep the row, info and props dictionaries.
//! In particular the potentially large parameter arrays are never stored.

use std::borrow::Cow;

pub const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_DEPTH: usize = 64;
const MAX_FIELDS: usize = 256 * 1024;

#[derive(Debug)]
pub enum Value<'a> {
    Object(Vec<(Cow<'a, str>, Value<'a>)>),
    Text(Cow<'a, str>),
    Number(&'a str),
    False,
    Other,
}

impl Value<'_> {
    pub fn get(&self, key: &str) -> Option<&Self> {
        let Self::Object(fields) = self else {
            return None;
        };
        // Same duplicate-key semantics as json.loads.
        fields.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(value) => Some(value),
            _ => None,
        }
    }
}

struct Parser<'a> {
    rest: &'a str,
    remaining_fields: usize,
}

pub fn parse(input: &[u8]) -> Option<Vec<Value<'_>>> {
    if input.len() > MAX_BYTES {
        return None;
    }
    let mut parser = Parser {
        rest: std::str::from_utf8(input.strip_prefix(b"\xef\xbb\xbf").unwrap_or(input)).ok()?,
        remaining_fields: MAX_FIELDS,
    };
    let mut rows = Vec::new();
    parser.skip_ws();
    parser.take("[")?;
    parser.skip_ws();
    if parser.take("]").is_none() {
        loop {
            parser.reserve()?;
            parser.take("{")?;
            rows.push(parser.object(1, true)?);
            parser.skip_ws();
            if parser.take("]").is_some() {
                break;
            }
            parser.take(",")?;
            parser.skip_ws();
        }
    }
    parser.skip_ws();
    parser.rest.is_empty().then_some(rows)
}

// Keep only graph fields inspected by the policy. Unrelated client
// properties and metadata are often much larger than the selected rows.
fn required(depth: usize, key: &str) -> bool {
    match depth {
        1 => matches!(key, "type" | "id" | "info"),
        2 => matches!(key, "props" | "state" | "output-node-id" | "input-node-id"),
        3 => matches!(
            key,
            "media.class"
                | "node.name"
                | "node.id"
                | "object.serial"
                | "api.bluez5.codec"
                | "api.bluez5.profile"
                | "api.bluez5.address"
                | "api.bluez5.class"
                | "device.id"
                | "device.api"
                | "audio.channels"
                | "audio.rate"
                | "port.direction"
                | "port.monitor"
                | "port.control"
                | "audio.channel"
                | "format.dsp"
        ),
        _ => false,
    }
}

impl<'a> Parser<'a> {
    fn reserve(&mut self) -> Option<()> {
        self.remaining_fields = self.remaining_fields.checked_sub(1)?;
        Some(())
    }

    fn skip_ws(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\n', '\r', '\t']);
    }

    fn take(&mut self, token: &str) -> Option<()> {
        self.rest = self.rest.strip_prefix(token)?;
        Some(())
    }

    fn object(&mut self, depth: usize, keep: bool) -> Option<Value<'a>> {
        let mut fields = Vec::new();
        self.skip_ws();
        if self.take("}").is_none() {
            loop {
                self.skip_ws();
                let key = self.string()?;
                self.skip_ws();
                self.take(":")?;
                let child = keep && matches!((depth, key.as_ref()), (1, "info") | (2, "props"));
                let value = self.value(depth + 1, child)?;
                if keep && required(depth, &key) {
                    self.reserve()?;
                    fields.push((key, value));
                }
                self.skip_ws();
                if self.take("}").is_some() {
                    break;
                }
                self.take(",")?;
            }
        }
        Some(if keep {
            Value::Object(fields)
        } else {
            Value::Other
        })
    }

    fn value(&mut self, depth: usize, keep_object: bool) -> Option<Value<'a>> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.skip_ws();
        match self.rest.as_bytes().first()? {
            b'{' => {
                self.take("{")?;
                self.object(depth, keep_object)
            }
            b'[' => {
                self.take("[")?;
                self.skip_ws();
                if self.take("]").is_none() {
                    loop {
                        self.value(depth + 1, false)?;
                        self.skip_ws();
                        if self.take("]").is_some() {
                            break;
                        }
                        self.take(",")?;
                    }
                }
                Some(Value::Other)
            }
            b'"' => self.string().map(Value::Text),
            b'f' => self.take("false").map(|_| Value::False),
            b't' => self.take("true").map(|_| Value::Other),
            b'n' => self.take("null").map(|_| Value::Other),
            _ => self.number().map(Value::Number),
        }
    }

    fn digits(&mut self) -> Option<()> {
        let tail = self.rest.trim_start_matches(|c: char| c.is_ascii_digit());
        if self.rest.len() == tail.len() {
            return None;
        }
        self.rest = tail;
        Some(())
    }

    fn number(&mut self) -> Option<&'a str> {
        let start = self.rest;
        let _ = self.take("-");
        if self.take("0").is_none() {
            self.digits()?;
        }
        if self.take(".").is_some() {
            self.digits()?;
        }
        if self.take("e").or_else(|| self.take("E")).is_some() {
            let _ = self.take("+").or_else(|| self.take("-"));
            self.digits()?;
        }
        Some(&start[..start.len() - self.rest.len()])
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

    fn string(&mut self) -> Option<Cow<'a, str>> {
        self.take("\"")?;
        let mut decoded = None::<String>;
        loop {
            let i = self
                .rest
                .bytes()
                .position(|b| b < 32 || b == b'"' || b == b'\\')?;
            let plain = &self.rest[..i];
            self.rest = &self.rest[i..];
            if self.take("\"").is_some() {
                return Some(match decoded {
                    None => Cow::Borrowed(plain),
                    Some(mut text) => {
                        text.push_str(plain);
                        Cow::Owned(text)
                    }
                });
            }
            self.take("\\")?;
            let text = decoded.get_or_insert_with(String::new);
            text.push_str(plain);
            text.push(self.escape()?);
        }
    }
}
