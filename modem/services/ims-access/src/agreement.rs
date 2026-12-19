// SPDX-License-Identifier: GPL-2.0-or-later
//! Security mechanism agreement (RFC 3329, TS 33.203 §7).
use crate::{esp::Integrity, Error, Result};
use a22x_ims_core as sip;

/// Our offer. The stock RIL and ims.py advertise exactly this one mechanism.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Client {
    pub(crate) spi_c: u32,
    pub(crate) spi_s: u32,
    pub(crate) port_c: u16,
    pub(crate) port_s: u16,
}

impl Client {
    pub(crate) fn header(&self) -> String {
        format!(
            "ipsec-3gpp;alg=hmac-sha-1-96;ealg=null;spi-c={};spi-s={};port-c={};port-s={}",
            self.spi_c, self.spi_s, self.port_c, self.port_s
        )
    }
}

pub(crate) struct Server {
    pub(crate) integrity: Integrity,
    pub(crate) spi_c: u32,
    pub(crate) spi_s: u32,
    pub(crate) port_c: u16,
    pub(crate) port_s: u16,
}

impl Server {
    /// Take the usable mechanism with the highest preference, the first one
    /// on a tie. Encryption was never offered, so it is never accepted.
    pub(crate) fn parse(list: &str) -> Result<Self> {
        let mut best: Option<(u16, Self)> = None;
        for item in list.split(',') {
            let Some((q, server)) = mechanism(item) else {
                continue;
            };
            if best.as_ref().is_none_or(|(old, _)| q > *old) {
                best = Some((q, server));
            }
        }
        best.map(|(_, server)| server).ok_or(Error::Agreement)
    }
}

fn quality(value: &str) -> Option<u16> {
    let (whole, part) = value.split_once('.').unwrap_or((value, ""));
    if part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let part = format!("{part:0<3}").parse::<u16>().ok()?;
    match whole {
        "0" => Some(part),
        "1" if part == 0 => Some(1000),
        _ => None,
    }
}

fn mechanism(item: &str) -> Option<(u16, Server)> {
    let mut fields = item.split(';').map(str::trim);
    if !fields.next()?.eq_ignore_ascii_case("ipsec-3gpp") {
        return None;
    }
    let (mut q, mut integrity) = (1000, Integrity::Sha1);
    let (mut spi, mut port) = ([0u32; 2], [0u16; 2]);
    for field in fields {
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
        let number = || (!value.starts_with('+')).then(|| value.parse::<u32>().ok())?;
        match key.as_str() {
            "q" => q = quality(value)?,
            "alg" => {
                integrity = match value.to_ascii_lowercase().as_str() {
                    "hmac-sha-1-96" => Integrity::Sha1,
                    "hmac-md5-96" => Integrity::Md5,
                    _ => return None,
                }
            }
            "ealg" if !value.eq_ignore_ascii_case("null") => return None,
            "prot" if !value.eq_ignore_ascii_case("esp") => return None,
            "mod" if !value.eq_ignore_ascii_case("trans") => return None,
            "spi-c" => spi[0] = number()?,
            "spi-s" => spi[1] = number()?,
            "port-c" => port[0] = u16::try_from(number()?).ok()?,
            "port-s" => port[1] = u16::try_from(number()?).ok()?,
            _ => {}
        }
    }
    // SPI values up to 255 are reserved (RFC 4303 §2.1).
    if spi.iter().any(|&s| s < 256) || port.contains(&0) {
        return None;
    }
    Some((
        q,
        Server {
            integrity,
            spi_c: spi[0],
            spi_s: spi[1],
            port_c: port[0],
            port_s: port[1],
        },
    ))
}

/// The complete list is returned to the network in Security-Verify.
pub(crate) fn server_list(challenge: &str) -> Result<String> {
    let mut list = String::new();
    for value in sip::headers(challenge, "Security-Server") {
        if !list.is_empty() {
            list.push_str(", ");
        }
        list.push_str(value);
    }
    let clean = |c: char| c == ' ' || c.is_ascii_graphic();
    if list.is_empty() || list.len() > 2048 || !list.chars().all(clean) {
        return Err(Error::Agreement);
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str =
        "ipsec-3gpp;q=0.1;alg=hmac-sha-1-96;ealg=null;spi-c=4096;spi-s=4097;port-c=9950;port-s=9900";

    #[test]
    fn offer_is_the_stock_line() {
        let c = Client {
            spi_c: 65536,
            spi_s: 70000,
            port_c: 5061,
            port_s: 5062,
        };
        assert_eq!(
            c.header(),
            "ipsec-3gpp;alg=hmac-sha-1-96;ealg=null;spi-c=65536;spi-s=70000;port-c=5061;port-s=5062"
        );
    }

    #[test]
    fn preference_and_unsupported_mechanisms() {
        let s = Server::parse(ONE).unwrap();
        assert_eq!((s.spi_c, s.spi_s), (4096, 4097));
        assert_eq!((s.port_c, s.port_s), (9950, 9900));
        assert_eq!(s.integrity, Integrity::Sha1);
        let md5 = ONE
            .replace("q=0.1", "q=0.9")
            .replace("sha-1", "md5")
            .replace("4096", "5000");
        let aes = ONE
            .replace("q=0.1", "q=1.0")
            .replace("ealg=null", "ealg=aes-cbc");
        let list = format!("tls;q=1, {aes} , {ONE},{md5}");
        let s = Server::parse(&list).unwrap();
        assert_eq!((s.integrity, s.spi_c), (Integrity::Md5, 5000));
        let tie = format!("{ONE},{}", ONE.replace("4096", "5000"));
        assert_eq!(Server::parse(&tie).unwrap().spi_c, 4096);
        for bad in [
            "",
            "ipsec-3gpp",
            "tls;q=1",
            &aes,
            &ONE.replace("4096", "255"),
            &ONE.replace("4096", "4294967296"),
            &ONE.replace("9900", "65536"),
            &ONE.replace("9900", "+9900"),
            &ONE.replace("q=0.1", "q=2"),
            &ONE.replace("q=0.1", "q=0.1234"),
        ] {
            assert!(Server::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn verify_repeats_every_server_header() {
        let text =
            format!("SIP/2.0 401 U\r\nSecurity-Server: {ONE}\r\nsecurity-server: tls;q=0\r\n\r\n");
        assert_eq!(server_list(&text).unwrap(), format!("{ONE}, tls;q=0"));
        assert!(server_list("SIP/2.0 401 U\r\n\r\n").is_err());
        assert!(server_list("SIP/2.0 401 U\r\nSecurity-Server: \u{e9}\r\n\r\n").is_err());
    }
}
