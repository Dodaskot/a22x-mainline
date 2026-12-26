// SPDX-License-Identifier: GPL-2.0-or-later
//! Extract only lifecycle evidence. No IMS identity, peer name, address
//! from another owner, traffic selector or credential is retained or logged.
use super::{wire::Section, Error, Result};
use std::net::Ipv6Addr;
use std::num::{NonZeroU32, NonZeroU64};

#[derive(PartialEq, Eq)]
pub(super) struct Ike {
    pub id: NonZeroU64,
    pub local: Option<Ipv6Addr>,
}

#[derive(PartialEq, Eq)]
pub(super) struct Child {
    pub ike: NonZeroU64,
    pub id: NonZeroU64,
    pub local: Ipv6Addr,
    pub xfrm: NonZeroU32,
}

pub(super) enum Event {
    Unrelated,
    Retire,
    Ike(Ike, u64),
    Child(Child, u64),
}

fn identifier(value: &[u8]) -> Result<NonZeroU64> {
    if !value.iter().all(u8::is_ascii_digit) || value.first() == Some(&b'0') {
        return Err(Error::Protocol);
    }
    let id = std::str::from_utf8(value)
        .ok()
        .and_then(|v| v.parse::<NonZeroU64>().ok())
        .ok_or(Error::Protocol)?;
    if id.get() > u64::from(u32::MAX) {
        return Err(Error::Protocol);
    }
    Ok(id)
}

fn xfrm(value: &[u8]) -> Result<NonZeroU32> {
    let v = value.strip_prefix(b"0x").unwrap_or(value);
    if v.len() > 8 || !v.iter().all(u8::is_ascii_hexdigit) {
        return Err(Error::Protocol);
    }
    let s = std::str::from_utf8(v).map_err(|_| Error::Protocol)?;
    u32::from_str_radix(s, 16)
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or(Error::Protocol)
}

fn lifetime(s: &Section<'_>, keys: &[&[u8]]) -> Result<u64> {
    let mut seconds = u64::MAX;
    for key in keys {
        if let Some(value) = s.value(key)? {
            seconds = seconds.min(identifier(value)?.get());
        }
    }
    Ok(seconds)
}

pub(super) fn decode(
    name: &[u8],
    root: &Section<'_>,
    ike_name: &str,
    child_name: &str,
) -> Result<Event> {
    let (label, ike) = root.single_section()?;
    if label != ike_name.as_bytes() {
        return Ok(Event::Unrelated);
    }
    if matches!(name, b"ike-update" | b"ike-rekey" | b"child-rekey") {
        return Ok(Event::Retire);
    }
    match root.value(b"up")? {
        Some(b"yes") => (),
        Some(b"no") | None => return Ok(Event::Retire),
        _ => return Err(Error::Protocol),
    }
    if ike.required(b"version")? != b"2"
        || ike.required(b"state")? != b"ESTABLISHED"
        || ike.required(b"initiator")? != b"yes"
    {
        return Err(Error::Rejected);
    }
    let id = identifier(ike.required(b"uniqueid")?)?;
    let local = ike
        .one_value(b"local-vips")?
        .map(|v| {
            std::str::from_utf8(v)
                .ok()
                .and_then(|ip| ip.parse::<Ipv6Addr>().ok())
                .ok_or(Error::Protocol)
        })
        .transpose()?;
    let limit = lifetime(ike, &[b"rekey-time", b"reauth-time"])?;
    if name == b"ike-updown" {
        return Ok(Event::Ike(Ike { id, local }, limit));
    }
    if name != b"child-updown" {
        return Err(Error::Unsupported);
    }
    let (_, child) = ike.child(b"child-sas")?.single_section()?;
    if child.required(b"name")? != child_name.as_bytes()
        || child.required(b"state")? != b"INSTALLED"
        || !child.required(b"mode")?.eq_ignore_ascii_case(b"TUNNEL")
        || child.required(b"protocol")? != b"ESP"
    {
        return Err(Error::Rejected);
    }
    let interface = xfrm(child.required(b"if-id-in")?)?;
    if xfrm(child.required(b"if-id-out")?)? != interface {
        return Err(Error::Rejected);
    }
    let hard = identifier(child.required(b"life-time")?)?.get();
    let ttl = limit.min(hard).min(lifetime(child, &[b"rekey-time"])?);
    let status = Child {
        ike: id,
        id: identifier(child.required(b"uniqueid")?)?,
        local: local.ok_or(Error::Protocol)?,
        xfrm: interface,
    };
    Ok(Event::Child(status, ttl))
}
