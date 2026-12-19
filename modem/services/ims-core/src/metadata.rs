//! Projection for the dispatcher. No raw REGISTER, credentials, device
//! features, user-agent string or packet body belong in the correlation copy.
use crate::binding::{items, local_endpoint};
use crate::sip::{digits, head, parse_cseq, single, token, unfold};
use crate::{
    accepted_route, binding_lifetime, headers_with_compact, matches_response, status, Error,
    MAX_HEADER,
};
use std::net::Ipv6Addr;

/// Input fields are already chosen by the owner of the actual request. This
/// projection is for local matching only and must never be submitted on a wire.
#[derive(Clone, Copy)]
pub struct RegisterMetadata<'a> {
    pub domain: &'a str,
    pub local: Ipv6Addr,
    pub via_port: u16,
    pub contact: &'a str,
    pub call_id: &'a str,
    pub sequence: u32,
    pub branch: u64,
    pub expires: u32,
}

/// Presence only. The public comparison copy cannot contain any extension
/// values supplied by the owner. Its markers must not be sent on the wire.
#[derive(Clone, Copy, Default)]
pub struct DeclaredHeaders {
    pub client: bool,
    pub verified: bool,
    pub access: bool,
}

impl RegisterMetadata<'_> {
    fn validate(&self) -> Result<crate::binding::Endpoint<'_>, Error> {
        let local = local_endpoint(self.contact)?;
        if local.address != self.local
            || !token(local.user)
            || local.user.len() > 255
            || self.local.is_unspecified()
            || self.local.is_multicast()
            || self.local.is_loopback()
            || self.local.to_ipv4_mapped().is_some()
            || self.via_port == 0
        {
            return Err(Error::InvalidContact);
        }
        if self.domain.is_empty()
            || self.domain.len() > 253
            || !self
                .domain
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
            || self.call_id.is_empty()
            || self.call_id.len() > 256
            || !self
                .call_id
                .bytes()
                .all(|c| c.is_ascii_graphic() && c != b',')
            || !(1..=i32::MAX as u32).contains(&self.sequence)
            || self.branch >= (1 << 48)
        {
            return Err(Error::InvalidContext);
        }
        Ok(local)
    }

    pub fn render(&self) -> Result<String, Error> {
        let local = self.validate()?;
        Ok(format!(
            concat!(
                "REGISTER sip:{} SIP/2.0\r\n",
                "Via: SIP/2.0/UDP [{}]:{};branch=z9hG4bK{:x};rport\r\n",
                "Call-ID: {}\r\nCSeq: {} REGISTER\r\nContact: <sip:{}@[{}]:{}>\r\n",
                "Expires: {}\r\nContent-Length: 0\r\n\r\n"
            ),
            self.domain,
            self.local,
            self.via_port,
            self.branch,
            self.call_id,
            self.sequence,
            local.user,
            local.address,
            local.port,
            self.expires
        ))
    }

    /// Full public header projection for a registration leg. Never pass this
    /// local comparison copy to a transport. Only the canonical dialog contact
    /// or its plain endpoint can appear here. No arbitrary extension fields.
    pub fn public_headers(&self, tag: u32) -> Result<String, Error> {
        self.public_projection(tag, DeclaredHeaders::default())
    }

    fn public_projection(&self, tag: u32, hints: DeclaredHeaders) -> Result<String, Error> {
        let endpoint = self.validate()?;
        let user = endpoint.user;
        if self.contact != crate::contact(user, self.local, endpoint.port)?
            && self.contact != format!("<sip:{user}@[{}]:{}>", self.local, endpoint.port)
        {
            return Err(Error::InvalidContact);
        }
        Ok(format!(
            concat!(
                "REGISTER sip:{domain} SIP/2.0\r\n",
                "Via: SIP/2.0/UDP [{local}]:{port};branch=z9hG4bK{branch:x};rport\r\n",
                "Max-Forwards: 70\r\nFrom: <sip:{user}@{domain}>;tag={tag:x}\r\n",
                "To: <sip:{user}@{domain}>\r\nCall-ID: {call}\r\nCSeq: {sequence} REGISTER\r\n",
                "Contact: {contact}\r\nExpires: {expires}\r\n",
                "Supported: path,sec-agree\r\nRequire: sec-agree\r\nProxy-Require: sec-agree\r\n",
                "{client}{verified}{access}User-Agent: A22x\r\n",
                "Allow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK,MESSAGE,OPTIONS,NOTIFY,REFER\r\n",
                "Content-Length: 0\r\n\r\n"
            ),
            domain = self.domain,
            local = self.local,
            port = self.via_port,
            branch = self.branch,
            user = user,
            tag = tag,
            client = if hints.client {
                "Security-Client: [public]\r\n"
            } else {
                ""
            },
            verified = if hints.verified {
                "Security-Verify: [public]\r\n"
            } else {
                ""
            },
            access = if hints.access {
                "P-Access-Network-Info: [public]\r\n"
            } else {
                ""
            },
            call = self.call_id,
            sequence = self.sequence,
            contact = self.contact,
            expires = self.expires
        ))
    }

    /// Increment CSeq only after all public fields have passed validation.
    pub fn next_public(&mut self, tag: u32) -> Result<String, Error> {
        self.next_declared(tag, DeclaredHeaders::default(), |_| {})
    }

    /// Validate before notifying the caller. Only a declared verification
    /// header produces the access-information observation.
    pub fn next_declared(
        &mut self,
        tag: u32,
        hints: DeclaredHeaders,
        observe: impl FnOnce(bool),
    ) -> Result<String, Error> {
        let next = Self {
            sequence: self.sequence.checked_add(1).ok_or(Error::Overflow)?,
            ..*self
        };
        let public = next.public_projection(tag, hints)?;
        if hints.verified {
            observe(hints.access);
        }
        self.sequence = next.sequence;
        Ok(public)
    }
}

/// Public identity and ordered Service-Route values for a new or replaced path.
/// This type deliberately omits Debug. It contains no raw response.
pub struct RegisteredFields {
    pub lifetime: u32,
    pub identity: String,
    pub routes: Vec<String>,
}

fn valid_uri(uri: &str, telephone: bool) -> bool {
    let Some((scheme, value)) = uri.split_once(':') else {
        return false;
    };
    (scheme.eq_ignore_ascii_case("sip") || (telephone && scheme.eq_ignore_ascii_case("tel")))
        && !value.is_empty()
        && uri
            .bytes()
            .all(|c| c.is_ascii_graphic() && !b"<>,\"".contains(&c))
}

fn route_uri(item: &str) -> Result<&str, Error> {
    let Some((label, rest)) = item.split_once('<') else {
        return Ok(item);
    };
    if !label.starts_with('"') && label.split_ascii_whitespace().any(|s| valid_uri(s, true)) {
        return Err(Error::Ambiguous);
    }
    let (uri, tail) = rest.split_once('>').ok_or(Error::InvalidHeader)?;
    if tail.contains(['<', '>']) || (!tail.trim().is_empty() && !tail.trim_start().starts_with(';'))
    {
        return Err(Error::InvalidHeader);
    }
    Ok(uri)
}

/// Convert only a complete matched 200 REGISTER into immutable public fields.
/// The dispatcher independently owns path admission, deadlines and acceptance.
/// A withdrawal cannot produce an active view.
pub fn registered_fields(metadata: &str, response: &str) -> Result<RegisteredFields, Error> {
    let end = response.strip_suffix("\r\n\r\n").ok_or(Error::Incomplete)?;
    if end.len() > MAX_HEADER
        || end != head(response)
        || status(response) != 200
        || !metadata.starts_with("REGISTER sip:")
        || metadata.len() > MAX_HEADER + 4
        || !metadata.ends_with("\r\n\r\n")
        || head(metadata).len() + 4 != metadata.len()
        || !matches_response(metadata, response)
    {
        return Err(Error::InvalidContext);
    }
    let h = unfold(end);
    for (n, line) in h.split("\r\n").enumerate() {
        if n >= 160
            || line.contains(['\r', '\n', '\0'])
            || (n > 0
                && !line
                    .split_once(':')
                    .is_some_and(|(key, _)| token(key.trim_end_matches([' ', '\t']))))
        {
            return Err(Error::InvalidHeader);
        }
    }
    let mut lengths = headers_with_compact(&h, "Content-Length");
    if lengths
        .next()
        .is_some_and(|s| s.is_empty() || s.len() > 8 || !s.bytes().all(|b| b == b'0'))
        || lengths.next().is_some()
    {
        return Err(Error::InvalidLength);
    }
    let contact = single(metadata, "Contact")?;
    if !matches!(parse_cseq(single(metadata, "CSeq")?), Some((n,"REGISTER")) if n > 0 && n <= i32::MAX as u32)
    {
        return Err(Error::InvalidRequest);
    }
    let ep = local_endpoint(contact)?;
    let domain = metadata
        .strip_prefix("REGISTER sip:")
        .and_then(|s| s.split_once(" SIP/2.0\r\n"))
        .ok_or(Error::InvalidRequest)?
        .0;
    if domain.is_empty()
        || domain.len() > 253
        || !domain
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
    {
        return Err(Error::InvalidRequest);
    }
    let expires = single(metadata, "Expires")?;
    if expires.len() > 10 || !digits(expires) {
        return Err(Error::InvalidExpiry);
    }
    let desired = expires.parse::<u32>().map_err(|_| Error::InvalidExpiry)?;
    if desired == 0 {
        return Err(Error::InvalidExpiry);
    }
    let lifetime = binding_lifetime(&h, contact, desired)?;
    let fallback = format!("sip:{}@{}", ep.user, domain);
    for field in headers_with_compact(&h, "P-Associated-URI") {
        for item in items(field, b',') {
            if !valid_uri(route_uri(item?.trim())?, true) {
                return Err(Error::InvalidHeader);
            }
        }
    }
    let service = accepted_route(&h, &fallback)?;
    if !valid_uri(service.identity, true) {
        return Err(Error::InvalidHeader);
    }
    if service.routes.len() > 64 {
        return Err(Error::TooMany);
    }
    let routes = service
        .routes
        .iter()
        .map(|value| {
            let route = value.trim();
            if route.bytes().any(|b| b.is_ascii_control()) || !valid_uri(route_uri(route)?, false) {
                return Err(Error::InvalidHeader);
            }
            Ok(route.to_owned())
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(RegisteredFields {
        lifetime,
        identity: service.identity.to_owned(),
        routes,
    })
}
