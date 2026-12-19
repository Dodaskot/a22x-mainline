// SPDX-License-Identifier: MIT
#![allow(dead_code)]
use a22x_mm_sim_state::*;
use a22x_profile_home::{Cut, Node};

pub const RUN: u64 = 1_000_000;
pub const NOW: u64 = 4_000_000_000;
pub const EPOCH: u32 = 17;
pub const SECOND: u64 = 1_000_000_000;

pub fn clocks(t: u64) -> Clocks {
    Clocks {
        boottime_ns: t,
        monotonic_ns: t - SECOND,
    }
}

pub fn input(witness: Witness, status: Status) -> Input {
    let radio = match status {
        Status::Ready => Radio {
            registration: 1,
            packet: 2,
            access: 1 << 14,
            ..Radio::new(LineState::Home, 1)
        },
        Status::Pin => Radio::new(LineState::Pin, 2),
        Status::Puk => Radio::new(LineState::Puk, 4),
        Status::Locked | Status::Blocked => Radio::new(LineState::Pin, 0),
        Status::Absent | Status::Error => Radio::new(LineState::Absent, 0),
        _ => Radio::new(LineState::Offline, 0),
    };
    Input {
        run_ns: RUN,
        witness,
        status,
        radio,
        ready: Readiness::default(),
    }
}

pub fn secondary(serial: u64, card_event: u64) -> Witness {
    Witness::Secondary(Generation {
        serial,
        card: CardKey {
            run_ns: RUN,
            epoch: 1,
            card_event,
        },
    })
}

pub fn ready(slot: Slot) -> Input {
    input(
        match slot {
            Slot::One => Witness::Primary(3),
            Slot::Two => secondary(1, 3),
        },
        Status::Ready,
    )
}

pub fn start(s: &mut State, slot: Slot) -> View {
    let _ = s.set_present(true, None).unwrap();
    let up = s.observe(EPOCH, NOW, ready(slot)).unwrap();
    s.confirm_export(up.export_sim.unwrap(), true)
        .unwrap()
        .new
        .unwrap()
}

pub fn held(v: View) -> Profile {
    let Witness::Secondary(g) = v.witness else {
        panic!()
    };
    Profile {
        owner: v.owner,
        card: g.card,
        home: None,
        work: Work::Held,
    }
}

pub fn guard(v: View) -> Guard {
    Guard {
        owner: v.owner,
        run_ns: v.run_ns,
        witness: v.witness,
        radio_off: false,
        ussd_waiting: false,
        profile: (v.owner.slot == Slot::Two).then(|| held(v)),
    }
}

pub fn sample(card: u64, event: u64, code: u8) -> Sample {
    Sample::parse(format!("version=2 run_ns={RUN} channel=195 boundary=2 card_event={card} cs_event=0 ps_event={event} epoch=1 events={event} status=READY cs=-1 ps={code} cs_act=-1 ps_act=33\n").as_bytes()).unwrap()
}

pub fn registered(s: &mut State, v: View, yes: bool) {
    let radio = if yes {
        ready(Slot::Two).radio
    } else {
        Radio {
            packet: 1,
            ..Radio::new(LineState::Searching, 1)
        }
    };
    let _ = s.update(v.owner, radio, v.ready).unwrap();
}

pub fn frames(s: &mut State, v: View, record: Sample, t: u64) -> usize {
    let mut count = 0;
    while let Some(ticket) = s.sim2_service_ready(v.owner, record, clocks(t)).unwrap() {
        let expected = [Effect::SmsDeviceReady, Effect::CallUnblock][count];
        assert_eq!(s.authorize(ticket, guard(v)).unwrap(), expected);
        s.complete(ticket, Outcome::Confirmed, t).unwrap();
        count += 1;
    }
    count
}

pub struct Port {
    pub t: u64,
    pub current: bool,
    pub answer: Option<Slot>,
    pub channel: Slot,
    pub wrong_card: bool,
    pub paired: bool,
    pub unavailable: bool,
    pub gap: bool,
}

impl Port {
    pub fn new(slot: Slot) -> Self {
        Self {
            t: NOW,
            current: true,
            answer: None,
            channel: slot,
            wrong_card: false,
            paired: false,
            unavailable: false,
            gap: false,
        }
    }
    pub fn step(
        &mut self,
        s: &mut State,
        v: View,
        ticket: Ticket,
        delivery: Delivery,
        allowed: bool,
    ) -> Result<Update, Error> {
        let mut entered = false;
        let claimed = ticket.effect() == Effect::Begin;
        let result = s.execute_home(
            ticket,
            guard(v),
            self,
            |_| {
                assert!(claimed);
                entered = true;
                delivery
            },
            |prefix| prefix == "00101",
            |_| allowed,
        );
        if result.is_ok() {
            assert_eq!(entered, claimed);
        }
        result
    }
}

impl Source for Port {
    fn clocks(&self) -> Clocks {
        clocks(self.t)
    }
    fn current(&self, _: &Cut) -> bool {
        self.current
    }
    fn read(&mut self, node: Node, dst: &mut [u8]) -> a22x_profile_home::Result<usize> {
        if self.unavailable {
            return Err(a22x_profile_home::Error::Unavailable);
        }
        let event = if self.wrong_card { 2 } else { 3 };
        let counters = |channel| match (self.paired, channel) {
            (true, 193) => (3, 5, 26),
            (true, 195) => (5, 9, 10),
            _ => (1, event, 4),
        };
        let row=match node {
            Node::State => "t_first=1 error=0 finished=0 blocked=0 stop=0\n".into(),
            Node::Head => format!("version=1 run_ns={RUN} control=2 source=2000000 head={} continuous=1\n",
                if self.answer.is_some(){11}else{10}),
            Node::Dual => [193,195].into_iter().map(|channel| {
                let (epoch, card, ps) = counters(channel);
                let boundary = epoch.max(2);
                format!("version=1 run_ns={RUN} channel={channel} boundary={boundary} card_event={card} cs_event=0 ps_event={ps} epoch={epoch} events={ps} status=READY cs=-1 ps=2 cs_act=-1 ps_act=33 gaps=0 card_ns=3000000 cs_ns=0 ps_ns=4000000\n")
            }).collect(),
            Node::Home => Slot::ALL.into_iter().zip([193,195]).map(|(slot,channel)| {
                let (epoch, card, _) = counters(channel);
                let (serial,phase,index) = if self.answer==Some(slot){ (1,3,11) } else { (0,0,0) };
                format!("version=1 run_ns={RUN} channel={channel} epoch={epoch} card_event={card} serial={serial} phase={phase} event={index}\n")
            }).collect(),
            Node::Sec => {
                // Assemble only a minimal test-network prefix in temporary memory.
                let label=self.channel as usize;
                let seq=if self.gap{12}else{11};
                let mut row=format!("{seq} 1 ipc{label} 0a02/2 06");
                for digit in b"00101".iter().copied().chain(std::iter::once(b'0')) {
                    use std::fmt::Write;
                    write!(&mut row,"{digit:02x}").unwrap();
                }
                row.push('\n');
                row
            }
        };
        dst[..row.len()].copy_from_slice(row.as_bytes());
        Ok(row.len())
    }
}

pub fn next(s: &mut State, v: View, t: u64) -> Option<Ticket> {
    match v.owner.slot {
        Slot::One => s.sim_identity(v.owner, false, t).unwrap(),
        Slot::Two => s.sim2_home_fallback(v.owner, held(v), t).unwrap(),
    }
}

pub fn begin(s: &mut State, v: View, p: &mut Port) -> Ticket {
    let inspect = next(s, v, p.t).unwrap();
    assert_eq!(inspect.effect(), Effect::Inspect);
    let _ = p
        .step(s, v, inspect, Delivery::NotAttempted, false)
        .unwrap();
    let begin = next(s, v, p.t).unwrap();
    assert_eq!(begin.effect(), Effect::Begin);
    let _ = p.step(s, v, begin, Delivery::Written, false).unwrap();
    begin
}
