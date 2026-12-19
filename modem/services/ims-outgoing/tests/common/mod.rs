#![allow(dead_code)]
#[rustfmt::skip]
#[path = "../../../ims-mo-driver/tests/common/mod.rs"]
pub mod fixture;
use a22x_ims_outgoing::{
    dispatch::{adapters::sip, cp, mo, ussi},
    Binding, Calls, Context, DialPlan, Error, Outgoing,
};
use fixture::*;
use std::sync::Arc;

pub const PLANS: &[u8] = br#"<serviceproviders>
    <country code="us"><network-id mcc="001" mnc="01"/></country>
    <country code="ca"><network-id mcc="001" mnc="02"/></country>
</serviceproviders>"#;

pub fn formatting(number: &str, region: &str) -> Option<String> {
    (matches!(region, "US" | "CA") && number == &NUMBER[2..]).then(|| format!("+1{number}"))
}

pub fn seed(_: Binding, dest: &mut [u8]) -> Result<(), Error> {
    match dest.len() {
        4 => dest.copy_from_slice(&7_u32.to_be_bytes()),
        12 => {
            dest[..8].copy_from_slice(&0xab_u64.to_be_bytes());
            dest[8..].copy_from_slice(&0xcd_u32.to_be_bytes());
        }
        _ => return Err(Error::InvalidArgs),
    }
    Ok(())
}

pub fn registration(routes: &[String]) -> ussi::Registration<'_> {
    ussi::Registration {
        identity: "sip:caller@example.invalid",
        contact: "<sip:caller@[2001:db8::1]>",
        domain: "example.invalid",
        server: "synthetic",
        me: "2001:db8::1",
        port: 4321,
        pcscf: "2001:db8::2",
        proxy_port: 5060,
        routes,
    }
}

pub fn context<'a>(
    binding: Binding,
    profile: &'a Arc<cp::Profile>,
    routes: &'a [String],
) -> Context<'a> {
    Context {
        binding,
        epoch: 1,
        dialog: DIALOG,
        now_ns: READY,
        profile,
        ps: 4322,
        policy: sip::VoicePolicy::default(),
        sdp_id: 7,
        sdp_ver: 2,
        registration: registration(routes),
    }
}

pub fn owner(binding: Binding, multi: bool, version: u64) -> Owner {
    let source = config(binding, multi);
    let mut ctx = context(binding, &source.profile, &source.session.routes);
    ctx.sdp_ver = version;
    let mut calls = Calls::new(Arc::new(DialPlan::default()), formatting, || 0x123);
    let cfg = calls.outgoing(ctx, NUMBER, multi, &mut seed).unwrap();
    assert!(Arc::ptr_eq(&source.profile, &cfg.profile));
    let (driver, initial) =
        mo::Driver::new_with_sdp_version(binding, DIALOG, 0, cfg, ctx.sdp_ver).unwrap();
    assert!(initial.is_empty());
    Owner {
        driver,
        binding,
        now: READY,
        last_serial: 0,
    }
}
