// SPDX-License-Identifier: MIT
//! Typed, order-independent equality of all GetSettings dictionaries.
//! The policy receives references only. The bounded comparison buffer is
//! never logged, exposed, or persisted and is cleared on drop.
use super::{Error, Result};
use a22x_profile_policy::{self as policy, Apn, Profile};
use dbus::arg::{ArgType as Type, Iter};
use dbus::{Message, Path, Signature};

const MAX_BYTES: usize = 128 * 1024;
const MAX_NODES: usize = 8192;
const MAX_DEPTH: usize = 16;
const MAX_TEXT: usize = 8192;
const BAD: Error = Error::Protocol;

#[derive(Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct Stamp(Vec<u8>);

impl Drop for Stamp {
    fn drop(&mut self) {
        self.0.fill(0);
        std::hint::black_box(&self.0);
    }
}

struct Budget {
    bytes: usize,
    nodes: usize,
}

impl Budget {
    fn push(&mut self, out: &mut Stamp, b: &[u8]) -> Result<()> {
        self.bytes = self.bytes.checked_sub(b.len()).ok_or(Error::TooMany)?;
        out.0.extend_from_slice(b);
        Ok(())
    }

    fn text(&mut self, out: &mut Stamp, value: &str) -> Result<()> {
        if value.len() > MAX_TEXT {
            return Err(Error::TooMany);
        }
        self.push(out, &(value.len() as u32).to_le_bytes())?;
        self.push(out, value.as_bytes())
    }

    fn encode(&mut self, mut it: Iter<'_>, out: &mut Stamp, depth: usize) -> Result<()> {
        self.nodes = self.nodes.checked_sub(1).ok_or(Error::TooMany)?;
        if depth > MAX_DEPTH {
            return Err(Error::TooMany);
        }
        let kind = it.arg_type();
        self.push(out, &[kind as u8])?;
        macro_rules! number {
            ($t:ty) => {
                self.push(out, &it.get::<$t>().ok_or(BAD)?.to_le_bytes())
            };
        }
        match kind {
            Type::Byte => number!(u8),
            Type::Boolean => self.push(out, &[it.get::<bool>().ok_or(BAD)? as u8]),
            Type::Int16 => number!(i16),
            Type::UInt16 => number!(u16),
            Type::Int32 => number!(i32),
            Type::UInt32 => number!(u32),
            Type::Int64 => number!(i64),
            Type::UInt64 => number!(u64),
            Type::Double => number!(f64),
            Type::String => self.text(out, it.get::<&str>().ok_or(BAD)?),
            Type::ObjectPath => self.text(out, &it.get::<Path<'_>>().ok_or(BAD)?),
            Type::Signature => self.text(out, &it.get::<Signature<'_>>().ok_or(BAD)?),
            Type::Array | Type::Struct | Type::Variant => {
                let signature = it.signature();
                self.text(out, &signature)?;
                let mut child = it.recurse(kind).ok_or(BAD)?;
                let index = out.0.len();
                self.push(out, &[0; 4])?;
                let mut count = 0u32;
                if signature.starts_with("a{") {
                    let mut entries = Vec::new();
                    while child.arg_type() != Type::Invalid {
                        let mut pair = child.recurse(Type::DictEntry).ok_or(BAD)?;
                        let mut key = Stamp::default();
                        let mut value = Stamp::default();
                        self.encode(pair, &mut key, depth + 1)?;
                        if !pair.next() {
                            return Err(BAD);
                        }
                        self.encode(pair, &mut value, depth + 1)?;
                        if pair.next() {
                            return Err(BAD);
                        }
                        entries.push((key, value));
                        count += 1;
                        child.next();
                    }
                    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
                    if entries.windows(2).any(|p| p[0].0 == p[1].0) {
                        return Err(BAD);
                    }
                    for (k, v) in entries {
                        // Already budgeted on insertion.
                        out.0.extend_from_slice(&k.0);
                        out.0.extend_from_slice(&v.0);
                    }
                } else {
                    while child.arg_type() != Type::Invalid {
                        self.encode(child, out, depth + 1)?;
                        count += 1;
                        child.next();
                    }
                }
                out.0[index..index + 4].copy_from_slice(&count.to_le_bytes());
                Ok(())
            }
            Type::UnixFd | Type::Invalid | Type::DictEntry => Err(BAD),
        }
    }
}

fn root<'a>(message: &'a Message, sig: &str) -> Result<Iter<'a>> {
    let mut it = message.iter_init();
    if it.arg_type() == Type::Invalid || &*it.signature() != sig {
        return Err(BAD);
    }
    let one = it;
    if it.next() {
        return Err(BAD);
    }
    Ok(one)
}

pub(crate) fn owner(message: &Message) -> Result<&str> {
    let name = root(message, "s")?.get::<&str>().ok_or(BAD)?;
    if !name.starts_with(':') || dbus::strings::BusName::new(name).is_err() {
        return Err(BAD);
    }
    Ok(name)
}

pub(crate) fn paths(message: &Message) -> Result<Vec<Path<'_>>> {
    let mut entries = root(message, "ao")?.recurse(Type::Array).ok_or(BAD)?;
    let mut paths = Vec::new();
    while entries.arg_type() != Type::Invalid {
        if paths.len() == policy::MAX_CONNECTIONS {
            return Err(Error::TooMany);
        }
        let path: Path<'_> = entries.read().map_err(|_| BAD)?;
        if path.len() > 1024 {
            return Err(Error::TooMany);
        }
        paths.push(path);
    }
    Ok(paths)
}

fn dict<'a>(
    mut value: Iter<'a>,
    max: usize,
    mut f: impl FnMut(&'a str, Iter<'a>) -> Result<()>,
) -> Result<()> {
    let mut items = value.recurse(Type::Array).ok_or(BAD)?;
    let mut count = 0;
    while items.arg_type() != Type::Invalid {
        count += 1;
        if count > max {
            return Err(Error::TooMany);
        }
        let mut pair = items.recurse(Type::DictEntry).ok_or(BAD)?;
        let key = pair.get::<&str>().ok_or(BAD)?;
        if key.len() > 1024 || !pair.next() {
            return Err(BAD);
        }
        f(key, pair)?;
        items.next();
    }
    Ok(())
}

pub(crate) fn settings(message: &Message) -> Result<(Profile<'_>, Stamp)> {
    let input = root(message, "a{sa{sv}}")?;
    let mut stamp = Stamp::default();
    Budget {
        bytes: MAX_BYTES,
        nodes: MAX_NODES,
    }
    .encode(input, &mut stamp, 0)?;
    let mut row = Profile::default();
    dict(input, 128, |section, fields| {
        dict(fields, 512, |name, mut variant| {
            let mut field = variant.recurse(Type::Variant).ok_or(BAD)?;
            fn s(mut i: Iter<'_>) -> Result<&str> {
                i.get::<&str>().ok_or(BAD)
            }
            let b = |mut i: Iter<'_>| i.get::<bool>().ok_or(BAD);
            match (section, name) {
                ("connection", "type") => row.connection.kind = Some(s(field)?),
                ("connection", "interface-name") => row.connection.interface_name = s(field)?,
                ("connection", "autoconnect") => row.connection.autoconnect = Some(b(field)?),
                ("connection", "autoconnect-priority") => {
                    row.connection.priority = field.get::<i32>().ok_or(BAD)?
                }
                ("connection", "controller" | "master") => {
                    row.connection.linked |= !s(field)?.is_empty()
                }
                ("connection", "secondaries") => {
                    if &*field.signature() != "as" {
                        return Err(BAD);
                    }
                    row.connection.linked |=
                        field.recurse(Type::Array).ok_or(BAD)?.arg_type() != Type::Invalid;
                }
                ("gsm", "device-id") => row.gsm.device_id = s(field)?,
                ("gsm", "sim-id") => row.gsm.sim_id = s(field)?,
                ("gsm", "sim-operator-id") => row.gsm.sim_operator_id = s(field)?,
                ("gsm", "network-id") => row.gsm.network_id = s(field)?,
                ("gsm", "home-only") => row.gsm.home_only = b(field)?,
                ("gsm", "auto-config") => row.gsm.auto_config = b(field)?,
                ("gsm", "initial-eps-bearer-configure") => {
                    row.gsm.initial_eps_bearer_configure = b(field)?
                }
                ("gsm", "apn") => row.gsm.apn = Apn::classify(Some(s(field)?)),
                ("gsm", "initial-eps-bearer-apn") => {
                    row.gsm.has_initial_apn = !s(field)?.is_empty()
                }
                ("gsm", "device-uid") => row.gsm.has_device_uid = !s(field)?.is_empty(),
                ("gsm", "username") => row.gsm.has_username = !s(field)?.is_empty(),
                ("gsm", "password") => row.gsm.has_password = !s(field)?.is_empty(),
                ("gsm", "number") => row.gsm.has_number = !s(field)?.is_empty(),
                ("ipv4", "method") => row.ipv4.method = s(field)?,
                ("ipv6", "method") => row.ipv6.method = s(field)?,
                ("ipv4", "never-default") => row.ipv4.never_default = b(field)?,
                ("ipv6", "never-default") => row.ipv6.never_default = b(field)?,
                ("user", "data") => {
                    if &*field.signature() != "a{ss}" {
                        return Err(BAD);
                    }
                    dict(field, 512, |key, entry| {
                        match key {
                            policy::MARKER => row.marker = Some(s(entry)?),
                            policy::ROLE => row.role = Some(s(entry)?),
                            _ => (),
                        }
                        Ok(())
                    })?;
                }
                _ => (),
            }
            Ok(())
        })
    })?;
    Ok((row, stamp))
}
