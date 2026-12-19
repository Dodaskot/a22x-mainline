//! Terminating voice port for the registered IMS dispatcher.
//!
//! The ports owner consumes the dialog number before calling this port and
//! incorporates each SdpVersion observation before admitting another dialog.
//! The dispatcher keeps the pending INVITE queue, creates the MT driver once,
//! and transfers the established call to the group driver when requested.
#![forbid(unsafe_code)]

use a22x_ims_ports::{
    dispatch::{
        adapters::{incoming, incoming_sdp},
        mt,
    },
    Context, Entropy, Error, Incoming,
};
use std::net::Ipv6Addr;
use std::sync::Arc;

/// Stateless across calls and SIMs. The registration owner supplies all
/// mutable session data through the borrowed context of a single dialog.
#[derive(Default)]
pub struct State;

impl State {
    pub const fn new() -> Self {
        Self
    }
}

impl Incoming for State {
    fn incoming(
        &mut self,
        context: Context<'_>,
        invite: String,
        multi: bool,
        entropy: &mut dyn Entropy,
    ) -> Result<mt::Config, Error> {
        let owner = context.binding;
        if owner.generation == 0 || context.epoch == 0 || context.dialog == 0 {
            return Err(Error::Stale);
        }
        let reg = context.registration;
        let me: Ipv6Addr = reg.me.parse().map_err(|_| Error::InvalidArgs)?;
        if me.is_unspecified()
            || me.is_multicast()
            || me.is_loopback()
            || me.to_ipv4_mapped().is_some()
            || reg.port == 0
            || context.policy.ringing == 0
            || context.sdp_ver == 0
        {
            return Err(Error::InvalidArgs);
        }
        if context.sdp_ver == u64::MAX {
            return Err(Error::TooMany);
        }

        // Reserve the local tag (32 bits), BYE branch (48 bits) and CSeq
        // together. No second entropy request after an error or during BYE.
        let mut bytes = [0; 18];
        entropy.fill(owner, &mut bytes)?;
        let tag = u32::from_be_bytes(bytes[..4].try_into().unwrap());
        let mut branch = [0; 8];
        branch[2..].copy_from_slice(&bytes[4..10]);
        let sample = u64::from_be_bytes(bytes[10..].try_into().unwrap());
        // randint(100, 1000) has 901 equally likely outcomes. Discard the
        // incomplete final range without drawing again for this dialog.
        const COUNT: u64 = 901;
        if sample >= u64::MAX - u64::MAX % COUNT {
            return Err(Error::Aborted);
        }

        Ok(mt::Config {
            incoming: incoming::Config {
                owner,
                session: incoming_sdp::Session {
                    me,
                    sdp_id: context.sdp_id,
                    sdp_ver: context.sdp_ver,
                },
                tag: format!("a22x{tag:x}"),
                contact: reg.contact.into(),
                ringing_secs: context.policy.ringing.into(),
                multi,
            },
            invite,
            profile: Arc::clone(context.profile),
            pc: reg.port,
            security_verify: reg.server.into(),
            bye_branch: u64::from_be_bytes(branch),
            bye_cseq: 100 + (sample % COUNT) as u32,
        })
    }
}
