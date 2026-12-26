//! Project the registered context into the existing dialog drivers.
//! Nothing here executes a plan, issues permission or generates entropy.
use super::{dispatch, sip, Arc, Binding, Error, View, SECOND};
use dispatch::{
    adapters::{incoming, incoming_sdp, outgoing},
    cp, group, mo, mt, multi,
};

/// The underlying cp::Profile has a private binding. Construct it here once
/// with its binding rather than accepting a potentially mismatched Arc.
pub struct VoiceProfile {
    owner: Binding,
    profile: Arc<cp::Profile>,
}
impl VoiceProfile {
    pub fn from_templates(
        owner: Binding,
        templates: cp::Templates<'_>,
        home: Option<&str>,
        carriers: &[(&str, i64)],
    ) -> Result<Self, Error> {
        if owner.generation == 0 {
            return Err(Error::Stale);
        }
        let profile = cp::Profile::from_hex(owner, templates, home, carriers)
            .map_err(|_| Error::InvalidArgs)?;
        Ok(Self {
            owner,
            profile: Arc::new(profile),
        })
    }
}

/// Exactly one fresh set per outgoing dialog. The callback is forwarded
/// unchanged to the existing driver and is never called by the projection.
pub struct OutgoingFields {
    pub sdp_id: u64,
    pub call_id: u64,
    pub from_tag: u32,
    pub fresh_branch: fn() -> u64,
    pub access: Option<String>,
}

/// The owner maintains the SDP version and correlates Output::SdpVersion.
pub struct IncomingFields {
    pub sdp_id: u64,
    pub sdp_version: u64,
    pub tag: String,
    pub bye_branch: u64,
    pub bye_cseq: u32,
}

impl View<'_> {
    /// Pass the owning dial plan's result verbatim, including an explicit
    /// None when the destination cannot be normalized.
    pub fn outgoing_config(
        &self,
        profile: &VoiceProfile,
        fields: OutgoingFields,
        normalized: Option<String>,
        multi: bool,
    ) -> Result<mo::Config, Error> {
        let reg = self.registration_fields();
        let c = &self.0.context;
        if profile.owner != c.owner {
            return Err(Error::Stale);
        }
        if fields.access.as_ref().is_some_and(|s| {
            s.is_empty() || s.len() > 2048 || s.bytes().any(|c| c.is_ascii_control())
        }) {
            return Err(Error::InvalidArgs);
        }
        Ok(mo::Config {
            session: outgoing::Session {
                me: c.local,
                // Advertise the same protected receiving port as REGISTER.
                port: c.policy.server,
                pcscf: self.0.path.peer,
                proxy_port: reg.proxy_port,
                routes: reg.routes.to_owned(),
                identity: reg.identity.to_owned(),
                contact: reg.contact.to_owned(),
                server: reg.server.to_owned(),
                pani: fields.access,
                rtp_port: cp::RTP,
                sdp_id: fields.sdp_id,
                call_id: fields.call_id,
                from_tag: fields.from_tag,
                fresh_branch: fields.fresh_branch,
            },
            normalized,
            policy: c.policy,
            multi,
            profile: Arc::clone(&profile.profile),
        })
    }

    pub fn incoming_config(
        &self,
        profile: &VoiceProfile,
        fields: IncomingFields,
        invite: String,
        multi: bool,
    ) -> Result<mt::Config, Error> {
        let reg = self.registration_fields();
        let c = &self.0.context;
        if profile.owner != c.owner {
            return Err(Error::Stale);
        }
        if fields.tag.is_empty()
            || fields.tag.len() > 256
            || !fields
                .tag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".!%*_+~'-".contains(&b))
            || fields.bye_branch >= 1u64 << 48
            || fields.bye_cseq >= 1u32 << 31
            || fields.sdp_version == u64::MAX
            || !invite.starts_with("INVITE ")
            || invite.len() > sip::MAX_HEADER + 4 + sip::MAX_BODY
            || invite.contains('\0')
        {
            return Err(Error::InvalidArgs);
        }
        Ok(mt::Config {
            incoming: incoming::Config {
                owner: c.owner,
                session: incoming_sdp::Session {
                    me: c.local,
                    sdp_id: fields.sdp_id,
                    sdp_ver: fields.sdp_version,
                },
                tag: fields.tag,
                contact: reg.contact.to_owned(),
                ringing_secs: u32::from(c.policy.ringing),
                multi,
            },
            invite,
            profile: Arc::clone(&profile.profile),
            pc: reg.port,
            security_verify: reg.server.to_owned(),
            bye_branch: fields.bye_branch,
            bye_cseq: fields.bye_cseq,
        })
    }

    pub fn group_path(&self, last_serial: u64) -> Result<group::Config, Error> {
        if last_serial == u64::MAX {
            return Err(Error::TooMany);
        }
        let reg = self.registration_fields();
        Ok(group::Config {
            last_serial,
            path: multi::Config {
                me: self.0.context.local,
                pc: reg.port,
                contact: reg.contact.to_owned(),
                server: reg.server.to_owned(),
                ringing_ns: u64::from(self.0.context.policy.ringing) * SECOND,
            },
        })
    }
}
