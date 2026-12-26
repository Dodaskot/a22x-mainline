// SPDX-License-Identifier: GPL-2.0-or-later
//! Minimal native-endian Linux rtnetlink codec. Every request is scoped to
//! an interface index; no packet socket, resolver or external process.
use crate::{
    address::{ipv4, route_metric},
    unicast, Binding, Fault, Lease, Match, Result, Route, Source,
};
use std::net::Ipv6Addr;

#[cfg(test)]
mod tests;

const V6: u8 = libc::AF_INET6 as u8;
const V4: u8 = libc::AF_INET as u8;
const SEQ: u32 = 1; // Each exchange has its own unicast socket.
const HEADER: usize = 16;
// Private discriminator in addition to the exact /128, output, preferred
// source and in-process ownership record. Never adopt a pre-existing route.
const PROTOCOL: u8 = 240;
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
    if let Ok(v4) = <[u8; 4]>::try_from(bytes) {
        return Ok(std::net::Ipv4Addr::from(v4).to_ipv6_mapped());
    }
    Ok(Ipv6Addr::from(
        <[u8; 16]>::try_from(bytes).map_err(|_| Fault::Invalid)?,
    ))
}
/// Family, bytes and host prefix of an address on the wire of netlink.
fn plain(ip: Ipv6Addr) -> (u8, Vec<u8>, u8) {
    match ipv4(ip) {
        Some(v4) => (V4, v4.octets().to_vec(), 32),
        None => (V6, ip.octets().to_vec(), 128),
    }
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
    dump_addresses(index, V6)
}

pub(super) fn v4_addresses(index: u32) -> Request {
    dump_addresses(index, V4)
}

/// Add or delete the address of an IPv4 session, with our private mark.
pub(super) fn v4_address(index: u32, own: Ipv6Addr, present: bool) -> Request {
    let (family, octets, bits) = plain(own);
    let mut body = vec![family, bits, 0, libc::RT_SCOPE_UNIVERSE];
    body.extend_from_slice(&index.to_ne_bytes());
    attr(&mut body, libc::IFA_LOCAL, &octets);
    attr(&mut body, libc::IFA_ADDRESS, &octets);
    if !present {
        return request(libc::RTM_DELADDR, libc::NLM_F_ACK, &body, Expect::Ack);
    }
    attr(&mut body, IFA_PROTO, &[PROTOCOL]);
    let flags = libc::NLM_F_ACK | libc::NLM_F_CREATE | libc::NLM_F_EXCL;
    request(libc::RTM_NEWADDR, flags, &body, Expect::Ack)
}

/// The address of an earlier session of ours. Two of them are nobody's work.
pub(super) fn inspect_v4_leftover(
    index: u32,
    own: Ipv6Addr,
    msg: &[u8],
    old: &mut Option<Ipv6Addr>,
) -> Result<()> {
    let mut seen = Match::Missing;
    if msg.len() < 8 || msg[0] != V4 || u32n(&msg[4..8])? != index {
        return Ok(());
    }
    let address = find(&msg[8..], libc::IFA_LOCAL)?.map(ip).transpose()?;
    let address = address.ok_or(Fault::Invalid)?;
    inspect_v4_address(index, address, msg, &mut seen)?;
    if matches!(seen, Match::Exact(_)) && address != own && old.replace(address).is_some() {
        return Err(Fault::Busy);
    }
    Ok(())
}

/// Any other IPv4 address on this link is not ours to judge.
pub(super) fn inspect_v4_address(
    index: u32,
    own: Ipv6Addr,
    msg: &[u8],
    seen: &mut Match,
) -> Result<()> {
    if msg.len() < 8 {
        return Err(Fault::Invalid);
    }
    if msg[0] != V4 || u32n(&msg[4..8])? != index {
        return Ok(());
    }
    let attrs = &msg[8..];
    let exact = *seen == Match::Missing
        && msg[1] == 32
        && find(attrs, libc::IFA_LOCAL)?.map(ip).transpose()? == Some(own)
        && find(attrs, IFA_PROTO)? == Some(&[PROTOCOL][..]);
    *seen = if exact {
        Match::Exact(u32::MAX)
    } else {
        Match::Foreign
    };
    Ok(())
}

fn dump_addresses(index: u32, family: u8) -> Request {
    let mut body = [0; 8];
    body[0] = family;
    body[4..8].copy_from_slice(&index.to_ne_bytes());
    request(
        libc::RTM_GETADDR,
        libc::NLM_F_DUMP,
        &body,
        Expect::Dump(libc::RTM_NEWADDR),
    )
}

pub(super) fn routes(index: u32, peer: Ipv6Addr) -> Request {
    let mut body = vec![0; 12];
    body[0] = plain(peer).0;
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
    route_request(r, lifetime, libc::NLM_F_CREATE | libc::NLM_F_EXCL)
}

/// Renew the lifetime of an existing, already verified route in place.
/// NLM_F_REPLACE without NLM_F_CREATE: the kernel refuses with ENOENT
/// instead of creating a route that has lapsed in the meantime, and the
/// one entry for this destination and metric never disappears in between.
pub(super) fn refresh(r: Route, seconds: u32) -> Request {
    route_request(r, Some(seconds), libc::NLM_F_REPLACE)
}

fn metric(r: Route) -> u32 {
    route_metric(r.iface.index)
}

/// A destination on the link itself. IPv6 does not tell the two apart.
fn scope(family: u8) -> u8 {
    if family == V4 {
        libc::RT_SCOPE_LINK
    } else {
        libc::RT_SCOPE_UNIVERSE
    }
}

fn route_request(r: Route, lifetime: Option<u32>, create: i32) -> Request {
    let (family, peer, bits) = plain(r.peer);
    let mut body = vec![
        family,
        bits,
        0,
        0,
        libc::RT_TABLE_MAIN,
        PROTOCOL,
        scope(family),
        libc::RTN_UNICAST,
        0,
        0,
        0,
        0,
    ];
    attr(&mut body, RTA_DST, &peer);
    attr(&mut body, RTA_OIF, &r.iface.index.to_ne_bytes());
    attr(&mut body, RTA_PRIORITY, &metric(r).to_ne_bytes());
    attr(&mut body, RTA_PREFSRC, &plain(r.source.address).1);
    if let Some(seconds) = lifetime {
        if family == V6 {
            attr(&mut body, RTA_EXPIRES, &seconds.to_ne_bytes());
        }
        request(
            libc::RTM_NEWROUTE,
            libc::NLM_F_ACK | create,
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
    pub(super) multiple: bool,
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
            self.multiple = true;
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

/// Count the addresses of this interface for the journal.
pub(super) fn count(index: u32, msg: &[u8], facts: &mut crate::Facts) -> Result<()> {
    if msg.len() < 8 {
        return Err(Fault::Invalid);
    }
    if msg[0] != V6 || u32n(&msg[4..8])? != index {
        return Ok(());
    }
    let flags = find(&msg[8..], IFA_FLAGS)?
        .map(u32n)
        .transpose()?
        .unwrap_or_default()
        | u32::from(msg[2]);
    let counter = if msg[3] == libc::RT_SCOPE_LINK {
        &mut facts.local
    } else {
        &mut facts.global
    };
    *counter = counter.saturating_add(1);
    if msg[3] != libc::RT_SCOPE_LINK
        && flags
            & (libc::IFA_F_TENTATIVE
                | libc::IFA_F_DADFAILED
                | libc::IFA_F_DEPRECATED
                | libc::IFA_F_TEMPORARY)
            != 0
    {
        facts.unusable = facts.unusable.saturating_add(1);
    }
    Ok(())
}

/// Do not infer ownership of an opaque multipath or gateway route. A
/// collision leaves both the existing entry and the default route alone.
pub(super) fn inspect_route(r: Route, msg: &[u8], seen: &mut Match) -> Result<()> {
    if msg.len() < 12 {
        return Err(Fault::Invalid);
    }
    let (family, _, bits) = plain(r.peer);
    if msg[0] != family || msg[1] != bits {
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
    let forever = family == V4 && seconds.is_none() && cache.is_none();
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
    // Remaining lifetime in whole seconds, rounded up.
    let left = match (seconds, cache) {
        _ if forever => u32::MAX,
        (Some(s), _) => s,
        (None, Some(c)) if c.len() == 32 => u32n(&c[8..12])?.div_ceil(100),
        _ => 0,
    };
    let mut exact = *seen == Match::Missing
        && (expires || forever)
        && msg[2] == 0
        && msg[3] == 0
        && msg[5] == PROTOCOL
        && msg[6] == scope(family)
        && msg[7] == libc::RTN_UNICAST
        && u32n(&msg[8..12])? == 0
        && find(attrs, RTA_PRIORITY)?.map(u32n).transpose()? == Some(metric(r));
    let source = find(attrs, RTA_PREFSRC)?.map(ip).transpose()?;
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
    *seen = match source {
        Some(address) if exact && address == r.source.address => Match::Exact(left),
        // The kernel keeps a route whose preferred source address goes away
        // and only clears that field.
        None if exact => Match::Orphan,
        _ => Match::Foreign,
    };
    Ok(())
}

/// A CID transition requires the complete, exact observed topology. In
/// particular do not ignore temporary children of an address the kernel
/// might otherwise remove together with its parent.
impl crate::cid3::Addresses {
    pub fn read(&mut self, owner: &Binding, row: &[u8]) -> Result<()> {
        if row.len() < 8 {
            return Err(Fault::Invalid);
        }
        if row[0] != V6 || u32n(&row[4..8])? != owner.iface.index {
            return Ok(());
        }
        let attrs = &row[8..];
        let field = |tag| find(attrs, tag)?.ok_or(Fault::Invalid);
        let address = ip(field(libc::IFA_ADDRESS)?)?;
        let flags = u32n(field(IFA_FLAGS)?)?;
        let proto = field(IFA_PROTO)?;
        let cache = field(libc::IFA_CACHEINFO)?;
        if row[1] != 64
            || row[2] != flags as u8
            || cache.len() != 16
            || cache[..8] != [0xff; 8]
            || find(attrs, libc::IFA_LOCAL)?
                .map(ip)
                .transpose()?
                .is_some_and(|p| p != address)
            || owner
                .alias
                .as_ref()
                .ok_or(Fault::Stale)?
                .peers
                .contains(&Some(address))
        {
            return Err(Fault::Invalid);
        }
        let lease = crate::cid3::Address {
            source: Source {
                address,
                created: u32n(&cache[8..12])?,
            },
            updated: u32n(&cache[12..])?,
        };
        match row[3] {
            libc::RT_SCOPE_LINK
                if address.is_unicast_link_local()
                    && flags == libc::IFA_F_PERMANENT
                    && proto == [3]
                    && self.local.is_none() =>
            {
                self.local = Some(lease)
            }
            libc::RT_SCOPE_UNIVERSE
                if unicast(address)
                    && flags == libc::IFA_F_MANAGETEMPADDR
                    && proto == [IFAPROT_KERNEL_RA] =>
            {
                *self
                    .global
                    .iter_mut()
                    .find(|v| v.is_none())
                    .ok_or(Fault::Invalid)? = Some(lease);
            }
            _ => return Err(Fault::Invalid),
        }
        Ok(())
    }
}

pub(super) fn retire(index: u32, old: Source) -> Request {
    let mut body = vec![V6, 64, 0, libc::RT_SCOPE_UNIVERSE];
    body.extend_from_slice(&index.to_ne_bytes());
    attr(&mut body, libc::IFA_ADDRESS, &old.address.octets());
    request(libc::RTM_DELADDR, libc::NLM_F_ACK, &body, Expect::Ack)
}
