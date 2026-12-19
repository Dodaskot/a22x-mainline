use a22x_ims_adapters::{cp, incoming, incoming_sdp, worker::Slot};
use a22x_ims_mt_driver::{Binding, Config};
use std::sync::Arc;

pub fn owner(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 7,
    }
}

pub fn config(owner: Binding, invite: String, multi: bool) -> Config {
    // All values are synthetic. Templates contain only structural placeholders.
    let codec = "00".repeat(29);
    let channel = format!("{}<mno>", "00".repeat(45));
    let templates = cp::Templates {
        call_info: "<local>",
        codec: &codec,
        codec_nb: &codec,
        dtmf: "00",
        rtcp: "91050000db010000",
        rtcp_mt: "0000000000000000",
        media_reset: &channel,
        media_tail: "00<mno>",
        media_end: &channel,
    };
    let lane = owner.slot.number();
    Config {
        incoming: incoming::Config {
            owner,
            tag: "a22x1".into(),
            contact: "<sip:local@example.invalid>".into(),
            ringing_secs: incoming::DEFAULT_RINGING_SECS,
            multi,
            session: incoming_sdp::Session {
                me: format!("2001:db8::{lane}").parse().unwrap(),
                sdp_id: 42 + u64::from(lane),
                sdp_ver: 1,
            },
        },
        invite,
        profile: Arc::new(cp::Profile::from_hex(owner, templates, None, &[]).unwrap()),
        pc: 5060,
        security_verify: "example".into(),
        bye_branch: 1,
        bye_cseq: 101,
    }
}
