use crate::{Error, Family, INTERFACE};
use std::net::{Ipv4Addr, Ipv6Addr};

pub const MTU: u32 = 1400;
pub const IP_METHOD_NONE: u32 = 0;
pub const IP_METHOD_STATIC: u32 = 2;
pub const V6_GATEWAY: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1);

/// One or two distinct, usable IPv6 resolvers. No resolver is built in.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub struct Dns64([Option<Ipv6Addr>; 2]);

impl Dns64 {
    /// The caller validates the file type and read boundary. An invalid optional
    /// value disables the entire fallback, including any valid first line.
    pub fn parse(bytes: &[u8]) -> Self {
        Self::checked(bytes).unwrap_or_default()
    }

    fn checked(bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() || bytes.len() > 82 {
            return None;
        }
        let text = std::str::from_utf8(bytes).ok()?;
        let mut result = Self::default();
        for (i, line) in text.lines().enumerate() {
            if !(2..=39).contains(&line.len())
                || !line.bytes().all(|c| c == b':' || c.is_ascii_hexdigit())
            {
                return None;
            }
            let ip = line.parse::<Ipv6Addr>().ok()?;
            if ip.is_unspecified()
                || ip.is_loopback()
                || ip.is_multicast()
                || ip.is_unicast_link_local()
                || ip.to_ipv4_mapped().is_some()
                || result.0.contains(&Some(ip))
            {
                return None;
            }
            *result.0.get_mut(i)? = Some(ip);
        }
        Some(result)
    }

    pub fn servers(&self) -> impl Iterator<Item = Ipv6Addr> + '_ {
        self.0.iter().flatten().copied()
    }
}

/// A fast IPv4 establishment can leave the preceding session's IPv6 address
/// in the alias. Only two identical, validated observations suppress it.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct FastV4Epoch([u32; 7]);

impl FastV4Epoch {
    pub fn parse(row: &str, monotonic_ms: u64) -> Option<Self> {
        if !row.ends_with('\n') || monotonic_ms > u64::from(u32::MAX) {
            return None;
        }
        let mut seen = std::collections::BTreeSet::new();
        let fields = ["t_first", "t_def", "t_act", "t_cfg", "t_rs", "t_ra", "t_up"];
        let mut stamps = [0; 7];
        let mut flags = 0;
        for pair in row.split_ascii_whitespace() {
            let (key, value) = pair.split_once('=')?;
            if !seen.insert(key) {
                return None;
            }
            match (key, value) {
                ("pdn", "5") => flags |= 1,
                ("stop", "0") => flags |= 2,
                ("error", "0") => flags |= 4,
                ("blocked", "0") => flags |= 8,
                _ => {
                    if let Some(i) = fields.iter().position(|k| *k == key) {
                        if !value.bytes().all(|c| c.is_ascii_digit()) {
                            return None;
                        }
                        stamps[i] = value.parse().ok()?;
                    }
                }
            }
        }
        let [first, define, act, cfg, rs, ra, up] = stamps;
        (flags == 15
            && first > 0
            && rs.min(ra) > 0
            && rs.max(ra) < define
            && define < act
            && act < cfg
            && cfg < up
            && up - cfg < 8000
            && u64::from(first) + u64::from(up) + 2 < monotonic_ms)
            .then_some(Self(stamps))
    }
}

/// Keep the *complete* session for change detection even when only one
/// family was requested. No Debug implementation for address-bearing values.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub struct Session {
    pub ipv4: Option<Ipv4Addr>,
    pub ipv6: Option<Ipv6Addr>,
    pub dns4: [Option<Ipv4Addr>; 3],
}

impl Session {
    pub fn parse(alias: &str) -> Result<Self, Error> {
        Self::from_alias(alias, None, None)
    }

    pub fn from_alias(
        alias: &str,
        before: Option<FastV4Epoch>,
        after: Option<FastV4Epoch>,
    ) -> Result<Self, Error> {
        let mut result = Self::default();
        let mut words = alias.split_ascii_whitespace();
        words.next();
        if let Some(v6) = words.next().filter(|s| *s != "::") {
            result.ipv6 = Some(v6.parse().map_err(|_| Error::InvalidArgs)?);
        }
        let mut exact = words.clone();
        let fast = before.is_some()
            && before == after
            && exact.next().is_some_and(|s| s.starts_with("v4="))
            && exact.next().is_some_and(|s| s.starts_with("dns4="))
            && exact.next().is_none();
        let mut v4 = None;
        let mut dns4 = None;
        for word in words {
            if let Some(value) = word.strip_prefix("v4=") {
                if v4.replace(value).is_some() {
                    return Err(Error::InvalidArgs);
                }
            } else if let Some(value) = word.strip_prefix("dns4=") {
                if dns4.replace(value).is_some() {
                    return Err(Error::InvalidArgs);
                }
            }
        }
        if let Some(ip) = v4.filter(|s| *s != "0.0.0.0") {
            result.ipv4 = Some(ip.parse().map_err(|_| Error::InvalidArgs)?);
            if fast {
                result.ipv6 = None;
            }
            for (i, entry) in dns4
                .unwrap_or_default()
                .split(',')
                .filter(|s| !s.is_empty() && *s != "0.0.0.0")
                .enumerate()
            {
                *result.dns4.get_mut(i).ok_or(Error::TooMany)? =
                    Some(entry.parse().map_err(|_| Error::InvalidArgs)?);
            }
        }
        result.validate()?;
        Ok(result)
    }

    fn validate(self) -> Result<(), Error> {
        if self.ipv4.is_some_and(|ip| ip.is_unspecified())
            || self.ipv6.is_some_and(|ip| ip.is_unspecified())
            || self.dns4.iter().flatten().any(|ip| ip.is_unspecified())
            || (self.ipv4.is_none() && self.dns4.iter().any(Option::is_some))
        {
            return Err(Error::InvalidArgs);
        }
        Ok(())
    }

    pub fn family(self) -> Option<Family> {
        match (self.ipv4, self.ipv6) {
            (Some(_), Some(_)) => Some(Family::Dual),
            (Some(_), None) => Some(Family::Ipv4),
            (None, Some(_)) => Some(Family::Ipv6),
            (None, None) => None,
        }
    }
}

pub fn select_family(
    session: Session,
    requested: Option<Family>,
    existing: Option<Family>,
) -> Result<Family, Error> {
    session.validate()?;
    let actual = session.family().ok_or(Error::WrongState)?;
    let choice = requested.or(existing).unwrap_or(actual);
    if existing.is_some_and(|current| choice != current)
        || (actual != Family::Dual && choice != actual)
    {
        return Err(Error::WrongState);
    }
    Ok(choice)
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct StaticIp<A, const N: usize> {
    pub address: A,
    pub prefix: u32,
    pub gateway: Option<A>,
    pub mtu: u32,
    pub dns: [Option<A>; N],
}

/// An absent family is exactly {method: 0}. A present one has method 2.
/// The disconnected default has no "ip-type" and no residual link fields.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub struct Config {
    pub interface: &'static str,
    pub family: Option<Family>,
    pub ipv4: Option<StaticIp<Ipv4Addr, 3>>,
    pub ipv6: Option<StaticIp<Ipv6Addr, 2>>,
}

impl Config {
    pub fn connected(&self) -> bool {
        self.family.is_some()
    }
}

pub fn bearer_config(session: Session, dns64: Dns64, family: Family) -> Result<Config, Error> {
    select_family(session, Some(family), None)?;
    let ipv4 = session
        .ipv4
        .filter(|_| family != Family::Ipv6)
        .map(|address| StaticIp {
            address,
            prefix: 32,
            gateway: None,
            mtu: MTU,
            dns: session.dns4,
        });
    let ipv6 = session
        .ipv6
        .filter(|_| family != Family::Ipv4)
        .map(|address| StaticIp {
            address,
            prefix: 64,
            gateway: Some(V6_GATEWAY),
            mtu: MTU,
            // With IPv4 in use its resolvers serve both. A caller that took
            // IPv6 alone out of a dual session has no other resolver.
            dns: if ipv4.is_some() { [None; 2] } else { dns64.0 },
        });
    Ok(Config {
        interface: INTERFACE,
        family: Some(family),
        ipv4,
        ipv6,
    })
}
