// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only subset of the public strongSwan VICI event protocol. Values
//! borrow caller storage. No field, identity, raw frame or log may escape.
use super::{Error, Result};
use std::collections::BTreeMap;

const LIMIT: usize = 512 * 1024;
// Sufficient for one IKE_SA, one CHILD_SA and their rekey envelopes.
const MAX_ELEMENTS: usize = 256;
const MAX_DEPTH: u8 = 5;

/// The length includes the four-byte stream header. A short frame is not an
/// event. Keep unconsumed bytes in the admitted transport, not in this view.
pub fn frame_len(bytes: &[u8]) -> Result<Option<usize>> {
    let Some(prefix) = bytes.first_chunk::<4>() else {
        return Ok(None);
    };
    let len = complete_len(*prefix)?;
    Ok((bytes.len() >= len).then_some(len))
}

pub(super) fn complete_len(prefix: [u8; 4]) -> Result<usize> {
    let n = u32::from_be_bytes(prefix) as usize;
    if !(1..=LIMIT).contains(&n) {
        return Err(Error::Protocol);
    }
    Ok(n + 4)
}

pub(super) const NAMES: [&[u8]; 5] = [
    b"ike-update",
    b"ike-rekey",
    b"child-rekey",
    b"ike-updown",
    b"child-updown",
];

/// Only a subscription, never a command or a connection configuration.
pub(super) fn subscription(index: usize) -> Option<Vec<u8>> {
    let name = NAMES.get(index)?;
    let mut frame = Vec::with_capacity(name.len() + 6);
    frame.extend_from_slice(&((name.len() + 2) as u32).to_be_bytes());
    frame.extend_from_slice(&[3, name.len() as u8]);
    frame.extend_from_slice(name);
    Some(frame)
}

pub(super) enum Frame<'a> {
    Confirm,
    Event(&'a [u8], Section<'a>),
}

enum Field<'a> {
    Value(&'a [u8]),
    List(Vec<&'a [u8]>),
    Section(Section<'a>),
}

#[derive(Default)]
pub(super) struct Section<'a>(BTreeMap<&'a [u8], Field<'a>>);

impl<'a> Section<'a> {
    pub(super) fn value(&self, key: &[u8]) -> Result<Option<&'a [u8]>> {
        match self.0.get(key) {
            Some(Field::Value(v)) => Ok(Some(*v)),
            None => Ok(None),
            _ => Err(Error::Protocol),
        }
    }

    pub(super) fn required(&self, key: &[u8]) -> Result<&'a [u8]> {
        self.value(key)?.ok_or(Error::Protocol)
    }

    pub(super) fn one_value(&self, key: &[u8]) -> Result<Option<&'a [u8]>> {
        match self.0.get(key) {
            Some(Field::List(v)) if v.len() == 1 => Ok(Some(v[0])),
            None => Ok(None),
            _ => Err(Error::Protocol),
        }
    }

    pub(super) fn child(&self, key: &[u8]) -> Result<&Self> {
        match self.0.get(key) {
            Some(Field::Section(s)) => Ok(s),
            _ => Err(Error::Protocol),
        }
    }

    pub(super) fn single_section(&self) -> Result<(&'a [u8], &Self)> {
        let mut sections = self.0.iter().filter_map(|(name, f)| match f {
            Field::Section(s) => Some((*name, s)),
            _ => None,
        });
        let result = sections.next().ok_or(Error::Protocol)?;
        if sections.next().is_some() {
            return Err(Error::Protocol);
        }
        Ok(result)
    }
}

struct Cursor<'a> {
    tail: &'a [u8],
    left: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, tail) = self.tail.split_at_checked(n).ok_or(Error::Protocol)?;
        self.tail = tail;
        Ok(head)
    }
    fn tag(&mut self) -> Result<u8> {
        self.left = self.left.checked_sub(1).ok_or(Error::TooMany)?;
        Ok(self.take(1)?[0])
    }
    fn name(&mut self) -> Result<&'a [u8]> {
        let n = self.take(1)?[0];
        let name = self.take(usize::from(n))?;
        if name.is_empty() || !name.iter().all(|c| matches!(c, b' '..=b'~')) {
            return Err(Error::Protocol);
        }
        Ok(name)
    }
    fn blob(&mut self) -> Result<&'a [u8]> {
        let b = self.take(2)?;
        self.take(usize::from(u16::from_be_bytes([b[0], b[1]])))
    }
    fn list(&mut self) -> Result<Field<'a>> {
        let mut items = Vec::new();
        loop {
            match self.tag()? {
                5 => items.push(self.blob()?),
                6 => return Ok(Field::List(items)),
                _ => return Err(Error::Protocol),
            }
        }
    }
    fn section(&mut self, depth: u8) -> Result<Section<'a>> {
        if depth > MAX_DEPTH {
            return Err(Error::TooMany);
        }
        let mut s = Section::default();
        while !self.tail.is_empty() {
            let code = self.tag()?;
            if code == 2 && depth != 0 {
                return Ok(s);
            }
            if !matches!(code, 1 | 3 | 4) {
                return Err(Error::Protocol);
            }
            let name = self.name()?;
            let field = match code {
                1 => Field::Section(self.section(depth + 1)?),
                3 => Field::Value(self.blob()?),
                _ => self.list()?,
            };
            if s.0.insert(name, field).is_some() {
                return Err(Error::Protocol);
            }
        }
        if depth != 0 {
            return Err(Error::Protocol);
        }
        Ok(s)
    }
}

pub(super) fn parse(bytes: &[u8]) -> Result<Frame<'_>> {
    if frame_len(bytes)? != Some(bytes.len()) {
        return Err(Error::Protocol);
    }
    let mut c = Cursor {
        tail: &bytes[4..],
        left: MAX_ELEMENTS,
    };
    match c.take(1)?[0] {
        5 if c.tail.is_empty() => Ok(Frame::Confirm),
        6 if c.tail.is_empty() => Err(Error::Unsupported),
        7 => {
            let name = c.name()?;
            if !NAMES.contains(&name) {
                return Err(Error::Unsupported);
            }
            Ok(Frame::Event(name, c.section(0)?))
        }
        _ => Err(Error::Protocol),
    }
}
