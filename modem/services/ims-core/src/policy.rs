use crate::sip::digits;
use crate::Error;
use std::net::Ipv6Addr;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct VoicePolicy {
    pub client: u16,
    pub server: u16,
    pub ringing: u16,
    pub ringback: u16,
    pub subscription: u32,
    pub from_profile: bool,
}

impl Default for VoicePolicy {
    fn default() -> Self {
        Self {
            client: 5061,
            server: 5062,
            ringing: 120,
            ringback: 120,
            subscription: 600_000,
            from_profile: false,
        }
    }
}

fn valid_home(home: &str) -> bool {
    matches!(home.len(), 5 | 6) && digits(home)
}

/// The owner supplies a single matching row from the public profile table.
/// A partial, non-integer or missing row is represented by None.
pub fn voice_policy(home: &str, profile: Option<[i64; 5]>) -> VoicePolicy {
    let Some([pc, ps, ring, back, sub]) = profile else {
        return VoicePolicy::default();
    };
    if !valid_home(home)
        || !(1024..=65525).contains(&pc)
        || !(1024..=65535).contains(&ps)
        || !(20..=300).contains(&ring)
        || !(20..=300).contains(&back)
        || !(60..=604800).contains(&sub)
        || pc == ps
        || pc + 10 == ps
        || [pc, pc + 10, ps].contains(&5060)
    {
        return VoicePolicy::default();
    }
    VoicePolicy {
        client: pc as u16,
        server: ps as u16,
        ringing: ring as u16,
        ringback: back as u16,
        subscription: sub as u32,
        from_profile: true,
    }
}

impl VoicePolicy {
    /// The same policy with another pair of client ports. The network keeps a
    /// connection of an earlier registration for a while under the ports it
    /// had, and does not answer a new one from there: its reply still uses
    /// the keys which are gone. The address of the phone stays the same when
    /// only the service starts again. TS 33.203 lets the phone choose them.
    pub fn moved(self, step: u64) -> Self {
        const PAIRS: u64 = 400;
        let shift = (step % PAIRS) as u16 * 20;
        let Some(client) = self.client.checked_add(shift).filter(|c| *c <= 65_525) else {
            return self;
        };
        let next = Self { client, ..self };
        match next.next_client(client) {
            Ok(_) => next,
            Err(_) => self,
        }
    }

    pub fn next_client(self, current: u16) -> Result<u16, Error> {
        let alternate = self.client.checked_add(10).ok_or(Error::InvalidPolicy)?;
        if self.client < 1024
            || self.server < 1024
            || [self.client, alternate].contains(&self.server)
            || [self.client, alternate, self.server].contains(&5060)
        {
            return Err(Error::InvalidPolicy);
        }
        Ok(if current == self.client {
            alternate
        } else {
            self.client
        })
    }
}

/// Public domain for a prefix already resolved by the dial plan.
pub fn registration_domain(home: &str) -> Result<String, Error> {
    if !valid_home(home) {
        return Err(Error::InvalidContext);
    }
    Ok(format!(
        "ims.mnc{:0>3}.mcc{}.3gppnetwork.org",
        &home[3..],
        &home[..3]
    ))
}

/// Registration eligibility from an already resolved home prefix. The
/// caller supplies the result of the prefix check, never the subscriber ID.
pub fn registered_device(
    home: &str,
    prefix_matches: bool,
    domain: &str,
    selected: Ipv6Addr,
    advertised: &[Ipv6Addr],
) -> Option<bool> {
    let expected = registration_domain(home).ok()?;
    Some(prefix_matches && expected == domain && advertised.contains(&selected))
}

/// Compare the public prefix resolved by the caller's dial plan. A public
/// network code is at most six digits. Do not pass an entire subscriber ID.
pub fn registered_network(
    home: &str,
    observed: &str,
    domain: &str,
    selected: Ipv6Addr,
    advertised: &[Ipv6Addr],
) -> Option<bool> {
    registered_device(
        home,
        valid_home(observed) && observed.starts_with(home),
        domain,
        selected,
        advertised,
    )
}

/// The first alias field is local. Accept at most the two distinct unscoped
/// IPv6 P-CSCF slots and keep their original order.
pub fn advertised_proxies(alias: &str) -> Vec<Ipv6Addr> {
    let mut fields = alias.split_whitespace();
    let (Some(_), Some(first), Some(second), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Vec::new();
    };
    let mut peers = Vec::new();
    for field in [first, second] {
        let Ok(peer) = field.parse::<Ipv6Addr>() else {
            continue;
        };
        if crate::address::usable(peer) && peer.to_ipv4_mapped().is_none() && !peers.contains(&peer)
        {
            peers.push(peer);
        }
    }
    peers
}

/// The LTE report has a fixed layout. A different radio report is not evidence
/// for the current access network. Never retain or log the returned value.
pub fn pani_from_network_info(data: &[u8]) -> Option<String> {
    if data.len() != 37 || data[0] != 1 {
        return None;
    }
    let duplex = match data[7] {
        0x21 => "FDD",
        0x23 => "TDD",
        _ => return None,
    };
    let end = if matches!(data[6], 0xff | b'#') { 6 } else { 7 };
    let plmn = std::str::from_utf8(&data[1..end]).ok()?;
    let tac = u16::from_le_bytes([data[8], data[9]]);
    let eci = u32::from_le_bytes(data[12..16].try_into().ok()?);
    if !digits(plmn)
        || plmn.starts_with("000")
        || matches!(tac, 0 | 0xfffe | 0xffff)
        || !(1..(1 << 28)).contains(&eci)
    {
        return None;
    }
    Some(format!(
        "3GPP-E-UTRAN-{duplex};utran-cell-id-3gpp={plmn}{tac:04X}{eci:07X}"
    ))
}

/// One uncorrelated read at a time per lane. A late reply drains its prior
/// watermark only. Never let a timeout trigger another outstanding request.
#[derive(Default)]
pub struct AccessObservation {
    pending: Option<(u64, u64)>,
}

impl AccessObservation {
    pub fn begin(&mut self, lte: bool, watermark: u64, now_ns: u64) -> Result<(), Error> {
        if !lte {
            return Err(Error::InvalidContext);
        }
        if self.pending.is_some() {
            return Err(Error::Busy);
        }
        self.pending = Some((
            watermark,
            now_ns.checked_add(250_000_000).ok_or(Error::Overflow)?,
        ));
        Ok(())
    }

    pub fn observe(
        &mut self,
        lte: bool,
        sequence: u64,
        now_ns: u64,
        data: &[u8],
    ) -> Option<String> {
        let (mark, end) = self.pending?;
        if sequence <= mark || now_ns < end - 250_000_000 {
            return None;
        }
        self.pending = None;
        if !lte || now_ns >= end {
            return None;
        }
        pani_from_network_info(data)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.pending.map(|(_, end)| end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restarted_line_leaves_the_ports_of_its_last_registration() {
        let base = VoicePolicy::default();
        assert_eq!(base.moved(0), base);
        let mut seen = std::collections::BTreeSet::new();
        for step in 0..400 {
            let moved = base.moved(step);
            assert_eq!((moved.server, moved.ringing), (base.server, base.ringing));
            // Both ports of the pair are new, and neither is a server port.
            let other = moved.next_client(moved.client).unwrap();
            assert_eq!(moved.next_client(other), Ok(moved.client));
            assert!(seen.insert(moved.client) && seen.insert(other));
        }
        // A profile whose ports leave no room, or meet its server port, stays.
        for (client, server) in [(65_525, 6000), (5061, 5081), (5040, 6000)] {
            let tight = VoicePolicy {
                client,
                server,
                ..base
            };
            for step in 0..400 {
                let moved = tight.moved(step);
                assert!(moved.next_client(moved.client).is_ok());
            }
        }
    }
}
