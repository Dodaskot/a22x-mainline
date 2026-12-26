// SPDX-License-Identifier: GPL-2.0-or-later
//! Replies of the modem and of its single-use equipment receipt.
use crate::{
    secret::{Secret, Sensitive},
    Error, Result,
};

/// IPC_MISC_ME_IMSI (0a02): a length and the digits of the IMSI.
pub(crate) fn imsi(reply: &[u8]) -> Result<Sensitive> {
    let (&size, rest) = reply.split_first().ok_or(Error::Identity)?;
    let digits = rest.get(..usize::from(size)).ok_or(Error::Identity)?;
    if !(6..=15).contains(&size) || !digits.iter().all(u8::is_ascii_digit) {
        return Err(Error::Identity);
    }
    Ok(Sensitive::new(digits.to_vec()))
}

pub(crate) struct Keys {
    pub(crate) res: Sensitive,
    /// For encrypted ESP where the network chooses it, and for EAP-AKA.
    pub(crate) ck: Secret<16>,
    pub(crate) ik: Secret<16>,
}

pub(crate) enum Answer {
    Keys(Keys),
    /// The SIM saw a replayed or skipped sequence number.
    Auts(Secret<14>),
}

/// IPC_SEC_IMS_AUTH (0509): 02 00, len RES, 10 CK, 10 IK, zero padding.
///
/// A nonzero status is a refusal. No sequence failure was ever recorded on
/// this phone. An AUTS is accepted only in the shape of the other fields, a
/// length of 14 and a nonzero value. Anything else stays a plain refusal.
pub(crate) fn aka(reply: &[u8]) -> Result<Answer> {
    let [_, status, size, rest @ ..] = reply else {
        return Err(Error::Sim);
    };
    let size = usize::from(*size);
    if *status != 0 {
        return match rest.first_chunk::<14>() {
            Some(auts) if size == 14 && auts.iter().any(|&b| b != 0) => {
                Ok(Answer::Auts(Secret::new(auts)))
            }
            _ => Err(Error::Sim),
        };
    }
    let (Some(res), Some(keys)) = (
        rest.get(..size),
        rest.get(size..).and_then(<[u8]>::first_chunk::<34>),
    ) else {
        return Err(Error::Sim);
    };
    if !(4..=16).contains(&size) || keys[0] != 16 || keys[17] != 16 {
        return Err(Error::Sim);
    }
    Ok(Answer::Keys(Keys {
        res: Sensitive::new(res.to_vec()),
        ck: Secret::new(keys[1..].first_chunk().ok_or(Error::Sim)?),
        ik: Secret::new(keys[18..].first_chunk().ok_or(Error::Sim)?),
    }))
}

/// One read of ims_me: "v1 ID PHASE[ 14 digits]\n".
pub struct Receipt {
    pub(crate) id: u64,
    pub(crate) phase: u8,
    pub(crate) digits: Option<Sensitive>,
}

impl Receipt {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let text = std::str::from_utf8(bytes)
            .ok()
            .and_then(|s| s.strip_prefix("v1 "))
            .and_then(|s| s.strip_suffix('\n'))
            .ok_or(Error::Receipt)?;
        let mut fields = text.split(' ');
        let (id, phase) = (
            fields.next().unwrap_or_default(),
            fields.next().unwrap_or_default().as_bytes(),
        );
        let digits = fields.next();
        let decimal = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let &[phase @ b'0'..=b'6'] = phase else {
            return Err(Error::Receipt);
        };
        if fields.next().is_some()
            || !decimal(id)
            || (id.len() > 1 && id.starts_with('0'))
            || digits.is_some_and(|d| d.len() != 14 || !decimal(d))
            || digits.is_some() != (phase == b'2')
        {
            return Err(Error::Receipt);
        }
        let id = id.parse().map_err(|_| Error::Receipt)?;
        if (id == 0) != (phase == b'0') {
            return Err(Error::Receipt);
        }
        Ok(Self {
            id,
            phase: phase - b'0',
            digits: digits.map(|d| Sensitive::new(d.as_bytes().to_vec())),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imsi_layout() {
        let ok = |r: &[u8]| imsi(r).ok().map(|s| s.text().to_owned());
        assert_eq!(
            ok(b"\x0f001010123456789\0\0").as_deref(),
            Some("001010123456789")
        );
        assert_eq!(ok(b"\x06001010").as_deref(), Some("001010"));
        for bad in [
            &b""[..],
            b"\x0f00101012345678",
            b"\x05001010",
            b"\x100010101234567890",
            b"\x0600101a",
        ] {
            assert!(ok(bad).is_none());
        }
    }

    fn reply(size: u8) -> Vec<u8> {
        let mut r = vec![2, 0, size];
        r.extend(1..=size);
        r.push(16);
        r.extend([0xc; 16]);
        r.push(16);
        r.extend([0x1; 16]);
        r.resize(514, 0);
        r
    }

    #[test]
    fn aka_layout_and_refusals() {
        for size in 4..=16 {
            let Ok(Answer::Keys(k)) = aka(&reply(size)) else {
                panic!()
            };
            assert_eq!(k.res.len(), usize::from(size));
            assert_eq!(*k.ik, [1; 16]);
            #[cfg(feature = "swu")]
            assert_eq!(*k.ck, [0xc; 16]);
        }
        for size in [0, 3, 17, 255] {
            assert!(aka(&reply(size)).is_err());
        }
        let good = reply(8);
        for n in 0..3 + 8 + 34 {
            assert!(aka(&good[..n]).is_err());
        }
        assert!(aka(&good[..3 + 8 + 34]).is_ok());
        for at in [11, 28] {
            let mut bad = good.clone();
            bad[at] = 15;
            assert!(aka(&bad).is_err());
        }
        let mut refused = good;
        refused[1] = 1;
        assert!(aka(&refused).is_err());
        let mut auts = vec![2, 1, 14];
        auts.extend([9; 14]);
        assert!(matches!(aka(&auts), Ok(Answer::Auts(a)) if *a == [9; 14]));
        assert!(aka(&auts[..16]).is_err());
        assert!(aka(&[&[2, 1, 14][..], &[0; 14]].concat()).is_err());
    }

    #[test]
    fn equipment_receipt_format() {
        let r = Receipt::parse(b"v1 7 2 35000000000001\n").unwrap();
        assert_eq!((r.id, r.phase), (7, 2));
        assert_eq!(r.digits.unwrap().text(), "35000000000001");
        let r = Receipt::parse(b"v1 0 0\n").unwrap();
        assert!((r.id, r.phase) == (0, 0) && r.digits.is_none());
        assert!(Receipt::parse(b"v1 18446744073709551615 4\n").is_ok());
        for bad in [
            &b"v1 0 1\n"[..],
            b"v1 1 0\n",
            b"v1 1 2\n",
            b"v1 1 3 35000000000001\n",
            b"v1 01 3\n",
            b"v1 1 7\n",
            b"v1 1 33\n",
            b"v1 1 3",
            b"v1 1 3 \n",
            b"v1 1 2 3500000000000\n",
            b"v1 18446744073709551616 4\n",
            b"v2 1 3\n",
            b"",
        ] {
            assert!(Receipt::parse(bad).is_err());
        }
    }
}
