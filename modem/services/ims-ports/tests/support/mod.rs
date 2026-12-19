#![allow(dead_code)]
use a22x_ims_ports::{
    dispatch::{adapters::sip::VoicePolicy, cp, ussi},
    *,
};

pub const A: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
pub const B: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};
pub const C: Binding = Binding {
    slot: Slot::One,
    generation: 8,
};
pub const ME: &str = "2001:db8::1";
pub const PEER: &str = "2001:db8::2";
pub const CONTACT: &str = "<sip:test@[2001:db8::1]:5080>";
pub const ID: &str = "sip:test@ims.invalid";
pub const HOME: &str = "test";
pub const ROWS: &[(&str, &str)] = &[(HOME, "online")];

pub fn view(owner: Binding, epoch: u64, until_ns: u64) -> ProfileView<'static> {
    ProfileView {
        binding: owner,
        epoch,
        until_ns,
        registration: ussi::Registration {
            identity: ID,
            me: ME,
            domain: "ims.invalid",
            pcscf: PEER,
            server: "synthetic",
            contact: CONTACT,
            port: 5070,
            proxy_port: 5081,
            routes: &[],
        },
        ps: 5080,
        policy: VoicePolicy {
            client: 5070,
            server: 5080,
            ..VoicePolicy::default()
        },
        home: HOME,
    }
}

pub fn session() -> Session {
    Session::new(
        ME.parse().unwrap(),
        PEER.parse().unwrap(),
        Some("2001:db8::3".parse().unwrap()),
    )
    .unwrap()
}

pub fn ready(registered: bool) -> Availability {
    Availability {
        network: Network {
            lte: true,
            session: Some(session()),
        },
        registered,
        cs_return_until_ns: None,
    }
}

pub fn templates() -> cp::Templates<'static> {
    cp::Templates{
        call_info:"00<local>ff",
        codec:"0000000000000000000000000000000000000000000000000000000000000000",
        codec_nb:"0000000000000000000000000000000000000000000000000000000000000000",
        dtmf:"00",
        rtcp:"91050000db010000",
        rtcp_mt:"0000000000000000",
        media_reset:"000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000<mno>",
        media_tail:"00<mno>",
        media_end:"000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000<mno>",
    }
}

#[derive(Default)]
pub struct Random;
impl Entropy for Random {
    fn fill(&mut self, binding: Binding, bytes: &mut [u8]) -> Result<(), Error> {
        bytes.fill(binding.slot.number());
        Ok(())
    }
}

pub struct Recorder {
    pub verdict: Outcome,
    pub writes: Vec<(Key, u64, Source, bool, String)>,
}
impl Default for Recorder {
    fn default() -> Self {
        Self {
            verdict: Outcome::Confirmed,
            writes: vec![],
        }
    }
}
impl Inline for Recorder {
    fn submit(
        &mut self,
        key: Key,
        epoch: u64,
        source: Source,
        answer: bool,
        packet: &str,
    ) -> Outcome {
        assert!(!self.writes.iter().any(|(old, ..)| *old == key));
        self.writes
            .push((key, epoch, source, answer, packet.into()));
        self.verdict
    }
}
