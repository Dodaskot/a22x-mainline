//! SMS-over-IMS readiness. IMS voice, packet data and an earlier success are
//! not inputs. Disagreeing sources give Conflict, never Yes.
use crate::{Binding, Error};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ready {
    Unknown,
    Yes,
    No,
    /// Event and direct query disagree; show as unknown, recheck.
    Conflict,
}

pub fn combine(event: Option<bool>, query: Option<bool>) -> Ready {
    match (event, query) {
        (Some(a), Some(b)) if a != b => Ready::Conflict,
        // The direct query is authoritative; an event alone is a hint.
        (_, Some(true)) => Ready::Yes,
        (_, Some(false)) => Ready::No,
        (Some(true), None) => Ready::Unknown,
        (Some(false), None) => Ready::No,
        (None, None) => Ready::Unknown,
    }
}

#[derive(Clone, Copy)]
struct Cell {
    generation: u64,
    event: Option<bool>,
    query: Option<bool>,
}

#[derive(Default)]
pub struct Tracker {
    lane: [Option<Cell>; 2],
}

impl Tracker {
    fn cell(&mut self, o: Binding) -> Result<&mut Cell, Error> {
        let fresh = Cell {
            generation: o.generation,
            event: None,
            query: None,
        };
        let c = self.lane[o.slot as usize].get_or_insert(fresh);
        match c.generation.cmp(&o.generation) {
            std::cmp::Ordering::Greater => Err(Error::Stale),
            std::cmp::Ordering::Less => {
                *c = fresh;
                Ok(c)
            }
            std::cmp::Ordering::Equal => Ok(c),
        }
    }

    pub fn event(&mut self, o: Binding, v: bool) -> Result<(), Error> {
        self.cell(o)?.event = Some(v);
        Ok(())
    }

    pub fn query(&mut self, o: Binding, v: bool) -> Result<(), Error> {
        self.cell(o)?.query = Some(v);
        Ok(())
    }

    /// Network or registration change: earlier answers no longer count until
    /// a fresh query. Registered data alone never restores readiness.
    pub fn network_changed(&mut self, o: Binding) -> Result<(), Error> {
        let c = self.cell(o)?;
        c.event = None;
        c.query = None;
        Ok(())
    }

    pub fn ready(&self, o: Binding) -> Ready {
        match self.lane[o.slot as usize] {
            Some(c) if c.generation == o.generation => combine(c.event, c.query),
            _ => Ready::Unknown,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Submission {
    Accepted,
    Rejected,
    /// No acknowledgement: neither accepted nor rejected.
    Unknown,
}

pub fn submission(ack: Option<bool>) -> Submission {
    match ack {
        Some(true) => Submission::Accepted,
        Some(false) => Submission::Rejected,
        None => Submission::Unknown,
    }
}
