// SPDX-License-Identifier: GPL-2.0-or-later
//! REGISTER composition. ims-core renders everything except the credentials.
//! This module appends Authorization at the position ims.py uses.
use crate::{
    agreement::Client,
    secret::Sensitive,
    sip::{self, RegisterFields, RegisterPath, REGISTER_TRAILER},
    Error, Result,
};
use std::net::Ipv6Addr;

/// Constant for one generation of the line.
pub(crate) struct Line {
    pub(crate) home: String,
    pub(crate) domain: String,
    /// Where to register, if not in the home domain of TS 23.003. The
    /// identities stay in that one (stock RegistrationUtils does the same).
    pub(crate) registrar: Option<Box<str>>,
    pub(crate) policy: sip::VoicePolicy,
}

impl Line {
    pub(crate) fn registrar(&self) -> &str {
        self.registrar.as_deref().unwrap_or(&self.domain)
    }
    pub(crate) fn uri(&self) -> String {
        format!("sip:{}", self.registrar())
    }
    pub(crate) fn private(&self, user: &str) -> String {
        format!("{user}@{}", self.domain)
    }
}

/// One Call-ID and From tag, from the first offer to the withdrawal.
pub(crate) struct Identity {
    pub(crate) local: Ipv6Addr,
    pub(crate) advertised: Vec<Ipv6Addr>,
    pub(crate) call: String,
    pub(crate) tag: String,
    pub(crate) sequence: u32,
}

pub(crate) struct Verify<'a> {
    pub(crate) peer: Ipv6Addr,
    pub(crate) server: &'a str,
    pub(crate) equipment: Option<&'a str>,
    pub(crate) smsip: bool,
}

/// One transaction. Its retransmissions are identical, including the access
/// network value which was current at the first one.
pub(crate) struct Tx {
    prefix: Sensitive,
    authorization: Sensitive,
    /// What the dispatcher matches with. It has no credentials.
    pub(crate) metadata: Sensitive,
    pub(crate) sequence: u32,
    pub(crate) branch: u64,
    /// None until it is resolved. Only a protected request waits for it.
    pub(crate) access: Option<Option<String>>,
    /// Its Contact names SMS over IMS.
    pub(crate) smsip: bool,
}

pub(crate) struct Leg<'a> {
    pub(crate) line: &'a Line,
    pub(crate) identity: &'a mut Identity,
    pub(crate) user: &'a str,
    pub(crate) client: Client,
    pub(crate) expires: u32,
    pub(crate) branch: u64,
}

impl Leg<'_> {
    pub(crate) fn build(self, verify: Option<Verify<'_>>, authorization: String) -> Result<Tx> {
        let sequence = self.identity.sequence + 1;
        let (line, id) = (self.line, &*self.identity);
        let client = self.client.header();
        let protected = verify.is_some();
        let smsip = verify.as_ref().is_some_and(|v| v.smsip);
        let prefix = RegisterFields {
            home: &line.home,
            registrar: line.registrar.as_deref(),
            user: self.user,
            local: id.local,
            policy: line.policy,
            call_id: &id.call,
            tag: &id.tag,
            sequence,
            branch: self.branch,
            expires: self.expires,
            client: &client,
        }
        .prefix(match &verify {
            None => RegisterPath::Offer,
            Some(v) => RegisterPath::Protected {
                peer: v.peer,
                advertised: &id.advertised,
                verify: v.server,
                access: None,
                equipment: v.equipment,
                smsip: v.smsip,
            },
        })
        .map_err(|_| Error::Refused)?;
        let contact =
            sip::contact(self.user, id.local, line.policy.server).map_err(|_| Error::Refused)?;
        let metadata = sip::RegisterMetadata {
            domain: &line.domain,
            local: id.local,
            via_port: if protected { line.policy.server } else { 5060 },
            contact: &contact,
            call_id: &id.call,
            sequence,
            branch: self.branch,
            expires: self.expires,
        }
        .render()
        .map_err(|_| Error::Refused)?;
        self.identity.sequence = sequence;
        Ok(Tx {
            prefix: prefix.into(),
            authorization: authorization.into(),
            metadata: metadata.into(),
            sequence,
            branch: self.branch,
            access: (!protected).then_some(None),
            smsip,
        })
    }

    /// The unprotected first request, which only asks for a challenge.
    pub(crate) fn offer(self) -> Result<Tx> {
        let (private, domain) = (self.line.private(self.user), self.line.registrar());
        let authorization = format!(
            "Digest username=\"{private}\",realm=\"{domain}\",uri=\"sip:{domain}\",\
             nonce=\"\",response=\"\""
        );
        self.build(None, authorization)
    }
}

impl Tx {
    pub(crate) fn text(&self) -> Sensitive {
        let access = match &self.access {
            Some(Some(value)) => format!("P-Access-Network-Info: {value}\r\n"),
            _ => String::new(),
        };
        let parts: [&[u8]; 6] = [
            &self.prefix,
            access.as_bytes(),
            b"Authorization: ",
            &self.authorization,
            b"\r\n",
            REGISTER_TRAILER.as_bytes(),
        ];
        let mut out = Vec::with_capacity(parts.iter().map(|p| p.len()).sum());
        for part in parts {
            out.extend_from_slice(part);
        }
        Sensitive::new(out)
    }

    pub(crate) fn matches(&self, response: &str) -> bool {
        sip::matches_response(self.metadata.text(), response)
    }

    /// RFC 3261 §8.1.3.1: a transaction which timed out is treated as if it
    /// had received this status. Nothing on the network sent it.
    pub(crate) fn local_failure(&self, code: u16, reason: &str) -> String {
        let field = |name| sip::header(self.prefix.text(), name);
        format!(
            "SIP/2.0 {code} {reason}\r\nVia: {}\r\nFrom: {}\r\nTo: {}\r\nCall-ID: {}\r\n\
             CSeq: {}\r\nContent-Length: 0\r\n\r\n",
            field("Via"),
            field("From"),
            field("To"),
            field("Call-ID"),
            field("CSeq"),
        )
    }
}

/// A REGISTER final without its body, which no consumer reads. The strict
/// grant parser behind the scheduler only takes a complete, empty message.
pub(crate) fn without_body(response: &str) -> Option<String> {
    let (head, _) = response.split_once("\r\n\r\n")?;
    let mut out = String::with_capacity(head.len() + 4);
    let mut skip = false;
    for line in head.split("\r\n") {
        // A folded line continues the header above it.
        if !line.starts_with([' ', '\t']) {
            let name = line.split(':').next().unwrap_or_default().trim_end();
            skip = name.eq_ignore_ascii_case("content-length") || name.eq_ignore_ascii_case("l");
        }
        if !skip {
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    out.push_str("\r\n");
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_final_keeps_every_header_except_its_length() {
        let text = "SIP/2.0 200 OK\r\nVia: a\r\nContent-Length : 3\r\nl:\r\n 3\r\nCSeq: 1 REGISTER\r\n\r\nabc";
        assert_eq!(
            without_body(text).unwrap(),
            "SIP/2.0 200 OK\r\nVia: a\r\nCSeq: 1 REGISTER\r\n\r\n"
        );
        assert!(without_body("SIP/2.0 200 OK\r\nVia: a\r\n").is_none());
    }
}
