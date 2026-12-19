//! Test-only synthetic transcripts. No modem command generator or external IO
//! beyond the test's stdin and aggregate counters on stdout.
#![forbid(unsafe_code)]
use a22x_sms_core::{Event, Phase, Request, State, Step, TIMEOUT_NS};
use a22x_telephony::{
    backend::{Backend, Id, SmsOptions},
    subscription::{Binding, Line, LineState, Selection, Slot},
    Error,
};
use std::io::{self, BufRead, Write};
use std::num::NonZeroU32;

struct Trial {
    core: Backend,
    queue: State,
    now: u64,
    floor: [u64; 2],
    ids: Vec<Id>,
    answers: Vec<(u8, u8)>,
    callbacks: u64,
    lookups: u32,
    parts: u32,
    digest: u64,
}

impl Trial {
    fn new() -> Self {
        let mut core = Backend::new(NonZeroU32::new(1).unwrap());
        for slot in Slot::ALL {
            core.update_line(Line {
                owner: Binding {
                    slot,
                    generation: 1,
                },
                state: LineState::Home,
            })
            .unwrap();
        }
        Self {
            core,
            queue: State::default(),
            now: 0,
            floor: [100; 2],
            ids: vec![],
            answers: vec![],
            callbacks: 0,
            lookups: 0,
            parts: 0,
            digest: 0,
        }
    }

    fn send(&mut self, slot: Slot, length: usize) {
        assert!(self.ids.len() < 8 && matches!(length, 1 | 161 | 307));
        let serial = 1 + self.ids.len() as u64;
        let owner = self.core.line(slot).owner;
        let options = SmsOptions::new((serial == 2).then_some(720), serial == 3).unwrap();
        let id = self
            .core
            .create_sms_with(
                Selection::Explicit(slot),
                "000".into(),
                "a".repeat(length),
                options,
            )
            .unwrap();
        self.queue
            .prepare(&mut self.core, owner, serial, self.now, id)
            .unwrap();
        self.ids.push(id);
        self.answers.push((0, 0));
    }

    fn pump(&mut self) {
        if let Some(ticket) = self.queue.next(&mut self.core, self.now).unwrap() {
            let slot = ticket.owner().slot;
            let floor = self.floor[slot as usize];
            match self
                .queue
                .request(&mut self.core, ticket, floor, self.now)
                .unwrap()
            {
                Request::Lookup { owner } => {
                    assert_eq!(owner, ticket.owner());
                    self.lookups += 1;
                }
                Request::Submit {
                    owner,
                    centre,
                    part,
                } => {
                    assert_eq!(owner, ticket.owner());
                    self.parts += 1;
                    // Accumulate the original prefix, TPDU and final-part flag.
                    // No message bytes leave this process.
                    for x in [slot.number(), u8::from(part.number == part.total)]
                        .iter()
                        .chain(centre)
                        .chain(part.bytes)
                    {
                        self.digest = self.digest.wrapping_mul(257).wrapping_add(u64::from(*x));
                    }
                }
            }
        }
        while let Some(c) = self.queue.pop_completion() {
            let index = c.intent.serial as usize - 1;
            assert_eq!(self.ids[index], c.intent.id);
            assert_eq!(self.answers[index], (0, 0));
            self.callbacks = self.callbacks * 10 + c.intent.serial;
            self.answers[index] = match c.result {
                Ok(reference) => (1, reference),
                Err(Error::Rejected) => (2, 0),
                Err(Error::Aborted) => (3, 0),
                Err(Error::Timeout) => (4, 0),
                Err(Error::WrongState) => (5, 0),
                Err(other) => panic!("unexpected callback {other:?}"),
            };
        }
        self.core.drain().for_each(drop);
    }

    fn apply(&mut self, row: &[&str]) -> bool {
        let mut handled = true;
        match row {
            ["start" | "enqueue", slot, len] => self.send(parse_slot(slot), len.parse().unwrap()),
            ["event", slot, seq, cmd, kind, body] => {
                let slot = parse_slot(slot);
                let seq = (*seq != "-").then(|| seq.parse::<u64>().unwrap());
                self.floor[slot as usize] = self.floor[slot as usize].max(seq.unwrap_or_default());
                let data = bytes(body);
                let event = Event {
                    slot,
                    sequence: seq,
                    command: cmd.parse().unwrap(),
                    kind: kind.parse().unwrap(),
                    data: &data,
                };
                let owner = self.core.line(slot).owner;
                handled = self
                    .queue
                    .observe(&mut self.core, owner, self.now, event)
                    .unwrap()
                    != Step::Foreign;
            }
            ["withdraw", slot] => {
                let mut owner = self.core.line(parse_slot(slot)).owner;
                owner.generation += 1;
                self.core
                    .update_line(Line {
                        owner,
                        state: LineState::Absent,
                    })
                    .unwrap();
                self.queue.expire(&mut self.core, self.now).unwrap();
            }
            ["replace"] => {
                let mut owner = self.queue.head().unwrap().owner;
                owner.generation += 1;
                self.core
                    .update_line(Line {
                        owner,
                        state: LineState::Home,
                    })
                    .unwrap();
                self.queue.expire(&mut self.core, self.now).unwrap();
            }
            ["timeout"] => {
                self.now = TIMEOUT_NS;
                self.queue.expire(&mut self.core, self.now).unwrap();
            }
            ["abort"] => {
                let owner = self.queue.head().unwrap().owner;
                self.queue
                    .interrupt(&mut self.core, owner, self.now)
                    .unwrap();
            }
            ["tick", seconds] => {
                self.now = seconds.parse::<u64>().unwrap() * 1_000_000_000;
                self.queue.expire(&mut self.core, self.now).unwrap();
            }
            _ => panic!("invalid test operation"),
        }
        self.pump();
        handled
    }

    fn report(&self, handled: bool, out: &mut impl Write) -> io::Result<()> {
        let phase = match self.queue.phase() {
            Some(Phase::Centre) => 10,
            Some(Phase::Submit) => 1,
            None => 0,
        };
        let slot = self.queue.head().map_or(0, |h| h.owner.slot.number());
        let fences = Slot::ALL.into_iter().fold(0, |mask, s| {
            mask | (u8::from(self.queue.uncertain(s)) << s as u8)
        });
        write!(
            out,
            "{} {} {} {} {} {} {} {} {}",
            u8::from(handled),
            phase,
            slot,
            self.lookups,
            self.parts,
            self.digest,
            fences,
            self.callbacks,
            self.queue.deadline_ns().unwrap_or_default()
        )?;
        for (i, &id) in self.ids.iter().enumerate() {
            let state = self.queue.state(&self.core, id).map_or(0, |s| s.mm());
            let (verdict, reference) = self.answers[i];
            write!(out, " {state} {reference} {verdict}")?;
        }
        writeln!(out)
    }
}

fn parse_slot(token: &str) -> Slot {
    Slot::try_from(token.parse::<u8>().unwrap()).unwrap()
}

fn bytes(token: &str) -> Vec<u8> {
    if token == "-" {
        return vec![];
    }
    assert!(token.len() <= 24 && token.len().is_multiple_of(2) && token.is_ascii());
    (0..token.len())
        .step_by(2)
        .map(|p| u8::from_str_radix(&token[p..p + 2], 16).unwrap())
        .collect()
}

fn main() -> io::Result<()> {
    let mut trial = Trial::new();
    let mut output = io::BufWriter::new(io::stdout().lock());
    for line in io::stdin().lock().lines() {
        let line = line?;
        let row: Vec<_> = line.split_ascii_whitespace().collect();
        if row.first() == Some(&"start") {
            trial = Trial::new();
        }
        let handled = trial.apply(&row);
        trial.report(handled, &mut output)?;
    }
    output.flush()
}
