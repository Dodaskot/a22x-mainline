#![allow(dead_code)]
use a22x_ims_cp_driver::{cp, Binding, Driver, Output};
use std::net::Ipv6Addr;

pub const ONE: Binding = Binding {
    slot: cp::Slot::One,
    generation: 1,
};
pub const TWO: Binding = Binding {
    slot: cp::Slot::Two,
    generation: 1,
};
pub const LOCAL: Ipv6Addr = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
pub const PEER: (Ipv6Addr, u16) = (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 2), 4800);
pub const WB: &str = "m=audio 4800 RTP/AVP 99 100\r\na=rtpmap:99 AMR-WB/16000\r\na=rtpmap:100 telephone-event/16000\r\n";
pub const NB: &str = "m=audio 4800 RTP/AVP 92\r\na=rtpmap:92 AMR/8000\r\n";

// The same synthetic template data as the call_out host oracle.
pub fn profile(binding: Binding) -> cp::Profile {
    let templates = cp::Templates {
        call_info: "a1<local>33",
        codec: &format!("00{}", "cc".repeat(31)),
        codec_nb: &format!("00{}", "dd".repeat(31)),
        dtmf: "000102030405",
        rtcp: "000091050000db010000aa",
        rtcp_mt: "0033445566778899aabbff",
        media_reset: &format!("00{}<mno>", "11".repeat(44)),
        media_tail: "0a<mno>",
        media_end: &format!("00{}<mno>", "22".repeat(44)),
    };
    cp::Profile::from_hex(binding, templates, Some("home"), &[("home", 0x4321)]).unwrap()
}

pub fn record(intent: &cp::Intent, seq: u64, accept: bool) -> String {
    let lane = if intent.binding.slot == cp::Slot::One {
        0
    } else {
        1
    };
    let verdict = if accept { "0080" } else { "0001" };
    format!(
        "{seq} test ipc{lane} 8001/2 {:04x}03{verdict}",
        intent.command as u16
    )
}

pub fn one(mut out: Vec<Output>) -> Output {
    assert_eq!(out.len(), 1);
    out.pop().unwrap()
}

pub fn submit(out: Vec<Output>) -> cp::Intent {
    let Output::Submit(intent) = one(out) else {
        panic!("expected exactly one submit")
    };
    intent
}

pub fn report(out: Vec<Output>, expected: u64) -> cp::Report {
    let Output::Complete { serial, report } = one(out) else {
        panic!("expected one complete report")
    };
    assert_eq!(serial, expected);
    assert!(report.results().all(|r| r.token.serial == serial));
    report
}

pub struct Link {
    pub owner: Binding,
    pub driver: Driver,
    pub now: u64,
    pub wall: u64,
    pub seq: u64,
    pub serial: u64,
}

impl Link {
    pub fn new(owner: Binding) -> Self {
        Self {
            owner,
            driver: Driver::new(owner).unwrap(),
            now: 0,
            wall: 0x0102_0304_0506,
            seq: 10,
            serial: 0,
        }
    }

    pub fn enqueue(&mut self, plan: cp::Plan) -> u64 {
        self.serial += 1;
        self.driver
            .enqueue(self.owner, self.serial, self.now, plan)
            .unwrap();
        self.serial
    }

    pub fn pump(&mut self, event: Option<cp::Event<'_>>) -> Vec<Output> {
        self.driver
            .step(self.owner, self.now, self.wall, event)
            .unwrap()
    }

    pub fn begin(&mut self, plan: cp::Plan) -> cp::Intent {
        self.enqueue(plan);
        submit(self.pump(None))
    }

    pub fn sent(&mut self, token: cp::Token) -> Vec<Output> {
        self.pump(Some(cp::Event::Sent {
            token,
            before_seq: self.seq,
        }))
    }

    pub fn receipt(&mut self, intent: &cp::Intent, accepted: bool) -> Vec<Output> {
        self.seq += 1;
        let line = record(intent, self.seq, accepted);
        self.pump(Some(cp::Event::Record {
            token: intent.token,
            line: &line,
        }))
    }

    pub fn due(&mut self) -> Vec<Output> {
        self.now = self.driver.deadline_ns().unwrap();
        self.pump(None)
    }

    pub fn answer(&mut self, intent: &cp::Intent, result: cp::Verdict) -> Vec<Output> {
        let token = intent.token;
        match result {
            cp::Verdict::SendUnknown => return self.pump(Some(cp::Event::SendUnknown(token))),
            cp::Verdict::SendFailed => return self.pump(Some(cp::Event::SendFailed(token))),
            _ => {}
        }
        let sent = self.sent(token);
        if intent.wait == cp::Wait::Immediate {
            return sent;
        }
        assert!(sent.is_empty());
        if intent.wait == cp::Wait::Delay || result == cp::Verdict::Timeout {
            self.due()
        } else {
            self.receipt(intent, result == cp::Verdict::Accepted)
        }
    }

    pub fn run(
        &mut self,
        plan: cp::Plan,
        mut result: impl FnMut(&cp::Intent) -> cp::Verdict,
    ) -> Output {
        let mut current = self.begin(plan);
        loop {
            let verdict = result(&current);
            match one(self.answer(&current, verdict)) {
                Output::Submit(next) => {
                    assert_eq!(next.token.serial, current.token.serial);
                    assert_eq!(next.token.step, current.token.step + 1);
                    current = next;
                }
                terminal => return terminal,
            }
        }
    }
}
