// SPDX-License-Identifier: GPL-2.0-or-later
//! Digest AKAv1-MD5 (RFC 3310) for one private identity. The password is the
//! raw RES of the SIM, or empty together with AUTS after a sequence failure.
use crate::{
    hash::{base64_decode, base64_encode, md5_hex},
    Error, Result,
};

/// A validated 401. The nonce is RAND || AUTN || optional server data.
pub(crate) struct Challenge {
    pub(crate) realm: String,
    pub(crate) nonce: String,
    pub(crate) rand: [u8; 16],
    pub(crate) autn: [u8; 16],
}

/// The quoted value of one parameter. The name must start a word, so cnonce
/// never answers for nonce.
fn quoted<'a>(field: &'a str, name: &str) -> Option<&'a str> {
    let lower = field.to_ascii_lowercase();
    let mut from = 0;
    while let Some(at) = lower[from..].find(name) {
        let start = from + at;
        from = start + name.len();
        if lower[..start].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        if let Some((value, _)) = field[from..]
            .strip_prefix("=\"")
            .and_then(|rest| rest.split_once('"'))
            .filter(|(value, _)| !value.is_empty())
        {
            return Some(value);
        }
    }
    None
}

impl Challenge {
    pub(crate) fn parse(authenticate: &str) -> Result<Self> {
        let realm = quoted(authenticate, "realm").ok_or(Error::Challenge)?;
        let nonce = quoted(authenticate, "nonce").ok_or(Error::Challenge)?;
        let raw = base64_decode(nonce).ok_or(Error::Challenge)?;
        let (Some(rand), Some(autn)) = (
            raw.first_chunk(),
            raw.get(16..).and_then(<[u8]>::first_chunk),
        ) else {
            return Err(Error::Challenge);
        };
        Ok(Self {
            realm: realm.into(),
            nonce: nonce.into(),
            rand: *rand,
            autn: *autn,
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

    pub(crate) fn register(&self, res: &[u8], auts: Option<&[u8; 14]>) -> String {
        let count = format!("{:08x}", self.count);
        let client = format!("{:x}", self.client);
        let password = if auts.is_some() { b"" } else { res };
        let mut out = format!(
            "Digest username=\"{}\",realm=\"{}\",nonce=\"{}\",uri=\"{}\",response=\"{}\",\
             algorithm=AKAv1-MD5,qop=auth,nc={count},cnonce=\"{client}\"",
            self.user,
            self.realm,
            self.nonce,
            self.uri,
            self.response("REGISTER", password, &count, &client),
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
        };
        assert_eq!(
            d.response("GET", b"Circle Of Life", "00000001", "0a4f113b"),
            "6629fae49393a05397450978507c4ef1"
        );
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
        };
        let plain = d.register(b"", None);
        let auts = d.register(b"ignored", Some(&[7; 14]));
        assert_eq!(auts, format!("{plain},auts=\"BwcHBwcHBwcHBwcHBwc=\""));
        assert!(plain.contains(",nc=00000002,cnonce=\"ab\""));
        assert_ne!(d.register(b"other", None), plain);
    }
}
