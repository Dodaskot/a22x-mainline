// SPDX-License-Identifier: GPL-2.0-or-later
//! Digest AKAv1-MD5 (RFC 3310) and AKAv2-MD5 (RFC 4169) for one private
//! identity. The password comes from the answer of the SIM, or is empty
//! together with AUTS after a sequence failure.
use crate::{
    hash::{base64_decode, base64_encode, hmac, md5_hex, Md5},
    identity::Keys,
    secret::Sensitive,
};

/// The network says in its challenge which one it wants.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Version {
    One,
    Two,
}

impl Version {
    fn name(self) -> &'static str {
        match self {
            Self::One => "AKAv1-MD5",
            Self::Two => "AKAv2-MD5",
        }
    }

    /// The raw RES, or a value which also depends on both session keys.
    pub(crate) fn password(self, keys: &Keys) -> Sensitive {
        match self {
            Self::One => Sensitive::new(keys.res.to_vec()),
            Self::Two => {
                let all: [&[u8]; 3] = [&keys.res, &keys.ik[..], &keys.ck[..]];
                let mut secret = all.concat();
                let mac = hmac::<Md5>(&secret, &[b"http-digest-akav2-password"]);
                crate::secret::wipe(&mut secret);
                base64_encode(&mac[..16]).into()
            }
        }
    }
}

/// A validated 401. The nonce is RAND || AUTN || optional server data.
pub(crate) struct Challenge {
    pub(crate) realm: String,
    pub(crate) nonce: String,
    pub(crate) rand: [u8; 16],
    pub(crate) autn: [u8; 16],
    pub(crate) version: Version,
}

/// Only fixed labels may leave the authentication parser.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChallengeIssue {
    Header,
    Duplicate,
    Scheme,
    Parameter,
    Algorithm,
    Protection,
    Realm,
    Nonce,
    Encoding,
    Length,
}

fn whitespace(s: &str) -> &str {
    s.trim_start_matches([' ', '\t'])
}

fn token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-.!%*_+\x60'~".contains(&b)
}

/// Consume a complete value before looking for the next comma. Commas
/// inside quoted qop lists and extension values do not separate parameters.
fn parameter(s: &str) -> Option<(&str, bool, &str, &str)> {
    let count = s.bytes().take_while(|b| token_byte(*b)).count();
    if count == 0 {
        return None;
    }
    let (key, tail) = s.split_at(count);
    let tail = whitespace(whitespace(tail).strip_prefix('=')?);
    let (quoted, value, tail) = if let Some(content) = tail.strip_prefix('"') {
        let mut escape = false;
        let end = content.bytes().position(|b| {
            if escape {
                escape = false;
                false
            } else {
                escape = b == b'\\';
                b == b'"'
            }
        })?;
        (true, &content[..end], &content[end + 1..])
    } else {
        let end = tail.bytes().take_while(|b| token_byte(*b)).count();
        if end == 0 {
            return None;
        }
        (false, &tail[..end], &tail[end..])
    };
    let tail = whitespace(tail);
    let next = if tail.is_empty() {
        tail
    } else {
        let next = whitespace(tail.strip_prefix(',')?);
        if next.is_empty() {
            return None;
        }
        next
    };
    Some((key, quoted, value, next))
}

impl Challenge {
    pub(crate) fn from_headers(head: &str) -> Result<Self, ChallengeIssue> {
        let mut fields = crate::sip::headers(head, "WWW-Authenticate");
        let first = Self::parse(fields.next().ok_or(ChallengeIssue::Header)?);
        let Some(second) = fields.next() else {
            return first;
        };
        // RFC 4169 §4.1: of one challenge in each version, take AKAv2.
        match (first, Self::parse(second), fields.next()) {
            (Ok(a), Ok(b), None) if a.version != b.version => {
                Ok(if a.version == Version::Two { a } else { b })
            }
            _ => Err(ChallengeIssue::Duplicate),
        }
    }

    pub(crate) fn parse(authenticate: &str) -> Result<Self, ChallengeIssue> {
        use ChallengeIssue::*;
        let (scheme, tail) = authenticate.split_once([' ', '\t']).ok_or(Scheme)?;
        if !scheme.eq_ignore_ascii_case("Digest") {
            return Err(Scheme);
        }
        let mut rest = whitespace(tail);
        let mut version = Version::One;
        let (mut realm, mut nonce, mut algorithm, mut protection) = (None, None, None, None);
        while !rest.is_empty() {
            let (key, quoted, value, next) = parameter(rest).ok_or(Parameter)?;
            rest = next;
            if value.bytes().any(|b| b.is_ascii_control() && b != b'\t') {
                return Err(Parameter);
            }
            if key.eq_ignore_ascii_case("realm") {
                if !quoted || value.is_empty() || value.contains(['\\', '"', '\t']) {
                    return Err(Realm);
                }
                if realm.replace(value).is_some() {
                    return Err(Duplicate);
                }
            } else if key.eq_ignore_ascii_case("nonce") {
                if !quoted || value.is_empty() {
                    return Err(Nonce);
                }
                if nonce.replace(value).is_some() {
                    return Err(Duplicate);
                }
            } else if key.eq_ignore_ascii_case("algorithm") {
                if algorithm.replace(value).is_some() {
                    return Err(Duplicate);
                }
                version = [Version::One, Version::Two]
                    .into_iter()
                    .find(|v| value.eq_ignore_ascii_case(v.name()))
                    .ok_or(Algorithm)?;
            } else if key.eq_ignore_ascii_case("qop") {
                if protection.replace(value).is_some() {
                    return Err(Duplicate);
                }
                if !value
                    .split(',')
                    .any(|p| p.trim_ascii().eq_ignore_ascii_case("auth"))
                {
                    return Err(Protection);
                }
            }
        }
        let realm = realm.ok_or(Realm)?;
        let nonce = nonce.ok_or(Nonce)?;
        let raw = base64_decode(nonce).ok_or(Encoding)?;
        let (Some(rand), Some(autn)) = (
            raw.first_chunk(),
            raw.get(16..).and_then(<[u8]>::first_chunk),
        ) else {
            return Err(Length);
        };
        Ok(Self {
            realm: realm.into(),
            nonce: nonce.into(),
            rand: *rand,
            autn: *autn,
            version,
        })
    }
}

/// Everything public in one Authorization header. The caller counts nc up on
/// every use, because the network treats a repeated value as a replay.
pub(crate) struct Digest<'a> {
    pub(crate) user: &'a str,
    pub(crate) realm: &'a str,
    pub(crate) nonce: &'a str,
    pub(crate) uri: &'a str,
    pub(crate) count: u32,
    pub(crate) client: u64,
    pub(crate) version: Version,
}

impl Digest<'_> {
    fn response(&self, method: &str, password: &[u8], count: &str, client: &str) -> String {
        let colon: &[u8] = b":";
        let mut ha1 = md5_hex(&[
            self.user.as_bytes(),
            colon,
            self.realm.as_bytes(),
            colon,
            password,
        ]);
        let ha2 = md5_hex(&[method.as_bytes(), colon, self.uri.as_bytes()]);
        let tail = format!(":{}:{count}:{client}:auth:{ha2}", self.nonce);
        let out = md5_hex(&[ha1.as_bytes(), tail.as_bytes()]);
        // HA1 alone would authenticate every later request of this nonce.
        ha1.clear();
        out
    }

    pub(crate) fn register(&self, password: &[u8], auts: Option<&[u8; 14]>) -> String {
        let count = format!("{:08x}", self.count);
        let client = format!("{:x}", self.client);
        let password = if auts.is_some() { b"" } else { password };
        let mut out = format!(
            "Digest username=\"{}\",realm=\"{}\",nonce=\"{}\",uri=\"{}\",response=\"{}\",\
             algorithm={},qop=auth,nc={count},cnonce=\"{client}\"",
            self.user,
            self.realm,
            self.nonce,
            self.uri,
            self.response("REGISTER", password, &count, &client),
            self.version.name(),
        );
        if let Some(auts) = auts {
            out.push_str(&format!(",auts=\"{}\"", base64_encode(auts)));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3310_example_uses_the_rfc2617_digest() {
        // RFC 3310 §3.3 and §3.5 reuse this response, which RFC 2617 §3.5
        // defines with these complete inputs.
        let d = Digest {
            user: "Mufasa",
            realm: "testrealm@host.com",
            nonce: "dcd98b7102dd2f0e8b11d0f600bfb0c093",
            uri: "/dir/index.html",
            count: 1,
            client: 0x0a4f113b,
            version: Version::One,
        };
        assert_eq!(
            d.response("GET", b"Circle Of Life", "00000001", "0a4f113b"),
            "6629fae49393a05397450978507c4ef1"
        );
    }

    #[test]
    fn the_second_version_mixes_the_session_keys_into_its_password() {
        use crate::secret::Secret;
        let keys = Keys {
            res: Sensitive::new(b"RES-0001".to_vec()),
            ck: Secret::new(&[0xcc; 16]),
            ik: Secret::new(&[1; 16]),
        };
        assert_eq!(&Version::One.password(&keys)[..], b"RES-0001");
        // base64(HMAC-MD5(RES || IK || CK, "http-digest-akav2-password")),
        // calculated with another implementation.
        assert_eq!(
            Version::Two.password(&keys).text(),
            "faGSZwrbugRYr8FwFgJHIg=="
        );
    }

    #[test]
    fn of_both_versions_the_second_is_taken() {
        let nonce = base64_encode(&[7; 32]);
        let one = |v: &str| {
            format!("WWW-Authenticate: Digest realm=\"r\",nonce=\"{nonce}\",algorithm={v}\r\n")
        };
        let read = |head: String| Challenge::from_headers(&head).map(|c| c.version);
        let (a, b) = (one("AKAv1-MD5"), one("akaV2-md5"));
        assert_eq!(read(a.clone()), Ok(Version::One));
        assert_eq!(read(b.clone()), Ok(Version::Two));
        for both in [format!("{a}{b}"), format!("{b}{a}")] {
            assert_eq!(read(both), Ok(Version::Two));
        }
        for bad in [format!("{b}{b}"), format!("{a}{b}{a}")] {
            assert_eq!(read(bad), Err(ChallengeIssue::Duplicate));
        }
        assert_eq!(read(one("MD5")), Err(ChallengeIssue::Algorithm));
    }

    #[test]
    fn rfc3310_challenge_splits_the_nonce() {
        let field = "Digest realm=\"RoamingUsers@mobile.biz\", \
                     nonce=\"CjPk9mRqNuT25eRkajM09uTl9nM09uTl9nMz5OX25PZz==\", \
                     qop=\"auth,auth-int\", opaque=\"5ccc069c403ebaf9f0171e9517f40e41\", \
                     algorithm=AKAv1-MD5";
        // The nonce in the RFC text has invalid padding and is refused.
        assert!(Challenge::parse(field).is_err());
        let nonce = base64_encode(&(0..40).collect::<Vec<u8>>());
        let fixed = format!("Digest cnonce=\"x\",REALM=\"a b\",Nonce=\"{nonce}\",stale=TRUE");
        let c = Challenge::parse(&fixed).unwrap();
        assert_eq!((c.realm.as_str(), c.nonce.as_str()), ("a b", &nonce[..]));
        assert_eq!(c.rand[..], (0..16).collect::<Vec<u8>>());
        assert_eq!(c.autn[..], (16..32).collect::<Vec<u8>>());
        for bad in [
            "",
            "Digest realm=\"a\"",
            "Digest nonce=\"AAAA\"",
            "Digest realm=\"a\",nonce=\"AAAA\"",
            "Digest realm=\"\",nonce=\"AAAA\"",
            "Digest realm=\"a\",cnonce=\"AAAA\"",
            "Digest realm=\"a\",nonce=\"é\"",
        ] {
            assert!(Challenge::parse(bad).is_err());
        }
    }

    #[test]
    fn a_sequence_failure_carries_auts_and_an_empty_password() {
        let d = Digest {
            user: "u",
            realm: "r",
            nonce: "n",
            uri: "sip:r",
            count: 2,
            client: 0xab,
            version: Version::One,
        };
        let plain = d.register(b"", None);
        let auts = d.register(b"ignored", Some(&[7; 14]));
        assert_eq!(auts, format!("{plain},auts=\"BwcHBwcHBwcHBwcHBwc=\""));
        assert!(plain.contains(",nc=00000002,cnonce=\"ab\""));
        assert_ne!(d.register(b"other", None), plain);
    }
}

#[cfg(test)]
mod syntax {
    use super::*;
    use crate::sip;
    #[test]
    fn sip_separator_whitespace_folding_and_embedded_comma() {
        let nonce = base64_encode(&[0x5a; 32]);
        let text=format!("SIP/2.0 401 Unauthorized\r\nWWW-Authenticate : dIgEsT\tRealm = \"example.invalid\",\r\n\tnonce\t= \"{nonce}\",qop=\"auth-int, auth\",opaque=\"comma,here\",algorithm=AKAv1-MD5\r\n\r\nWWW-Authenticate: ignored");
        let block = sip::unfolded_headers(&text).unwrap();
        let c = Challenge::from_headers(&block).unwrap();
        assert_eq!(c.realm, "example.invalid");
        assert_eq!(c.nonce, nonce);
    }
    #[test]
    fn retain_exact_octets_and_reject_ambiguous_values() {
        let nonce = base64_encode(&[0x3c; 34]);
        let base = format!("Digest realm=\"example.invalid\",nonce=\"{nonce}\"");
        for (tail, expected) in [
            (",NONCE=\"another\"", ChallengeIssue::Duplicate),
            (",realm=\"b\"", ChallengeIssue::Duplicate),
            (",qop=\"auth-int\"", ChallengeIssue::Protection),
            (",algorithm=other", ChallengeIssue::Algorithm),
            (",garbage", ChallengeIssue::Parameter),
            (",", ChallengeIssue::Parameter),
            (",error=\"unfinished", ChallengeIssue::Parameter),
        ] {
            assert_eq!(
                Challenge::parse(&format!("{base}{tail}")).err(),
                Some(expected)
            );
        }
        assert_eq!(
            Challenge::parse(&base.replace("nonce=", "x-nonce=")).err(),
            Some(ChallengeIssue::Nonce)
        );
        assert_eq!(
            Challenge::parse(&base.replace("Digest", "Other")).err(),
            Some(ChallengeIssue::Scheme)
        );
        assert_eq!(
            Challenge::parse(&base.replace(&nonce, "!AAA")).err(),
            Some(ChallengeIssue::Encoding)
        );
        assert_eq!(
            Challenge::parse(&base.replace(&nonce, "AAAA")).err(),
            Some(ChallengeIssue::Length)
        );
        assert_eq!(
            Challenge::from_headers(&format!(
                "WWW-Authenticate: {base}\r\nwww-authenticate: {base}"
            ))
            .err(),
            Some(ChallengeIssue::Duplicate)
        );
        assert!(sip::unfolded_headers(&"x".repeat(sip::MAX_HEADER + 1)).is_none());
        assert_eq!(
            Challenge::from_headers("X-Test: ignored").err(),
            Some(ChallengeIssue::Header)
        );
    }
}
