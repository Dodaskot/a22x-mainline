//! One address type for both IP versions. Everywhere inside the service an
//! IPv4 address has its mapped form ::ffff:a.b.c.d (RFC 4291 §2.5.5.2). Only
//! what leaves or enters the phone knows the real one: SIP and SDP here, the
//! sockets and the modem commands at their own places.
//!
//! Crates without a dependency on this one include the file by its path.
use std::net::{Ipv4Addr, Ipv6Addr};

pub fn ipv4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    ip.to_ipv4_mapped()
}

/// The host of a SIP URI or Via: [2001:db8::1] or 192.0.2.1.
pub fn host(ip: Ipv6Addr) -> String {
    ipv4(ip).map_or_else(|| format!("[{ip}]"), |v4| v4.to_string())
}

/// Address type and address of SDP: IP6 2001:db8::1 or IP4 192.0.2.1.
pub fn sdp(ip: Ipv6Addr) -> String {
    ipv4(ip).map_or_else(|| format!("IP6 {ip}"), |v4| format!("IP4 {v4}"))
}

/// The reverse of host(). A mapped address in brackets is nobody's spelling.
pub fn from_host(text: &str) -> Option<Ipv6Addr> {
    match text.strip_prefix('[') {
        Some(rest) => {
            let ip = rest.strip_suffix(']')?.parse().ok()?;
            ipv4(ip).is_none().then_some(ip)
        }
        None => Some(text.parse::<Ipv4Addr>().ok()?.to_ipv6_mapped()),
    }
}

/// The reverse of sdp(), up to the first word behind the address. IPv4 only
/// if a peer can be reached there: 0.0.0.0 is the old way to say hold.
pub fn from_sdp(text: &str) -> Option<Ipv6Addr> {
    if let Some(rest) = text.strip_prefix("IP6 ") {
        let ip = rest.split(char::is_whitespace).next()?.parse().ok()?;
        return ipv4(ip).is_none().then_some(ip);
    }
    let rest = text.strip_prefix("IP4 ")?;
    let ip: Ipv4Addr = rest.split(char::is_whitespace).next()?.parse().ok()?;
    Some(ip.to_ipv6_mapped()).filter(|ip| usable(*ip))
}

/// An address which one side of a connection can have.
pub fn usable(ip: Ipv6Addr) -> bool {
    match ipv4(ip) {
        Some(v4) => {
            !(v4.octets()[0] == 0 || v4.is_loopback() || v4.is_multicast() || v4.is_broadcast())
        }
        None => !(ip.is_unspecified() || ip.is_loopback() || ip.is_multicast()),
    }
}

/// Both ends of a connection have the same IP version.
pub fn same_version(a: Ipv6Addr, b: Ipv6Addr) -> bool {
    ipv4(a).is_some() == ipv4(b).is_some()
}

/// The metric of the host routes on one IMS interface. Two cards of the same
/// network can get the same proxy, two operators can use the same private
/// address. The kernel refuses a second route for a destination and metric,
/// on whatever interface it is.
pub fn route_metric(index: u32) -> u32 {
    42_424 + (index & 0xffff)
}

/// The alias which the driver gives to an IMS interface with IPv4 alone. It
/// has no link-local address and no router. The session names its own
/// address, and a22x-ims-net puts it on the link:
/// "v4=192.0.2.1 pcscf4=198.51.100.1,198.51.100.2".
pub fn v4_session(text: &str) -> Option<(Ipv6Addr, Vec<Ipv6Addr>)> {
    let ip = |s: &str| {
        let ip = s.parse::<Ipv4Addr>().ok()?;
        (ip.to_string() == s).then(|| ip.to_ipv6_mapped())
    };
    let (own, proxies) = text.strip_prefix("v4=")?.split_once(" pcscf4=")?;
    let own = ip(own).filter(|ip| usable(*ip))?;
    let mut peers = Vec::new();
    for proxy in proxies.split(',') {
        let proxy = ip(proxy)?;
        // The driver leaves a slot without a proxy at 0.0.0.0.
        if proxy.to_ipv4_mapped() == Some(Ipv4Addr::UNSPECIFIED) {
            continue;
        }
        if !usable(proxy) || proxy == own {
            return None;
        }
        if !peers.contains(&proxy) {
            peers.push(proxy);
        }
    }
    peers.truncate(2);
    (!peers.is_empty()).then_some((own, peers))
}
