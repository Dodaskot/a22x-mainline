// SPDX-License-Identifier: GPL-2.0-or-later
//! The EAP-AKA peer (RFC 4187) of one IKE_AUTH exchange. Always a complete
//! authentication with the permanent identity. Pseudonyms and fast
//! re-authentication are neither requested nor stored.
use super::keys::same;
use crate::{
    hash::{digest, hmac, Sha1},
    identity::{Answer, Keys},
    secret::{wipe, Secret, Sensitive},
    Error, Result,
};

const REQUEST: u8 = 1;
const RESPONSE: u8 = 2;
const SUCCESS: u8 = 3;
const FAILURE: u8 = 4;
const IDENTITY: u8 = 1;
const NAK: u8 = 3;
const AKA: u8 = 23;

const CHALLENGE: u8 = 1;
const REJECT: u8 = 2;
const SYNC: u8 = 4;
const AKA_IDENTITY: u8 = 5;
const NOTIFICATION: u8 = 12;
const CLIENT_ERROR: u8 = 14;

const AT_RAND: u8 = 1;
const AT_AUTN: u8 = 2;
const AT_RES: u8 = 3;
const AT_AUTS: u8 = 4;
const AT_PERMANENT_ID_REQ: u8 = 10;
const AT_MAC: u8 = 11;
const AT_NOTIFICATION: u8 = 12;
const AT_ANY_ID_REQ: u8 = 13;
const AT_IDENTITY: u8 = 14;
const AT_FULLAUTH_ID_REQ: u8 = 17;
const AT_CLIENT_ERROR_CODE: u8 = 22;
const AT_CHECKCODE: u8 = 134;

/// More rounds than any legal exchange: an identity request of each kind,
/// a challenge, one resynchronization, one more challenge, a notification.
const ROUNDS: u8 = 10;

/// FIPS 186-2 change notice 1, the x values with no reduction modulo q
/// (RFC 4187 appendix A). 160 octets of key material.
pub(super) fn expand(key: &[u8; 20]) -> Secret<160> {
    let (mut x, mut out) = (*key, [0; 160]);
    for part in out.as_chunks_mut::<20>().0 {
        // G is the bare compression function, without the SHA-1 padding.
        *part = crate::hash::sha1_block(&x);
        let mut carry = 1u16;
        for (a, b) in x.iter_mut().zip(*part).rev() {
            carry += u16::from(*a) + u16::from(b);
            *a = carry as u8;
            carry >>= 8;
        }
    }
    let this = Secret::new(&out);
    wipe(&mut out);
    wipe(&mut x);
    this
}

/// What a request asks its owner to do. Bytes are complete EAP packets.
pub(super) enum Step {
    Reply(Sensitive),
    /// Run AUTHENTICATE on this SIM, then call [`Peer::answer`].
    Authenticate {
        rand: [u8; 16],
        autn: [u8; 16],
    },
    Success(Secret<64>),
}

struct Session {
    authentication: Secret<16>,
    master: Secret<64>,
}

pub(super) struct Peer {
    identity: Sensitive,
    /// SHA-1 input of AT_CHECKCODE: complete AKA-Identity round trips.
    transcript: Sensitive,
    pending: Option<Vec<u8>>,
    session: Option<Session>,
    resynced: bool,
    rounds: u8,
}

struct Attributes<'a>(&'a [u8]);

impl<'a> Iterator for Attributes<'a> {
    /// Type and everything after the length octet.
    type Item = Result<(u8, &'a [u8])>;
    fn next(&mut self) -> Option<Self::Item> {
        let [kind, words, ..] = *self.0 else {
            return (!self.0.is_empty()).then(|| {
                self.0 = &[];
                Err(Error::Challenge)
            });
        };
        let Some((attribute, rest)) = self
            .0
            .split_at_checked(4 * usize::from(words))
            .filter(|_| words != 0)
        else {
            self.0 = &[];
            return Some(Err(Error::Challenge));
        };
        self.0 = rest;
        Some(Ok((kind, &attribute[2..])))
    }
}

/// The 16-octet value behind two reserved octets.
fn value(body: &[u8]) -> Result<[u8; 16]> {
    body.get(2..)
        .and_then(|v| v.try_into().ok())
        .ok_or(Error::Challenge)
}

struct Packet(Vec<u8>);

impl Packet {
    fn new(id: u8, subtype: u8) -> Self {
        Self(vec![RESPONSE, id, 0, 0, AKA, subtype, 0, 0])
    }
    /// head has the two octets after the length, data is zero padded.
    fn put(&mut self, kind: u8, head: u16, data: &[u8]) -> &mut Self {
        let words = (4 + data.len()).div_ceil(4);
        self.0.reserve_exact(4 * words + 20);
        self.0.extend_from_slice(&[kind, words as u8]);
        self.0.extend_from_slice(&head.to_be_bytes());
        self.0.extend_from_slice(data);
        self.0.resize(self.0.len().next_multiple_of(4), 0);
        self
    }
    fn finish(mut self) -> Sensitive {
        let size = (self.0.len() as u16).to_be_bytes();
        self.0[2..4].copy_from_slice(&size);
        Sensitive::new(self.0)
    }
    fn signed(mut self, key: &[u8; 16]) -> Sensitive {
        self.put(AT_MAC, 0, &[0; 16]);
        let mut out = self.finish();
        let at = out.len() - 16;
        let mac = hmac::<Sha1>(key, &[&out]);
        out.bytes_mut()[at..].copy_from_slice(&mac[..16]);
        out
    }
}

/// AT_MAC is anywhere in the packet and counts as zero (RFC 4187 §10.15).
fn authentic(packet: &[u8], mac: &[u8], key: &[u8; 16]) -> bool {
    let at = mac.as_ptr() as usize - packet.as_ptr() as usize;
    let tag = hmac::<Sha1>(key, &[&packet[..at], &[0; 16], &packet[at + 16..]]);
    same(&tag[..16], mac)
}

impl Peer {
    pub(super) fn new(identity: Sensitive) -> Self {
        Self {
            identity,
            transcript: Sensitive::new(Vec::new()),
            pending: None,
            session: None,
            resynced: false,
            rounds: 0,
        }
    }

    /// True while an AUTHENTICATE result is missing.
    pub(super) fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    fn refuse(id: u8) -> Step {
        let mut packet = Packet::new(id, CLIENT_ERROR);
        packet.put(AT_CLIENT_ERROR_CODE, 0, &[]);
        Step::Reply(packet.finish())
    }

    /// One packet of the server, already inside the protected IKE SA. An
    /// error ends the attempt. A refusal the server must hear is a reply.
    pub(super) fn request(&mut self, packet: &[u8]) -> Result<Step> {
        let &[code, id, high, low, ref body @ ..] = packet else {
            return Err(Error::Challenge);
        };
        if usize::from(u16::from_be_bytes([high, low])) != packet.len() || self.waiting() {
            return Err(Error::Challenge);
        }
        self.rounds += 1;
        if self.rounds > ROUNDS {
            return Err(Error::Challenge);
        }
        match (code, body) {
            (REQUEST, [IDENTITY, ..]) => {
                let mut out = Vec::with_capacity(5 + self.identity.len());
                let size = (5 + self.identity.len()) as u16;
                out.extend_from_slice(&[RESPONSE, id]);
                out.extend_from_slice(&size.to_be_bytes());
                out.push(IDENTITY);
                out.extend_from_slice(&self.identity);
                Ok(Step::Reply(Sensitive::new(out)))
            }
            (REQUEST, [AKA, subtype, _, _, attributes @ ..]) => {
                self.aka(packet, id, *subtype, attributes)
            }
            (REQUEST, [_, ..]) => Ok(Step::Reply(Sensitive::new(vec![
                RESPONSE, id, 0, 6, NAK, AKA,
            ]))),
            // Only a challenge which this SIM has verified can succeed.
            (SUCCESS, []) => match self.session.take() {
                Some(s) => Ok(Step::Success(s.master)),
                None => Err(Error::Challenge),
            },
            (FAILURE, []) => Err(Error::Refused),
            _ => Err(Error::Challenge),
        }
    }

    fn aka(&mut self, packet: &[u8], id: u8, subtype: u8, attributes: &[u8]) -> Result<Step> {
        Ok(match subtype {
            AKA_IDENTITY => self
                .identify(packet, id, attributes)
                .unwrap_or_else(|_| Self::refuse(id)),
            CHALLENGE => match self.challenge(attributes) {
                Ok((rand, autn)) => {
                    self.pending = Some(packet.to_vec());
                    Step::Authenticate { rand, autn }
                }
                Err(_) => Self::refuse(id),
            },
            NOTIFICATION => self
                .notify(packet, id, attributes)
                .unwrap_or_else(|_| Self::refuse(id)),
            _ => Self::refuse(id),
        })
    }

    fn identify(&mut self, packet: &[u8], id: u8, attributes: &[u8]) -> Result<Step> {
        let mut asked = 0;
        for attribute in Attributes(attributes) {
            match attribute?.0 {
                AT_ANY_ID_REQ | AT_FULLAUTH_ID_REQ | AT_PERMANENT_ID_REQ => asked += 1,
                128.. => {}
                _ => return Err(Error::Challenge),
            }
        }
        if asked != 1 || self.session.is_some() {
            return Err(Error::Challenge);
        }
        let mut reply = Packet::new(id, AKA_IDENTITY);
        reply.put(AT_IDENTITY, self.identity.len() as u16, &self.identity);
        let reply = reply.finish();
        self.transcript = Sensitive::new([&self.transcript[..], packet, &reply].concat());
        Ok(Step::Reply(reply))
    }

    fn challenge(&self, attributes: &[u8]) -> Result<([u8; 16], [u8; 16])> {
        let (mut rand, mut autn, mut mac) = (None, None, false);
        for attribute in Attributes(attributes) {
            let (kind, body) = attribute?;
            let old = match kind {
                AT_RAND => rand.replace(value(body)?).is_some(),
                AT_AUTN => autn.replace(value(body)?).is_some(),
                AT_MAC => value(body).map(|_| std::mem::replace(&mut mac, true))?,
                AT_CHECKCODE => {
                    let sum = digest::<Sha1>(&[&self.transcript]);
                    let expected = if self.transcript.is_empty() {
                        &[][..]
                    } else {
                        &sum
                    };
                    !same(&body[2..], expected)
                }
                128.. => false,
                _ => true,
            };
            if old {
                return Err(Error::Challenge);
            }
        }
        match (rand, autn, mac) {
            (Some(rand), Some(autn), true) => Ok((rand, autn)),
            _ => Err(Error::Challenge),
        }
    }

    fn notify(&mut self, packet: &[u8], id: u8, attributes: &[u8]) -> Result<Step> {
        let (mut code, mut mac) = (None, None);
        for attribute in Attributes(attributes) {
            let (kind, body) = attribute?;
            match kind {
                AT_NOTIFICATION if body.len() == 2 && code.is_none() => {
                    code = Some(u16::from_be_bytes([body[0], body[1]]))
                }
                AT_MAC if value(body).is_ok() && mac.is_none() => mac = Some(&body[2..]),
                128.. => {}
                _ => return Err(Error::Challenge),
            }
        }
        // The P bit is set before a successful challenge and forbids AT_MAC.
        let early = code.ok_or(Error::Challenge)? & 0x4000 != 0;
        let reply = Packet::new(id, NOTIFICATION);
        match (&self.session, mac) {
            (_, None) if early => Ok(Step::Reply(reply.finish())),
            (Some(s), Some(mac)) if !early && authentic(packet, mac, &s.authentication) => {
                Ok(Step::Reply(reply.signed(&s.authentication)))
            }
            _ => Err(Error::Challenge),
        }
    }

    /// The SIM's result for the last challenge. Err is its plain refusal.
    pub(super) fn answer(&mut self, result: Result<Answer>) -> Result<Sensitive> {
        let packet = self.pending.take().ok_or(Error::Stale)?;
        let id = packet[1];
        let refused = || Packet::new(id, REJECT).finish();
        let keys = match result {
            Ok(Answer::Keys(keys)) => keys,
            Ok(Answer::Auts(auts)) if !self.resynced => {
                self.resynced = true;
                // AT_AUTS alone has no reserved octets.
                let mut reply = Packet::new(id, SYNC);
                let head = u16::from_be_bytes([auts[0], auts[1]]);
                reply.put(AT_AUTS, head, &auts[2..]);
                return Ok(reply.finish());
            }
            Ok(Answer::Auts(_)) | Err(_) => return Ok(refused()),
        };
        let session = self.derive(&keys);
        let mac = Attributes(&packet[8..])
            .flatten()
            .find(|a| a.0 == AT_MAC)
            .map(|a| &a.1[2..])
            .ok_or(Error::Challenge)?;
        if !authentic(&packet, mac, &session.authentication) {
            let Step::Reply(reply) = Self::refuse(id) else {
                return Err(Error::Challenge);
            };
            return Ok(reply);
        }
        let mut reply = Packet::new(id, CHALLENGE);
        reply.put(AT_RES, 8 * keys.res.len() as u16, &keys.res);
        let reply = reply.signed(&session.authentication);
        self.session = Some(session);
        Ok(reply)
    }

    /// RFC 4187 §7. The identity is the last one which was sent.
    fn derive(&self, keys: &Keys) -> Session {
        let mut master = digest::<Sha1>(&[&self.identity, &keys.ik[..], &keys.ck[..]]);
        let all = expand(&master);
        wipe(&mut master);
        // K_encr (16) only protects attributes which this peer never uses.
        Session {
            authentication: Secret::new(all[16..].first_chunk().unwrap_or(&[0; 16])),
            master: Secret::new(all[32..].first_chunk().unwrap_or(&[0; 64])),
        }
    }
}

#[cfg(all(test, feature = "lab"))]
#[path = "tests/eap.rs"]
mod tests;
