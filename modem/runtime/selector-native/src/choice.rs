// SPDX-License-Identifier: GPL-2.0-or-later
//! The preference and receipt each contain only ASCII strings and booleans.
//! Larger canonical manifests are reconstructed separately, without accepting
//! caller-supplied paths or deserializing an unbounded JSON document.
use crate::{Dir, Result, is_digest, require};
use std::collections::BTreeMap;

#[derive(Debug, PartialEq, Eq)]
enum Value {
    Text(String),
    Flag(bool),
}

struct Parser<'a>(&'a [u8]);

impl Parser<'_> {
    fn spaces(&mut self) {
        while matches!(self.0.first(), Some(b' ' | b'\n' | b'\t' | b'\r')) {
            self.0 = &self.0[1..];
        }
    }

    fn eat(&mut self, token: &[u8]) -> bool {
        if let Some(rest) = self.0.strip_prefix(token) {
            self.0 = rest;
            true
        } else {
            false
        }
    }

    fn byte(&mut self) -> Result<u8> {
        let (b, rest) = self.0.split_first().ok_or("invalid-json")?;
        self.0 = rest;
        Ok(*b)
    }

    fn text(&mut self) -> Result<String> {
        require(self.eat(b"\""), "invalid-json")?;
        let mut out = String::new();
        loop {
            let b = match self.byte()? {
                b'"' => return Ok(out),
                b'\\' => match self.byte()? {
                    b'u' => {
                        let (hex, rest) = self.0.split_at_checked(4).ok_or("invalid-json")?;
                        require(hex.iter().all(u8::is_ascii_hexdigit), "invalid-json")?;
                        self.0 = rest;
                        u8::from_str_radix(
                            std::str::from_utf8(hex).map_err(|_| "invalid-json")?,
                            16,
                        )
                        .map_err(|_| "invalid-json")?
                    }
                    c @ (b'"' | b'/' | b'\\') => c,
                    _ => return Err("invalid-json"),
                },
                raw => raw,
            };
            require((0x20..=0x7e).contains(&b), "invalid-json")?;
            out.push(char::from(b));
        }
    }
}

pub(crate) struct Fields(BTreeMap<String, Value>);

impl Fields {
    pub(crate) fn read(raw: &[u8]) -> Result<Self> {
        let mut data = BTreeMap::new();
        let mut reader = Parser(raw);
        reader.spaces();
        require(reader.eat(b"{"), "invalid-object")?;
        reader.spaces();
        if !reader.eat(b"}") {
            loop {
                reader.spaces();
                let key = reader.text()?;
                reader.spaces();
                require(reader.eat(b":"), "invalid-json")?;
                reader.spaces();
                let value = if reader.eat(b"true") {
                    Value::Flag(true)
                } else if reader.eat(b"false") {
                    Value::Flag(false)
                } else {
                    Value::Text(reader.text()?)
                };
                require(data.insert(key, value).is_none(), "duplicate-key")?;
                reader.spaces();
                if reader.eat(b"}") {
                    break;
                }
                require(reader.eat(b","), "invalid-json")?;
            }
        }
        reader.spaces();
        require(reader.0.is_empty(), "invalid-json")?;
        Ok(Self(data))
    }

    pub(crate) fn text(&self, key: &str) -> Result<&str> {
        match self.0.get(key) {
            Some(Value::Text(x)) => Ok(x),
            _ => Err("invalid-field"),
        }
    }

    pub(crate) fn flag(&self, key: &str) -> Result<bool> {
        match self.0.get(key) {
            Some(Value::Flag(x)) => Ok(*x),
            _ => Err("invalid-field"),
        }
    }

    pub(crate) fn has(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }

    pub(crate) fn native(&self) -> Result<Option<&str>> {
        let name = "ofono_native_sha256";
        if !self.has(name) {
            return Ok(None);
        }
        let pin = self.text(name)?;
        require(
            self.flag("ofono")? && is_digest(pin),
            "invalid-native-ofono-choice",
        )?;
        Ok(Some(pin))
    }

    pub(crate) fn paired(&self) -> Result<bool> {
        if !self.has("mm_ofono_pair") {
            return Ok(false);
        }
        require(
            self.flag("mm_ofono_pair")?
                && self.flag("ofono")?
                && self.native()?.is_some()
                && crate::pair::manager(self.text("mm_native_sha256")?)
                && self.flag("mm_inbox_native")?
                && self.flag("mm_data_native")?,
            "invalid-native-pair",
        )?;
        Ok(true)
    }

    pub(crate) fn manager(&self) -> Result<Option<&str>> {
        let name = "mm_native_sha256";
        if !self.has(name) {
            return Ok(None);
        }
        let pin = self.text(name)?;
        require(
            is_digest(pin)
                && (self.paired()? || (!self.flag("ofono")? && !self.has("ofono_native_sha256"))),
            "invalid-native-mm-choice",
        )?;
        Ok(Some(pin))
    }

    pub(crate) fn inbox(&self) -> Result<bool> {
        if !self.has("mm_inbox_native") {
            return Ok(false);
        }
        require(
            self.flag("mm_inbox_native")? && self.manager()?.is_some(),
            "invalid-inbox-choice",
        )?;
        Ok(true)
    }

    pub(crate) fn data(&self) -> Result<bool> {
        if !self.has("mm_data_native") {
            return Ok(false);
        }
        require(
            self.flag("mm_data_native")? && self.inbox()?,
            "invalid-data-choice",
        )?;
        Ok(true)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Choice {
    pub(crate) package: Option<String>,
    pub(crate) fallback: bool,
    pub(crate) ofono: bool,
    pub(crate) native: Option<String>,
    pub(crate) manager: Option<String>,
    pub(crate) inbox: bool,
    pub(crate) data: bool,
}

impl Choice {
    pub(crate) fn parse(raw: &[u8]) -> Result<Self> {
        let f = Fields::read(raw)?;
        require(f.text("mode")? == "standalone", "standalone-not-selected")?;
        let ofono = f.flag("ofono")?;
        let pair = f.paired()?;
        let native = f.native()?.map(String::from);
        let manager = f.manager()?.map(String::from);
        let inbox = f.inbox()?;
        let data = f.data()?;
        let count = f.0.len()
            - usize::from(pair)
            - usize::from(native.is_some())
            - usize::from(manager.is_some())
            - usize::from(inbox)
            - usize::from(data);
        let (package, fallback) = match f.text("source")? {
            "boot" if count == 3 => (None, false),
            "package" if count == 5 => {
                let pin = f.text("manifest_sha256")?;
                require(is_digest(pin), "invalid-package-choice")?;
                let fallback = match f.text("fallback")? {
                    "refuse" => false,
                    "boot" if native.is_none() && manager.is_none() => true,
                    _ => return Err("invalid-package-choice"),
                };
                (Some(pin.to_owned()), fallback)
            }
            _ => return Err("invalid-package-choice"),
        };
        Ok(Self {
            package,
            fallback,
            ofono,
            native,
            manager,
            inbox,
            data,
        })
    }

    pub(crate) fn load(root: &Dir, expected: Option<&[u8; 32]>) -> Result<Self> {
        let raw = match root.read("etc/a22x/runtime.json", 1024, None) {
            Err("missing-file") => root.read("run/a22x/standalone.json", 1024, None)?,
            result => result?,
        };
        if let Some(pin) = expected {
            require(&crate::digest_bytes(&raw)? == pin, "choice-changed")?;
        }
        Self::parse(&raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn escaped_preference() {
        let choice =
            Choice::parse(br#" { "mode":"standalone","sourc\u0065":"boot","ofono":false } "#)
                .unwrap();
        assert_eq!(
            choice,
            Choice {
                package: None,
                fallback: false,
                ofono: false,
                native: None,
                manager: None,
                inbox: false,
                data: false
            }
        );
    }
    #[test]
    fn strict_object() {
        for raw in [
            r#"{"x":"1","x":"2"}"#,
            r#"{"x":"1","\u0078":false}"#,
            r#"{"x":true,}"#,
            r#"{"x":"\u0000"}"#,
            r#"{"x":true}{}"#,
            r#"{"x":"\u+001"}"#,
            r#"{"x":1}"#,
            r#"{"x":[1]}"#,
        ] {
            assert!(Fields::read(raw.as_bytes()).is_err());
        }
    }
}
