// SPDX-License-Identifier: GPL-2.0-or-later
//! Primary, unauthenticated Internet profile only. MM owns the fresh
//! profile-primary permit, slot provenance, journal and readback policy.
use crate::{
    command::canonical_apn, descriptor, observable_apn, snapshot, Binding, Delivery, Error, Io,
    Slot,
};
use std::fs::File;

pub const APN_LIMIT: usize = 8192;

/// One anonymous, automatic Set. No raw text, credentials, or initial attach.
pub struct ApnSet<'a> {
    protocol: &'static [u8],
    name: &'a str,
    reopen: bool,
}

/// MM has independently admitted the possible loss of the SIM1 session.
/// This transport carries that decision. It does not grant authorization.
pub struct AuthorizedApnSet<'a>(ApnSet<'a>);

impl<'a> ApnSet<'a> {
    pub fn new(kind: u8, name: &'a str, reopen: bool) -> Result<Self, Error> {
        let protocol: &[u8] = match kind {
            2 => b"ip ",
            5 => b"ipv6 ",
            6 => b"ipv4v6 ",
            _ => return Err(Error::Unsupported),
        };
        if !canonical_apn(name.as_bytes()) {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            protocol,
            name,
            reopen,
        })
    }

    /// Accept the complete borrowed network-core Apn::fields() projection.
    pub fn from_fields(
        (kind, name, auth): (&str, &'a str, Option<(&str, &str)>),
        reopen: bool,
    ) -> Result<Self, Error> {
        if auth.is_some() {
            return Err(Error::Unsupported);
        }
        let kind = match kind {
            "ip" => 2,
            "ipv6" => 5,
            "ipv4v6" => 6,
            _ => return Err(Error::Unsupported),
        };
        Self::new(kind, name, reopen)
    }

    /// Only after MM verifies the current permit, exclusive lane, idle
    /// peers and authorization to close an open or opening PDN. Even with
    /// reopen=false, the driver's pending flag can cause that close.
    pub fn allow_session_close(self) -> AuthorizedApnSet<'a> {
        AuthorizedApnSet(self)
    }

    fn encode(self, buf: &mut [u8; 117]) -> &[u8] {
        let end = if self.reopen {
            b" - - reopen".as_slice()
        } else {
            b" - -"
        };
        let mut used = 0;
        for field in [self.protocol, self.name.as_bytes(), end] {
            buf[used..used + field.len()].copy_from_slice(field);
            used += field.len();
        }
        &buf[..used]
    }
}

/// Exact set revision in a complete anonymous, idle n086 apn_show record.
/// The final u32 revision and mixed-case names are observable but cannot
/// precede another Set.
/// MM still verifies the full Control samples, HOME and current permit.
pub fn apn_idle(raw: &[u8]) -> Option<u32> {
    idle_record(raw).map(|(revision, _)| revision)
}

fn idle_record(raw: &[u8]) -> Option<(u32, &[u8])> {
    if raw.len() > APN_LIMIT {
        return None;
    }
    let row = std::str::from_utf8(raw).ok()?;
    let (kind, rest) = row.strip_prefix("type=0x")?.split_once(" apn=")?;
    let (name, count) = rest.split_once(" auth=0x00 user_len=0 pass_len=0 pending=0 set=")?;
    let count = count.strip_suffix(" reopen=0\n")?;
    if count.is_empty()
        || count.len() > 10
        || count.len() > 1 && count.starts_with('0')
        || !count.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let revision = count.parse::<u32>().ok()?;
    let empty = name.is_empty() && revision == 0;
    let protocol = matches!(kind, "02" | "05" | "06") || (kind == "00" && empty);
    (protocol && (empty || observable_apn(name.as_bytes()))).then_some((revision, name.as_bytes()))
}

impl Io {
    /// Read one fresh read-only APN descriptor, bounded by EOF. This pins
    /// the inode independently of the calls, inbox and HOME endpoints.
    pub fn read_apn(
        &mut self,
        binding: Binding,
        file: &mut File,
        buf: &mut [u8],
    ) -> Result<usize, Error> {
        self.apn_read = None;
        let len = buf.len().min(APN_LIMIT);
        if len == 0 || binding.slot != Slot::One {
            return Err(Error::InvalidArgs);
        }
        let buf = &mut buf[..len];
        buf.fill(0);
        self.require(binding)?;
        self.lease.apn_target(file, false)?;
        let n = match snapshot::read(file, buf) {
            Ok(0) => return Err(Error::Protocol),
            Ok(n) => n,
            Err(error) => {
                buf.fill(0);
                return Err(error);
            }
        };
        // Keep the original lowercase-only requirement for the pre-Set
        // sample. An empty name passed idle_record only on revision zero.
        if self.barrier.is_none()
            && idle_record(&buf[..n]).is_some_and(|(rev, name)| {
                rev < u32::MAX && (name.is_empty() || canonical_apn(name))
            })
        {
            self.apn_read = Some(binding);
        }
        Ok(n)
    }

    /// Called only within an independently authorized, journaled Set.
    /// Written means byte delivery. It cannot confirm an applied APN or
    /// authorize InitialSubmit. Never complete or retry a short write.
    pub fn set_apn_on(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        deadline_ns: u64,
        mut file: File,
        set: AuthorizedApnSet<'_>,
    ) -> Result<Delivery, Error> {
        if binding.slot != Slot::One {
            return Err(Error::InvalidArgs);
        }
        self.admit(binding, serial, now_ns, deadline_ns)?;
        if self.apn_read.take() != Some(binding) {
            return Err(Error::WrongState);
        }
        self.lease.apn_target(&mut file, true)?;
        // "ipv4v6 " + 99 name bytes + " - - reopen". No terminal LF.
        let mut bytes = [0; 117];
        Ok(
            self.dispatch(binding, serial, now_ns, set.0.encode(&mut bytes), |data| {
                descriptor::write_once(file, data)
            }),
        )
    }
}
