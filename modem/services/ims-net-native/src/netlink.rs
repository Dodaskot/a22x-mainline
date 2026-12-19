// SPDX-License-Identifier: GPL-2.0-or-later
//! Minimal native-endian Linux rtnetlink codec. Every request is scoped to
//! an interface index; no packet socket, resolver or external process.
use crate::{unicast, Binding, Fault, Lease, Match, Result, Route, Source};
use std::net::Ipv6Addr;

#[cfg(test)]
mod tests;

const V6: u8 = libc::AF_INET6 as u8;
const SEQ: u32 = 1; // Each exchange has its own unicast socket.
const HEADER: usize = 16;
// Private discriminator in addition to the exact /128, output, preferred
// source and in-process ownership record. Never adopt a pre-existing route.
const PROTOCOL: u8 = 240;
const METRIC: u32 = 42_424;
const IFA_PROTO: u16 = 11;
// Route attributes from linux/rtnetlink.h. The libc crate defines only
// some of them for musl, so all are named here once (W10).
const RTA_DST: libc::c_ushort = 1;
const RTA_OIF: libc::c_ushort = 4;
const RTA_PRIORITY: libc::c_ushort = 6;
const RTA_PREFSRC: libc::c_ushort = 7;
const RTA_CACHEINFO: libc::c_ushort = 12;
const RTA_TABLE: libc::c_ushort = 15;
const RTA_PREF: libc::c_ushort = 20;
const RTA_EXPIRES: libc::c_ushort = 23;
const IFA_FLAGS: u16 = 8;
const IFAPROT_KERNEL_RA: u8 = 2;

#[derive(Clone, Copy)]
enum Expect {
    Ack,
    Dump(u16),
}
pub(super) struct Request {
    pub bytes: Vec<u8>,
    expect: Expect,
}

fn u16n(bytes: &[u8]) -> Result<u16> {
    Ok(u16::from_ne_bytes(
        bytes.try_into().map_err(|_| Fault::Invalid)?,
    ))
}
fn u32n(bytes: &[u8]) -> Result<u32> {
    Ok(u32::from_ne_bytes(
        bytes.try_into().map_err(|_| Fault::Invalid)?,
    ))
}
fn ip(bytes: &[u8]) -> Result<Ipv6Addr> {
    Ok(Ipv6Addr::from(
        <[u8; 16]>::try_from(bytes).map_err(|_| Fault::Invalid)?,
    ))
}

fn attr(out: &mut Vec<u8>, kind: u16, bytes: &[u8]) {
    out.extend_from_slice(&((bytes.len() + 4) as u16).to_ne_bytes());
    out.extend_from_slice(&kind.to_ne_bytes());
    out.extend_from_slice(bytes);
    out.resize(out.len().next_multiple_of(4), 0);
}
fn find(mut data: &[u8], kind: u16) -> Result<Option<&[u8]>> {
    let mut found = None;
    while !data.is_empty() {
        if data.len() < 4 {
            return Err(Fault::Invalid);
        }
        let len = usize::from(u16n(&data[..2])?);
        let tag = u16n(&data[2..4])?;
        if len < 4 || len > data.len() {
            return Err(Fault::Invalid);
        }
        if tag & 0x3fff == kind {
            if found.is_some() || tag != kind {
                return Err(Fault::Invalid);
            }
            found = Some(&data[4..len]);
        }
        data = data.get(len.next_multiple_of(4)..).ok_or(Fault::Invalid)?;
    }
    Ok(found)
}

fn request(kind: u16, flags: i32, body: &[u8], expect: Expect) -> Request {
    let mut bytes = Vec::with_capacity(HEADER + body.len());
    bytes.extend_from_slice(&((HEADER + body.len()) as u32).to_ne_bytes());
    bytes.extend_from_slice(&kind.to_ne_bytes());
    bytes.extend_from_slice(&((flags | libc::NLM_F_REQUEST) as u16).to_ne_bytes());
    bytes.extend_from_slice(&SEQ.to_ne_bytes());
    bytes.extend_from_slice(&0u32.to_ne_bytes());
    bytes.extend_from_slice(body);
    Request { bytes, expect }
}

pub(super) fn up(index: u32) -> Request {
    let mut body = [0; 16];
    body[4..8].copy_from_slice(&index.to_ne_bytes());
    body[8..12].copy_from_slice(&libc::IFF_UP.to_ne_bytes());
    body[12..16].copy_from_slice(&libc::IFF_UP.to_ne_bytes());
    request(libc::RTM_NEWLINK, libc::NLM_F_ACK, &body, Expect::Ack)
}

pub(super) fn addresses(index: u32) -> Request {
    let mut body = [0; 8];
    body[0] = V6;
    body[4..8].copy_from_slice(&index.to_ne_bytes());
    request(
        libc::RTM_GETADDR,
        libc::NLM_F_DUMP,
        &body,
        Expect::Dump(libc::RTM_NEWADDR),
    )
}

pub(super) fn routes(index: u32) -> Request {
    let mut body = vec![0; 12];
    body[0] = V6;
    body[4] = libc::RT_TABLE_MAIN;
    attr(&mut body, RTA_OIF, &index.to_ne_bytes());
    request(
        libc::RTM_GETROUTE,
        libc::NLM_F_DUMP,
        &body,
        Expect::Dump(libc::RTM_NEWROUTE),
    )
}

pub(super) fn change(r: Route, lifetime: Option<u32>) -> Request {
    let mut body = vec![
        V6,
        128,
        0,
        0,
        libc::RT_TABLE_MAIN,
        PROTOCOL,
        libc::RT_SCOPE_UNIVERSE,
        libc::RTN_UNICAST,
        0,
        0,
        0,
        0,
    ];
    attr(&mut body, RTA_DST, &r.peer.octets());
    attr(&mut body, RTA_OIF, &r.iface.index.to_ne_bytes());
    attr(&mut body, RTA_PRIORITY, &METRIC.to_ne_bytes());
    attr(&mut body, RTA_PREFSRC, &r.source.address.octets());
    if let Some(seconds) = lifetime {
        attr(&mut body, RTA_EXPIRES, &seconds.to_ne_bytes());
        request(
            libc::RTM_NEWROUTE,
            libc::NLM_F_ACK | libc::NLM_F_CREATE | libc::NLM_F_EXCL,
            &body,
            Expect::Ack,
        )
    } else {
        request(libc::RTM_DELROUTE, libc::NLM_F_ACK, &body, Expect::Ack)
    }
}

impl Request {
    /// A mutation needs an ACK for exactly this request. A dump is useful
    /// only once the uninterrupted sequence has reached its terminal record.
    pub(super) fn consume(
        &self,
        mut data: &[u8],
        port: u32,
        mut on_row: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<bool> {
        if data.is_empty() {
            return Err(Fault::Invalid);
        }
        while !data.is_empty() {
            if data.len() < HEADER {
                return Err(Fault::Invalid);
            }
            let len = u32n(&data[..4])? as usize;
            let kind = u16n(&data[4..6])?;
            let flags = i32::from(u16n(&data[6..8])?);
            let pid = u32n(&data[12..16])?;
            if len < HEADER
                || len > data.len()
                || u32n(&data[8..12])? != SEQ
                || (pid != 0 && pid != port)
                || flags & libc::NLM_F_DUMP_INTR != 0
            {
                return Err(Fault::Invalid);
            }
            let body = &data[HEADER..len];
            data = data.get(len.next_multiple_of(4)..).ok_or(Fault::Invalid)?;
            match self.expect {
                Expect::Ack
                    if kind == libc::NLMSG_ERROR as u16
                        && data.is_empty()
                        && body.len() >= 4 + HEADER
                        && u32n(&body[..4])? == 0
                        && body[4..4 + HEADER] == self.bytes[..HEADER] =>
                {
                    return Ok(true)
                }
                Expect::Dump(_)
                    if kind == libc::NLMSG_DONE as u16
                        && data.is_empty()
                        && body.len() >= 4
                        && u32n(&body[..4])? == 0 =>
                {
                    return Ok(true)
                }
                Expect::Dump(expected) if kind == expected && flags & libc::NLM_F_MULTI != 0 => {
                    on_row(body)?
                }
                _ => return Err(Fault::Invalid),
            }
        }
        Ok(false)
    }
}

#[derive(Default)]
pub(super) struct Selection {
    /// Interface identifiers of the link-local addresses on this device.
    /// The kernel forms its own for a raw IP device, the network's one in
    /// the alias cannot be set. Either may identify the session.
    links: [Option<[u8; 8]>; 2],
    lease: Option<Lease>,
    ambiguous: bool,
}

fn identifier(address: Ipv6Addr) -> [u8; 8] {
    let mut id = [0; 8];
    id.copy_from_slice(&address.octets()[8..]);
    id
}
impl Selection {
    pub fn inspect(&mut self, owner: &Binding, msg: &[u8]) -> Result<()> {
        if msg.len() < 8 {
            return Err(Fault::Invalid);
        }
        // Older kernels may not filter the dump. Do not read another
        // interface's address attributes in that case.
        if msg[0] != V6 || u32n(&msg[4..8])? != owner.iface.index {
            return Ok(());
        }
        let alias = owner.alias.as_ref().ok_or(Fault::Stale)?;
        let attrs = &msg[8..];
        let flags = find(attrs, IFA_FLAGS)?
            .map(u32n)
            .transpose()?
            .unwrap_or_default()
            | u32::from(msg[2]);
        if flags
            & (libc::IFA_F_TENTATIVE
                | libc::IFA_F_DADFAILED
                | libc::IFA_F_DEPRECATED
                | libc::IFA_F_OPTIMISTIC
                | libc::IFA_F_TEMPORARY)
            != 0
        {
            return Ok(());
        }
        let local = find(attrs, libc::IFA_LOCAL)?.map(ip).transpose()?;
        let addr = find(attrs, libc::IFA_ADDRESS)?.map(ip).transpose()?;
        if local.is_some() && addr.is_some() && local != addr {
            return Err(Fault::Invalid);
        }
        let address = local.or(addr).ok_or(Fault::Invalid)?;
        if msg[3] == libc::RT_SCOPE_LINK {
            match self.links.iter_mut().find(|slot| slot.is_none()) {
                Some(slot) => *slot = Some(identifier(address)),
                None => self.ambiguous = true,
            }
            return Ok(());
        }
        if msg[3] != libc::RT_SCOPE_UNIVERSE
            || msg[1] != 64
            || !unicast(address)
            || alias.peers.contains(&Some(address))
        {
            return Ok(());
        }
        let is_ra = match find(attrs, IFA_PROTO)? {
            Some(protocol) => protocol == [IFAPROT_KERNEL_RA],
            // Older target kernels do not publish address protocol. Require
            // a dynamic public parent as well as an exact alias IID match.
            None => {
                flags & (libc::IFA_F_PERMANENT | libc::IFA_F_MANAGETEMPADDR)
                    == libc::IFA_F_MANAGETEMPADDR
            }
        };
        if !is_ra {
            return Ok(());
        }
        let info = find(attrs, libc::IFA_CACHEINFO)?.ok_or(Fault::Invalid)?;
        if info.len() != 16 {
            return Err(Fault::Invalid);
        }
        let preferred = u32n(&info[..4])?;
        let valid_s = u32n(&info[4..8])?;
        if preferred < 2 || preferred > valid_s {
            return Ok(());
        }
        if self.lease.is_some() {
            // A complete dump with multiple usable addresses revokes the
            // old source. The controller may release its own confirmed
            // routes, but may not choose one of the ambiguous candidates.
            self.ambiguous = true;
            return Ok(());
        }
        self.lease = Some(Lease {
            source: Source {
                address,
                created: u32n(&info[8..12])?,
            },
            valid_s: preferred,
        });
        Ok(())
    }
    pub fn finish(self) -> Option<Lease> {
        let lease = self.lease.filter(|_| !self.ambiguous)?;
        self.links
            .contains(&Some(identifier(lease.source.address)))
            .then_some(lease)
    }
}

/// Do not infer ownership of an opaque multipath or gateway route. A
/// collision leaves both the existing entry and the default route alone.
pub(super) fn inspect_route(r: Route, msg: &[u8], seen: &mut Match) -> Result<()> {
    if msg.len() < 12 {
        return Err(Fault::Invalid);
    }
    if msg[0] != V6 || msg[1] != 128 {
        return Ok(());
    }
    let attrs = &msg[12..];
    if find(attrs, RTA_OIF)?.map(u32n).transpose()? != Some(r.iface.index) {
        return Ok(());
    }
    let table = find(attrs, RTA_TABLE)?
        .map(u32n)
        .transpose()?
        .unwrap_or(u32::from(msg[4]));
    if table != u32::from(libc::RT_TABLE_MAIN)
        || find(attrs, RTA_DST)?.map(ip).transpose()? != Some(r.peer)
    {
        return Ok(());
    }
    // Older kernels return the remaining lifetime inside rta_cacheinfo,
    // newer ones can return RTA_EXPIRES. Do not claim a permanent route.
    // Both supported ABIs express cache lifetimes in USER_HZ (100 Hz).
    let seconds = find(attrs, RTA_EXPIRES)?.map(u32n).transpose()?;
    let cache = find(attrs, RTA_CACHEINFO)?;
    let expires = (seconds.is_some() || cache.is_some())
        && seconds.is_none_or(|s| (1..=crate::MAX_ROUTE_SECONDS).contains(&s))
        && match cache {
            None => true,
            Some(c) => {
                c.len() == 32
                    && (1..=crate::MAX_ROUTE_SECONDS * 100).contains(&u32n(&c[8..12])?)
                    && u32n(&c[12..16])? == 0
            }
        };
    let mut exact = *seen == Match::Missing
        && expires
        && msg[2] == 0
        && msg[3] == 0
        && msg[5] == PROTOCOL
        && msg[6] == libc::RT_SCOPE_UNIVERSE
        && msg[7] == libc::RTN_UNICAST
        && u32n(&msg[8..12])? == 0
        && find(attrs, RTA_PRIORITY)?.map(u32n).transpose()? == Some(METRIC)
        && find(attrs, RTA_PREFSRC)?.map(ip).transpose()? == Some(r.source.address);
    // Refuse to delete a route that gained a gateway, custom metric set,
    // multipath, encapsulation or any attribute we cannot account for.
    // `find` above already verified every attribute boundary.
    let mut remaining = attrs;
    while !remaining.is_empty() {
        let len = usize::from(u16n(&remaining[..2])?);
        exact &= matches!(
            u16n(&remaining[2..4])?,
            RTA_OIF
                | RTA_DST
                | RTA_TABLE
                | RTA_PRIORITY
                | RTA_PREFSRC
                | RTA_EXPIRES
                | RTA_CACHEINFO
                | RTA_PREF
        );
        remaining = &remaining[len.next_multiple_of(4)..];
    }
    exact &= matches!(find(attrs, RTA_PREF)?, None | Some([0]));
    *seen = if exact { Match::Exact } else { Match::Foreign };
    Ok(())
}
