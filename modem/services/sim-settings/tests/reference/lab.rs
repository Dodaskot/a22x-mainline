// SPDX-License-Identifier: GPL-2.0-or-later
use super::cases::{line, START, STEP};
use a22x_sim_observation::{Clocks, Context as DomainContext, DomainReply, Slot2Domains};
use a22x_sim_settings::*;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{self, Cursor, Read, Write};
use std::rc::Rc;

pub const BINDING: Binding = Binding {
    slot: Slot::Two,
    generation: 2,
};
pub const KEY: CardKey = CardKey {
    run_ns: 9,
    epoch: 1,
    card_event: 1,
};

pub fn sample(status: &str, epoch: u64, events: u64) -> Observation {
    Observation::parse(format!(
        "version=2 run_ns=9 channel=195 boundary={epoch} card_event={epoch} cs_event=0 ps_event=0 epoch={epoch} events={events} status={status} cs=-1 ps=-1 cs_act=-1 ps_act=-1\n"
    ).as_bytes()).unwrap()
}
pub fn ready() -> Observation {
    sample("READY", 1, 1)
}

type Buffer = Rc<RefCell<Vec<Vec<u8>>>>;
pub struct Handle {
    input: Cursor<Vec<u8>>,
    output: Buffer,
    endpoint: Endpoint,
    short: Option<usize>,
}
impl Read for Handle {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        assert_eq!(self.endpoint, Endpoint::Response);
        assert_eq!(data.len(), 513);
        self.input.read(data)
    }
}
impl Write for Handle {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        assert_eq!(self.endpoint, Endpoint::Request);
        assert_eq!(data.len(), 56);
        assert!((1..=3).contains(&data[40]));
        assert!(data[41..].iter().all(|&b| b == 0));
        self.output.borrow_mut().push(data.to_vec());
        Ok(self.short.unwrap_or(data.len()))
    }
    fn flush(&mut self) -> io::Result<()> {
        panic!("one write per diagnostic")
    }
}

pub struct Memory {
    pub now: u64,
    // Clock samples keyed to the number of opened handles.
    pub ticks: RefCell<VecDeque<(usize, u64)>>,
    pub fresh: Option<Observation>,
    pub checks: VecDeque<Option<Observation>>,
    pub checked: u32,
    pub notes: Vec<Note>,
    pub output: Buffer,
    pub short: Option<usize>,
    pub raw: Option<Vec<u8>>,
    pub enabled: bool,
    pub pending: bool,
    pub opens: Vec<Endpoint>,
    pub delay: u64,
    pub fail: Option<Endpoint>,
}
impl Port for Memory {
    type Handle = Handle;
    fn note(&mut self, note: Note) {
        self.notes.push(note);
    }
    fn boottime_ns(&self) -> u64 {
        let mut ticks = self.ticks.borrow_mut();
        if ticks.front().is_some_and(|(n, _)| *n == self.opens.len()) {
            return ticks.pop_front().unwrap().1;
        }
        self.now
    }
    fn crosscheck(&mut self) -> Option<Observation> {
        self.checked += 1;
        self.checks.pop_front().unwrap_or(self.fresh)
    }
    fn open(&mut self, endpoint: Endpoint) -> io::Result<Opened<Handle>> {
        self.opens.push(endpoint);
        self.now += self.delay;
        if Some(endpoint) == self.fail {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let (mode, bytes) = match endpoint {
            Endpoint::Request => (0o100200, vec![]),
            Endpoint::Response => {
                let writes = self.output.borrow();
                let last = writes.last().unwrap();
                let issued = u64::from_le_bytes(last[32..40].try_into().unwrap());
                let input = self.raw.take().unwrap_or_else(|| {
                    line(last[40], issued, self.pending, self.enabled).into_bytes()
                });
                (0o100400, input)
            }
        };
        Ok(Opened {
            handle: Handle {
                input: Cursor::new(bytes),
                output: self.output.clone(),
                endpoint,
                short: self.short,
            },
            endpoint,
            mode,
            uid: 0,
            no_follow: true,
            close_on_exec: true,
        })
    }
}
pub struct Lab {
    pub monitor: Monitor,
    pub port: Memory,
    pub ctx: Context,
    pub domains: Slot2Domains,
    pub refreshes: u32,
}
impl Lab {
    pub fn new() -> Self {
        Self {
            monitor: Monitor::new(BINDING, 8, KEY).unwrap(),
            ctx: Context {
                binding: BINDING,
                owner_epoch: 8,
                current: Some(ready()),
                radio_on: true,
                published: true,
                confirmed_transition: false,
            },
            port: Memory {
                now: START,
                ticks: RefCell::default(),
                fresh: Some(ready()),
                checks: VecDeque::new(),
                checked: 0,
                notes: vec![],
                output: Buffer::default(),
                short: None,
                raw: None,
                enabled: true,
                pending: false,
                opens: vec![],
                delay: 0,
                fail: None,
            },
            domains: Slot2Domains::default(),
            refreshes: 0,
        }
    }
    pub fn domain_ctx(&self) -> DomainContext {
        DomainContext {
            binding: self.ctx.binding,
            radio_on: self.ctx.radio_on,
            clocks: Clocks {
                boottime_ns: self.port.now,
                monotonic_ns: self.port.now,
            },
        }
    }
    pub fn accept(&mut self, update: &Update) {
        assert!(update.query.is_none());
        let ctx = self.domain_ctx();
        match update.domain {
            Some(DomainEvent::Begin(event)) => assert!(self.domains.begin(event, ctx)),
            Some(DomainEvent::Receive {
                event,
                op,
                issued,
                observed,
                reg,
                act,
            }) => {
                let row = DomainReply::validated(event, op, issued, observed, reg, act);
                assert!(self.domains.receive(event, ctx, row))
            }
            Some(DomainEvent::Confirm(event)) => assert!(self.domains.confirm(event, ctx)),
            Some(DomainEvent::Clear) => self.domains.clear(),
            None => (),
        }
        if let Some(view) = update.refresh {
            assert!(Some(view) == self.ctx.current.map(Observation::sample));
            self.refreshes += 1;
        }
    }
    pub fn poll(&mut self) -> Option<Reply> {
        let update = self.monitor.poll(self.ctx, 1, &mut self.port).unwrap();
        self.accept(&update);
        update.reply
    }
    pub fn advance(&mut self) -> Option<Reply> {
        self.port.now += STEP;
        self.poll()
    }
    pub fn inspected() -> Self {
        let mut lab = Lab::new();
        lab.poll();
        for _ in 0..3 {
            assert!(lab.advance().is_none())
        }
        assert_eq!(lab.monitor.facility(), Some(true));
        lab
    }
    pub fn check(&mut self) {
        let start = self
            .monitor
            .confirm(self.ctx, 2, Verdict::Expected(false), &mut self.port)
            .unwrap();
        self.accept(&start);
        assert!(start.reply.is_none());
        assert!(self.advance().is_none());
        assert!(self.monitor.awaiting_acknowledgement());
    }
    pub fn ack(&mut self, outcome: Outcome) -> Option<Reply> {
        self.port.now += STEP;
        let update = self
            .monitor
            .acknowledge(self.ctx, 2, self.port.now - 1, outcome, &mut self.port)
            .unwrap();
        self.accept(&update);
        update.reply
    }
}
