#![allow(dead_code)]
use a22x_ims_adapters::{cp, outgoing as mo, sip, worker::Slot};
use a22x_ims_mo_driver::{Binding, Config, Driver, Input, Outcome, Output};
use std::sync::Arc;

pub const SECOND: u64 = 1_000_000_000;
pub const READY: u64 = 700_000_000;
pub const NUMBER: &str = "+12025550123";
pub const SDP: &str = "v=0\r\nc=IN IP6 2001:db8::8\r\nm=audio 4568 RTP/AVP 96\r\na=rtpmap:96 AMR/8000/1\r\na=sendrecv\r\n";
pub const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
pub const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};
pub const DIALOG: u64 = 1;

pub fn config(owner: Binding, multi: bool) -> Config {
    let empty = "00".repeat(32);
    let channel = format!("{}<mno>", "00".repeat(45));
    let templates = cp::Templates {
        call_info: "<local>",
        codec: &empty,
        codec_nb: &empty,
        dtmf: "00",
        rtcp: "91050000db010000",
        rtcp_mt: "91050000db010000",
        media_reset: &channel,
        media_tail: "00<mno>",
        media_end: &channel,
    };
    Config {
        session: mo::Session {
            me: "2001:db8::1".parse().unwrap(),
            port: 4321,
            pcscf: "2001:db8::2".parse().unwrap(),
            proxy_port: 5060,
            routes: vec!["<sip:initial.invalid;lr>".into()],
            identity: "sip:caller@example.invalid".into(),
            contact: "<sip:caller@[2001:db8::1]>".into(),
            server: "synthetic".into(),
            pani: Some("example".into()),
            rtp_port: cp::RTP,
            sdp_id: 7,
            call_id: 0xab,
            from_tag: 0xcd,
            fresh_branch: || 0x123,
        },
        normalized: Some(NUMBER.to_owned()),
        policy: sip::VoicePolicy::default(),
        multi,
        profile: Arc::new(cp::Profile::from_hex(owner, templates, None, &[]).unwrap()),
    }
}

pub fn response(status: u16, body: &str, extra: &str) -> String {
    let tag = if status == 100 { "" } else { ";tag=ef" };
    format!("SIP/2.0 {status} Example\r\nCall-ID: ab@a22x\r\nCSeq: 1 INVITE\r\nFrom: <sip:caller@example.invalid>;tag=cd\r\nTo: <tel:{NUMBER}>{tag}\r\nVia: SIP/2.0/UDP [2001:db8::1]:4321;branch=z9hG4bK123;rport\r\nContact: <sip:peer@example.invalid>\r\nRecord-Route: <sip:a.invalid;lr>, <sip:b.invalid;lr>\r\n{extra}Content-Length: {}\r\n\r\n{body}",body.len())
}
pub fn request(method: &str, seq: u32, body: &str, extra: &str) -> String {
    format!("{method} sip:caller@example.invalid SIP/2.0\r\nVia: SIP/2.0/UDP peer.invalid;branch=z9hG4bKfoo\r\nVia: SIP/2.0/UDP hop.invalid\r\nFrom: <sip:peer@example.invalid>;tag=ef\r\nTo: <sip:caller@example.invalid>;tag=cd\r\nCall-ID: ab@a22x\r\nCSeq: {seq} {method}\r\n{extra}Content-Length: {}\r\n\r\n{body}",body.len())
}

pub fn ok() -> String {
    response(200, SDP, "Session-Expires: 90;refresher=uac\r\n")
}

pub fn failure(out: &[Output]) -> bool {
    out.iter().any(|o| matches!(o, Output::Failed { .. }))
}
pub fn packet(out: &[Output]) -> &str {
    out.iter()
        .find_map(|o| {
            if let Output::Packet { text, .. } = o {
                Some(text.as_str())
            } else {
                None
            }
        })
        .unwrap()
}
pub fn reports(out: &[Output]) -> Vec<String> {
    out.iter()
        .filter_map(|o| {
            if let Output::Report(line) = o {
                Some(line.to_string())
            } else {
                None
            }
        })
        .collect()
}

/// Only inspect the opaque plan through its typed, in-memory state owner.
/// No data is sent anywhere and no transport acknowledgments are fabricated by the driver.
pub fn plan_event(owner: Binding, serial: u64, plan: cp::Plan) -> Option<String> {
    let mut cp = cp::State::new(owner);
    let first = cp.prepare(owner, serial, 0, plan).unwrap();
    match first.command {
        cp::Command::CallList => Some(
            first
                .data
                .get(5)
                .map_or_else(|| "list None".into(), |n| format!("list {n}")),
        ),
        cp::Command::CallInfo => Some("media start".into()),
        cp::Command::Media => Some("media stop".into()),
        cp::Command::Status | cp::Command::Activity => None,
        _ => panic!("unexpected plan"),
    }
}

pub struct Owner {
    pub driver: Driver,
    pub binding: Binding,
    pub now: u64,
    pub last_serial: u64,
}

impl Owner {
    pub fn new(binding: Binding, multi: bool) -> Self {
        let (driver, out) = Driver::new(binding, DIALOG, 0, config(binding, multi)).unwrap();
        assert!(out.is_empty());
        Self {
            driver,
            binding,
            now: READY,
            last_serial: 0,
        }
    }

    pub fn step(&mut self, input: Input<'_>) -> Vec<Output> {
        let out = self
            .driver
            .step(self.binding, DIALOG, self.now, input)
            .unwrap();
        let mut issued = 0;
        for item in &out {
            if let Output::Plan { serial, .. }
            | Output::Packet { serial, .. }
            | Output::Handoff { serial, .. } = item
            {
                assert_eq!(*serial, self.last_serial + 1);
                self.last_serial = *serial;
                assert_eq!(self.driver.pending(), Some(*serial));
                issued += 1;
            }
        }
        assert!(issued <= 1);
        out
    }
    pub fn complete(&mut self, outcome: Outcome) -> Vec<Output> {
        let serial = self.driver.pending().unwrap();
        self.step(Input::Complete { serial, outcome })
    }
    pub fn confirm(&mut self) -> Vec<Output> {
        self.complete(Outcome::Confirmed)
    }

    pub fn prepare(&mut self) {
        assert!(matches!(
            &self.step(Input::Tick)[..],
            [Output::Plan { serial: 1, .. }]
        ));
        assert!(matches!(
            &self.confirm()[..],
            [Output::Plan { serial: 2, .. }]
        ));
        assert!(matches!(&self.confirm()[..], [Output::Inviting]));
        assert!(self.driver.awaiting_permit());
        assert_eq!(self.driver.pending(), None);
    }
    pub fn invite(&mut self) {
        self.prepare();
        let out = self.step(Input::Permit(true));
        assert!(packet(&out).starts_with("INVITE "));
        assert!(self.confirm().is_empty());
    }
    pub fn active(&mut self) -> Vec<Output> {
        self.invite();
        let out = self.step(Input::Packet(&ok()));
        assert!(packet(&out).starts_with("ACK "));
        for _ in 0..2 {
            assert!(matches!(&self.confirm()[..], [Output::Plan { .. }]));
        }
        let out = self.confirm();
        assert_eq!(reports(&out), ["active"]);
        out
    }
    pub fn finish(&mut self) {
        while self.driver.pending().is_some() {
            let out = self.confirm();
            assert!(reports(&out).is_empty());
            assert!(!failure(&out));
        }
    }
}
