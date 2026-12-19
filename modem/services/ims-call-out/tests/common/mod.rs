#![allow(dead_code)]
use ims_call_out::*;
use std::net::Ipv6Addr;

pub const LOCAL: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
pub const PEER: (Ipv6Addr, u16) = (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 2), 4800);
pub const WB: &str = "m=audio 4800 RTP/AVP 113 99 100 101\r\na=rtpmap:99 AMR-WB/16000/1\r\na=fmtp:99 mode-set=0,3,3,8;octet-align=1\r\na=rtpmap:100 telephone-event/8000\r\na=rtpmap:101 telephone-event/16000\r\nb=RS:4294967295\r\nb=RR:123\r\n";
pub const NB: &str =
    "m=audio 4800 RTP/AVP 000 111\na=rtpmap:000 AMR/8000\na=rtpmap:111 telephone-event/8000\n";
pub const TEMPLATES: Templates<'static> = Templates {
    call_info: "a1<local>33",
    codec: "00cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
    codec_nb: "00dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
    dtmf: "000102030405",
    rtcp: "000091050000db010000aa",
    rtcp_mt: "0033445566778899aabbff",
    media_reset: "001111111111111111111111111111111111111111111111111111111111111111111111111111111111111111<mno>",
    media_tail: "0a<mno>",
    media_end: "002222222222222222222222222222222222222222222222222222222222222222222222222222222222222222<mno>",
};

pub fn owner(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 1,
    }
}

pub fn profile(slot: Slot, code: i64) -> Profile {
    Profile::from_hex(
        owner(slot),
        TEMPLATES,
        Some("home"),
        &[("other", 7), ("home", code)],
    )
    .unwrap()
}

pub fn start(profile: &Profile, body: &str, incoming: bool, strict: bool) -> Plan {
    media_start(profile, LOCAL, PEER, Some(body), incoming, strict).unwrap()
}

pub fn record(intent: &Intent, seq: u64, accepted: bool) -> String {
    let lane = if intent.binding.slot == Slot::One {
        0
    } else {
        1
    };
    let response = if accepted { "0080" } else { "0001" };
    format!(
        "{seq} test ipc{lane} 8001/2 {:04x}03{response}",
        intent.command as u16
    )
}

pub struct Driver {
    pub owner: Binding,
    pub state: State,
    pub now: u64,
    pub serial: u64,
    pub seq: u64,
}

impl Driver {
    pub fn new(slot: Slot) -> Self {
        let owner = owner(slot);
        Self {
            owner,
            state: State::new(owner),
            now: 0,
            serial: 0,
            seq: 10,
        }
    }

    pub fn begin(&mut self, plan: Plan) -> Intent {
        self.serial += 1;
        self.state
            .prepare(self.owner, self.serial, self.now, plan)
            .unwrap()
    }

    pub fn event(&mut self, event: Event<'_>) -> Update {
        self.state.observe(self.owner, self.now, event).unwrap()
    }

    pub fn sent(&mut self, token: Token) -> Update {
        self.event(Event::Sent {
            token,
            before_seq: self.seq,
        })
    }

    pub fn apply(&mut self, intent: &Intent, result: Verdict) -> Update {
        let token = intent.token;
        match result {
            Verdict::SendFailed => return self.event(Event::SendFailed(token)),
            Verdict::SendUnknown => return self.event(Event::SendUnknown(token)),
            _ => {}
        }
        let sent = self.sent(token);
        if intent.wait == Wait::Immediate {
            return sent;
        }
        assert!(matches!(sent, Update::Pending));
        if intent.wait == Wait::Delay || result == Verdict::Timeout {
            self.now = self.state.deadline_ns().unwrap();
            self.event(Event::Tick(token))
        } else {
            self.seq += 1;
            let line = record(intent, self.seq, result == Verdict::Accepted);
            self.event(Event::Record { token, line: &line })
        }
    }

    pub fn drive(&mut self, plan: Plan, mut inspect: impl FnMut(&Intent) -> Verdict) -> Report {
        let mut intent = self.begin(plan);
        loop {
            let result = inspect(&intent);
            match self.apply(&intent, result) {
                Update::Next(next) => intent = next,
                Update::Complete(report) => return report,
                Update::Pending => panic!("missing step"),
            }
        }
    }
}
