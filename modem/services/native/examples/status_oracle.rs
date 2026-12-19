//! Synthetic status transcript. No hardware input or transport modules.
#![forbid(unsafe_code)]
use a22x_telephony::{
    backend::{Action, Backend, Start, State, Ticket},
    sms_status::{Event, Phase, Protocol, Request, Step},
    subscription::{Binding, Line, LineState, Selection, Slot},
    Error,
};
use std::io::{self, BufRead, Read, Write};
use std::num::NonZeroU32;

struct Trial {
    core: Backend,
    protocol: Protocol,
    ticket: Ticket,
    floor: u64,
    lookups: u32,
    submissions: u32,
    reference: u8,
    verdict: u8,
}

fn number<T: std::str::FromStr>(input: &str) -> Result<T, Error> {
    input.parse().map_err(|_| Error::InvalidArgs)
}
fn bytes(data: &str) -> Result<Vec<u8>, Error> {
    if data == "-" {
        return Ok(Vec::new());
    }
    if data.len() % 2 != 0 || !data.is_ascii() {
        return Err(Error::InvalidArgs);
    }
    (0..data.len())
        .step_by(2)
        .map(|p| u8::from_str_radix(&data[p..p + 2], 16).map_err(|_| Error::InvalidArgs))
        .collect()
}

impl Trial {
    fn start(slot: Slot, length: usize) -> Result<Self, Error> {
        if !matches!(length, 1 | 161 | 307) {
            return Err(Error::InvalidArgs);
        }
        let mut core = Backend::new(NonZeroU32::new(1).unwrap());
        let owner = Binding {
            slot,
            generation: 10 + u64::from(slot.number()),
        };
        core.update_line(Line {
            owner,
            state: LineState::Home,
        })?;
        let id = core.create_sms(
            Selection::Explicit(slot),
            "00000001".to_string(),
            "a".repeat(length),
        )?;
        let Start::Submit(ticket) = core.begin(id, Action::Send, 0)? else {
            return Err(Error::Protocol);
        };
        let mut trial = Self {
            core,
            protocol: Protocol::default(),
            ticket,
            floor: 100,
            lookups: 0,
            submissions: 0,
            reference: 0,
            verdict: 0,
        };
        trial.next()?;
        Ok(trial)
    }
    fn next(&mut self) -> Result<(), Error> {
        match self
            .protocol
            .request(&mut self.core, self.ticket, self.floor, 0)?
        {
            Request::Lookup { owner } => {
                if owner != self.ticket.owner() {
                    return Err(Error::Protocol);
                }
                self.lookups += 1;
            }
            Request::Submit {
                owner,
                centre,
                part,
            } => {
                if owner != self.ticket.owner()
                    || centre.len() != 1 + usize::from(centre[0])
                    || part.bytes.is_empty()
                    || u32::from(part.number) != self.submissions + 1
                {
                    return Err(Error::Protocol);
                }
                self.submissions += 1;
            }
        }
        Ok(())
    }
    fn step(&mut self, args: &[&str]) -> Result<bool, Error> {
        let step = match args {
            ["event", slot, seq, cmd, kind, data] => {
                let slot = Slot::try_from(number::<u8>(slot)?)?;
                let sequence = if *seq == "-" {
                    None
                } else {
                    Some(number::<u64>(seq)?)
                };
                if slot == self.ticket.owner().slot {
                    self.floor = self.floor.max(sequence.unwrap_or(0));
                }
                let data = bytes(data)?;
                let event = Event {
                    slot,
                    sequence,
                    command: number(cmd)?,
                    kind: number(kind)?,
                    data: &data,
                };
                self.protocol.observe(&mut self.core, event, 0)?
            }
            ["timeout"] => self
                .protocol
                .expire(&mut self.core, self.ticket.deadline())?,
            ["abort"] => self.protocol.write_failed(&mut self.core, self.ticket, 0)?,
            ["replace"] => {
                let mut owner = self.ticket.owner();
                owner.generation += 1;
                self.core.update_line(Line {
                    owner,
                    state: LineState::Home,
                })?;
                self.protocol.expire(&mut self.core, 0)?
            }
            _ => return Err(Error::InvalidArgs),
        };
        match step {
            Step::Foreign => return Ok(false),
            Step::Ignored => (),
            Step::Ready => self.next()?,
            Step::Confirmed { reference } => {
                self.reference = reference;
                self.verdict = 1;
            }
            Step::Rejected => self.verdict = 2,
            Step::Aborted => self.verdict = 3,
            Step::Timeout => self.verdict = 4,
        }
        Ok(true)
    }
    fn report(&self, handled: bool, out: &mut impl Write) -> io::Result<()> {
        let phase = match self.protocol.phase() {
            Some(Phase::Centre) => 10,
            Some(Phase::Submit) => 1,
            None => 0,
        };
        let state = match self
            .core
            .object(self.ticket.object())
            .map(|item| item.state)
        {
            Ok(State::Sms(s)) => s.mm(),
            _ => 0,
        };
        let fenced = phase == 0 && self.core.unresolved().is_some();
        writeln!(
            out,
            "{} {} {} {} {} {} {} {}",
            u8::from(handled),
            phase,
            self.lookups,
            self.submissions,
            state,
            self.reference,
            u8::from(fenced),
            self.verdict
        )
    }
}
fn bad() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn main() -> io::Result<()> {
    let mut trial = None;
    let mut input = io::stdin().lock();
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut row = String::new();
    loop {
        row.clear();
        let size = (&mut input).take(257).read_line(&mut row)?;
        if size == 0 {
            break;
        }
        if size > 256 || !row.ends_with('\n') {
            return Err(bad());
        }
        let args: Vec<_> = row.split_whitespace().collect();
        let handled = if let ["start", slot, len] = args.as_slice() {
            let slot = Slot::try_from(number::<u8>(slot).map_err(|_| bad())?).map_err(|_| bad())?;
            trial = Some(Trial::start(slot, number(len).map_err(|_| bad())?).map_err(|_| bad())?);
            true
        } else {
            trial
                .as_mut()
                .ok_or_else(bad)?
                .step(&args)
                .map_err(|_| bad())?
        };
        trial.as_ref().ok_or_else(bad)?.report(handled, &mut out)?;
    }
    out.flush()
}
