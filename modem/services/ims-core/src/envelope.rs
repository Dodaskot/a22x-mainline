use crate::sip::{digits, token};
use crate::{instance_parameter, registration_domain, Error, VoicePolicy, MAX_HEADER, MMTEL_ICSI};
use std::fmt::Write;
use std::net::Ipv6Addr;

/// Public SIP Contact used for dialogs and subscriptions. It advertises
/// audio/MMTel only. Optional device features are scoped to protected REGISTER.
pub fn contact(user: &str, local: Ipv6Addr, server: u16) -> Result<String, Error> {
    if !token(user)
        || user.len() > 255
        || server == 0
        || local.is_unspecified()
        || local.is_multicast()
    {
        return Err(Error::InvalidContact);
    }
    Ok(format!(
        "<sip:{user}@[{local}]:{server}>;audio;+g.3gpp.icsi-ref=\"{MMTEL_ICSI}\""
    ))
}

/// This enum describes an already selected path. Its creator owns the actual
/// negotiation and must independently verify the protected transport.
pub enum RegisterPath<'a> {
    Offer,
    Protected {
        peer: Ipv6Addr,
        advertised: &'a [Ipv6Addr],
        verify: &'a str,
        access: Option<&'a str>,
        equipment: Option<&'a str>,
    },
}

/// Values supplied by the owning worker. Neither generation of identifiers nor
/// an external challenge operation is performed here.
pub struct RegisterFields<'a> {
    pub home: &'a str,
    pub user: &'a str,
    pub local: Ipv6Addr,
    pub policy: VoicePolicy,
    pub call_id: &'a str,
    pub tag: &'a str,
    pub sequence: u32,
    pub branch: u64,
    pub expires: u32,
    pub client: &'a str,
}

pub const REGISTER_TRAILER: &str = concat!(
    "User-Agent: A22x\r\n",
    "Allow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK,MESSAGE,OPTIONS,NOTIFY,REFER\r\n",
    "Content-Length: 0\r\n\r\n"
);

fn clean(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 2048
        && value.bytes().all(|c| c == b' ' || c.is_ascii_graphic())
}

impl RegisterFields<'_> {
    /// Build only the non-credential prefix. The owner appends its own external
    /// authorization field and REGISTER_TRAILER. A prefix is not a request.
    pub fn prefix(&self, path: RegisterPath<'_>) -> Result<String, Error> {
        self.policy.next_client(self.policy.client)?;
        let domain = registration_domain(self.home)?;
        if !self.user.starts_with(self.home)
            || !digits(self.user)
            || !clean(self.call_id)
            || self.call_id.contains([' ', ','])
            || !token(self.tag)
            || self.tag.len() > 255
            || self.sequence == 0
            || self.sequence > i32::MAX as u32
            || self.branch >= 1u64 << 48
            || !clean(self.client)
        {
            return Err(Error::InvalidContext);
        }
        let mut own = contact(self.user, self.local, self.policy.server)?;
        let mut extra = format!("Security-Client: {}\r\n", self.client);
        let port = match path {
            RegisterPath::Offer => 5060,
            RegisterPath::Protected {
                peer,
                advertised,
                verify,
                access,
                equipment,
            } => {
                if !advertised.contains(&peer)
                    || !clean(verify)
                    || peer.is_unspecified()
                    || peer.is_multicast()
                    || peer.is_loopback()
                    || peer.to_ipv4_mapped().is_some()
                {
                    return Err(Error::InvalidContext);
                }
                write!(extra, "Security-Verify: {verify}\r\n").map_err(|_| Error::Overflow)?;
                if let Some(value) = access {
                    if !clean(value) {
                        return Err(Error::InvalidHeader);
                    }
                    write!(extra, "P-Access-Network-Info: {value}\r\n")
                        .map_err(|_| Error::Overflow)?;
                }
                if let Some(value) = equipment {
                    own.push_str(&instance_parameter(value)?);
                }
                self.policy.server
            }
        };
        let user = self.user;
        let out = format!(
            concat!(
                "REGISTER sip:{} SIP/2.0\r\n",
                "Via: SIP/2.0/UDP [{}]:{};branch=z9hG4bK{:x};rport\r\nMax-Forwards: 70\r\n",
                "From: <sip:{}@{}>;tag={}\r\nTo: <sip:{}@{}>\r\n",
                "Call-ID: {}\r\nCSeq: {} REGISTER\r\nContact: {}\r\nExpires: {}\r\n",
                "Supported: path,sec-agree\r\nRequire: sec-agree\r\nProxy-Require: sec-agree\r\n{}"
            ),
            domain,
            self.local,
            port,
            self.branch,
            user,
            domain,
            self.tag,
            user,
            domain,
            self.call_id,
            self.sequence,
            own,
            self.expires,
            extra
        );
        if out.len() + REGISTER_TRAILER.len() > MAX_HEADER {
            return Err(Error::TooLarge);
        }
        Ok(out)
    }
}
