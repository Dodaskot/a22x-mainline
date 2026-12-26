// SPDX-License-Identifier: GPL-2.0-or-later
//! Security mechanism agreement (RFC 3329, TS 33.203 §7).
use crate::{esp::Integrity, Error, Result};
use a22x_ims_core as sip;

/// RFC 3261 §19.1.2, the port of SIP without protection.
pub(crate) const SIP: u16 = 5060;

/// What a registration offers. The operator's profile says so beforehand; no
/// answer of a network ever weakens it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Security {
    /// The associations of TS 33.203. Without them SIP is plain, as in the
    /// networks which do not use the agreement at all.
    pub ipsec: bool,
    /// Offer HMAC-MD5-96 next to HMAC-SHA-1-96 (TS 33.203 annex H has both).
    /// Some operators know no other one.
    pub md5: bool,
    /// ESP without encryption, as nearly every network has it.
    pub null: bool,
    /// ESP with AES-CBC.
    pub aes: bool,
}

impl Default for Security {
    fn default() -> Self {
        Self {
            ipsec: true,
            md5: false,
            null: true,
            aes: false,
        }
    }
}

/// Where a registration without associations has its agreement. It is only
/// for the dispatcher, whose requests always name one, and never sent.
pub(crate) const UNSECURED: &str = "none";

/// The message without the headers of the agreement and its option tag. None
/// if it has none of them.
pub(crate) fn without_agreement(message: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(message).ok()?;
    let (head, body) = text.split_once("\r\n\r\n")?;
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    for line in head.split("\r\n") {
        let (name, value) = line.split_once(':').unwrap_or((line, ""));
        let is = |other: &str| name.trim_end().eq_ignore_ascii_case(other);
        if is("Security-Client") || is("Security-Verify") {
            changed = true;
            continue;
        }
        if is("Require") || is("Proxy-Require") || is("Supported") {
            let tags = || value.split(',').map(str::trim);
            let agreement = |tag: &str| tag.eq_ignore_ascii_case("sec-agree");
            if tags().any(agreement) {
                changed = true;
                let rest: Vec<_> = tags().filter(|tag| !agreement(tag)).collect();
                if !rest.is_empty() {
                    out.push_str(&format!("{name}: {}\r\n", rest.join(",")));
                }
                continue;
            }
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    out.push_str(body);
    changed.then(|| out.into_bytes())
}

/// Our offer: one association, for which the network chooses the algorithm.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Client {
    pub(crate) spi_c: u32,
    pub(crate) spi_s: u32,
    pub(crate) port_c: u16,
    pub(crate) port_s: u16,
    pub(crate) offer: Security,
}

impl Client {
    pub(crate) fn header(&self) -> String {
        let mut out = Vec::new();
        let ciphers = [("null", self.offer.null), ("aes-cbc", self.offer.aes)];
        for (ealg, _) in ciphers.iter().filter(|c| c.1) {
            for (alg, _) in [("hmac-sha-1-96", true), ("hmac-md5-96", self.offer.md5)]
                .iter()
                .filter(|a| a.1)
            {
                out.push(format!(
                    "ipsec-3gpp;alg={alg};ealg={ealg};spi-c={};spi-s={};port-c={};port-s={}",
                    self.spi_c, self.spi_s, self.port_c, self.port_s
                ));
            }
        }
        out.join(", ")
    }
}

pub(crate) struct Server {
    pub(crate) integrity: Integrity,
    /// AES-CBC. Otherwise there is no encryption.
    pub(crate) aes: bool,
    pub(crate) spi_c: u32,
    pub(crate) spi_s: u32,
    pub(crate) port_c: u16,
    pub(crate) port_s: u16,
}

impl Server {
    /// The far end of a registration without associations: the usual port.
    pub(crate) fn plain() -> Self {
        Self {
            integrity: Integrity::Sha1,
            aes: false,
            spi_c: 0,
            spi_s: 0,
            port_c: SIP,
            port_s: SIP,
        }
    }

    /// Take the usable mechanism with the highest preference, the first one
    /// on a tie. A cipher which was not offered is never accepted, and none
    /// at all is not either.
    pub(crate) fn parse(list: &str, offer: Security) -> Result<Self> {
        let mut best: Option<(u16, Self)> = None;
        for item in list.split(',') {
            let Some((q, server)) = mechanism(item) else {
                continue;
            };
            if !(if server.aes { offer.aes } else { offer.null }) {
                continue;
            }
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
    let (mut q, mut integrity, mut aes) = (1000, Integrity::Sha1, false);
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
            "ealg" => {
                aes = match value.to_ascii_lowercase().as_str() {
                    "null" => false,
                    "aes-cbc" => true,
                    _ => return None,
                }
            }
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
            aes,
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

    fn parse(list: &str) -> Result<Server> {
        Server::parse(list, Security::default())
    }

    const ONE: &str =
        "ipsec-3gpp;q=0.1;alg=hmac-sha-1-96;ealg=null;spi-c=4096;spi-s=4097;port-c=9950;port-s=9900";

    #[test]
    fn offer_is_the_stock_line() {
        let mut c = Client {
            spi_c: 65536,
            spi_s: 70000,
            port_c: 5061,
            port_s: 5062,
            offer: Security::default(),
        };
        const STOCK: &str =
            "ipsec-3gpp;alg=hmac-sha-1-96;ealg=null;spi-c=65536;spi-s=70000;port-c=5061;port-s=5062";
        assert_eq!(c.header(), STOCK);
        // The same association under either algorithm, each one readable.
        c.offer.md5 = true;
        let both = c.header();
        assert_eq!(both, format!("{STOCK}, {}", STOCK.replace("sha-1", "md5")));
        for (item, integrity) in both.split(',').zip([Integrity::Sha1, Integrity::Md5]) {
            let server = parse(item).unwrap();
            assert_eq!((server.integrity, server.spi_c), (integrity, 65536));
        }
    }

    #[test]
    fn every_offered_pair_is_a_mechanism_of_its_own() {
        let offer = Security {
            md5: true,
            aes: true,
            ..Default::default()
        };
        let mut c = Client {
            spi_c: 65536,
            spi_s: 70000,
            port_c: 5061,
            port_s: 5062,
            offer,
        };
        let pairs = |header: &str| {
            let read = |item| {
                Server::parse(item, offer)
                    .map(|s| (s.integrity, s.aes))
                    .unwrap()
            };
            header.split(',').map(read).collect::<Vec<_>>()
        };
        use Integrity::{Md5, Sha1};
        assert_eq!(
            pairs(&c.header()),
            [(Sha1, false), (Md5, false), (Sha1, true), (Md5, true)]
        );
        // An operator who asks for encryption is not offered less.
        c.offer.null = false;
        assert_eq!(pairs(&c.header()), [(Sha1, true), (Md5, true)]);
    }

    #[test]
    fn preference_and_unsupported_mechanisms() {
        let s = parse(ONE).unwrap();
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
        let s = parse(&list).unwrap();
        assert_eq!((s.integrity, s.spi_c), (Integrity::Md5, 5000));
        // Offered, the cipher counts like any other mechanism.
        let both = |list: &str, null, aes| {
            let offer = Security {
                null,
                aes,
                ..Default::default()
            };
            Server::parse(list, offer).map(|s| (s.aes, s.spi_c))
        };
        assert_eq!(both(&list, true, true), Ok((true, 4096)));
        assert_eq!(both(&list, true, false), Ok((false, 5000)));
        assert_eq!(both(ONE, false, true), Err(Error::Agreement));
        assert_eq!(both(&aes, false, true), Ok((true, 4096)));
        let des = ONE.replace("ealg=null", "ealg=des-ede3-cbc");
        assert_eq!(both(&des, true, true), Err(Error::Agreement));
        let tie = format!("{ONE},{}", ONE.replace("4096", "5000"));
        assert_eq!(parse(&tie).unwrap().spi_c, 4096);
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
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn without_an_agreement_no_header_of_it_is_left() {
        let clean =
            |text: &str| without_agreement(text.as_bytes()).map(|v| String::from_utf8(v).unwrap());
        let text = "REGISTER sip:a SIP/2.0\r\nSupported: path,sec-agree\r\n\
            Require: sec-agree\r\nproxy-require : SEC-AGREE\r\nSecurity-Client: a\r\n\
            Security-Verify: none\r\nContent-Length: 27\r\n\r\nSecurity-Verify: body\r\n\r\nxx";
        assert_eq!(
            clean(text).unwrap(),
            "REGISTER sip:a SIP/2.0\r\nSupported: path\r\nContent-Length: 27\r\n\r\n\
             Security-Verify: body\r\n\r\nxx"
        );
        assert!(clean("SIP/2.0 200 OK\r\nSupported: timer\r\n\r\n").is_none());
        assert!(clean("\r\n").is_none());
        let require = "A b SIP/2.0\r\nRequire: 100rel, sec-agree, precondition\r\n\r\n";
        assert_eq!(
            clean(require).unwrap(),
            "A b SIP/2.0\r\nRequire: 100rel,precondition\r\n\r\n"
        );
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
