// SPDX-License-Identifier: GPL-2.0-or-later
//! What the helper leaves in the system journal: fixed words and numbers.
//! No address, prefix, alias or identifier of a card can get here, the
//! types passed in do not carry any.
use crate::{controller::Readiness, Exit, Facts, Fault, Mode, Port, Result};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    Ready,
    /// No public address, one the kernel does not let us use, one without
    /// the identifier of this link, or more than one.
    NoAddress,
    Unusable,
    Unmatched,
    Several,
    Waiting,
    Failed(Fault),
}

fn state(result: &Result<Readiness>, facts: Option<Facts>) -> State {
    match (result, facts) {
        (Ok(Readiness::Ready), _) => State::Ready,
        (Err(fault), _) => State::Failed(*fault),
        (_, None) => State::Waiting,
        (_, Some(f)) if f.global == 0 => State::NoAddress,
        (_, Some(f)) if f.global == f.unusable => State::Unusable,
        (_, Some(f)) if f.global - f.unusable == 1 => State::Unmatched,
        _ => State::Several,
    }
}

pub(crate) struct Journal {
    mode: Mode,
    last: Option<State>,
    looks: u32,
    /// When a packet of the network was first seen on the link. The first
    /// one after a router solicitation is its advertisement.
    first: Option<Facts>,
    heard: Option<Duration>,
}

impl Journal {
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            last: None,
            looks: 0,
            first: None,
            heard: None,
        }
    }

    fn note(&mut self, facts: Option<Facts>, at: Duration) {
        let Some(now) = facts else { return };
        let first = self.first.get_or_insert(now);
        if self.heard.is_none() && now.rx != first.rx {
            self.heard = Some(at);
        }
    }

    /// One line for each change of the state, not for each look.
    pub fn look(&mut self, result: &Result<Readiness>, port: &impl Port, at: Duration) {
        self.looks = self.looks.saturating_add(1);
        let ready = matches!(result, Ok(Readiness::Ready));
        // A settled link is looked at every 5 s: no extra work there.
        if ready && self.last == Some(State::Ready) {
            return;
        }
        let facts = port.facts();
        self.note(facts, at);
        let state = state(result, facts);
        if self.last.replace(state) != Some(state) {
            self.write(&format!("{state:?}"), facts, at);
        }
    }

    pub fn end(&mut self, exit: Exit, port: &impl Port, at: Duration) {
        let facts = port.facts();
        self.note(facts, at);
        self.write(&format!("ends {exit:?}"), facts, at);
    }

    fn write(&self, what: &str, facts: Option<Facts>, at: Duration) {
        #[cfg(not(test))]
        {
            use std::io::Write;
            // A closed stderr must not end the owner of the link.
            let _ = writeln!(std::io::stderr(), "{}", self.line(what, facts, at));
        }
        #[cfg(test)]
        let _ = self.line(what, facts, at);
    }

    fn line(&self, what: &str, facts: Option<Facts>, at: Duration) -> String {
        let mut line = format!(
            "a22x-ims-net: {} {what} at={}ms looks={}",
            self.mode.name(),
            at.as_millis(),
            self.looks
        );
        if let Some(f) = facts {
            line += &format!(
                " local={} global={} unusable={} rx={} tx={} drop={}",
                f.local, f.global, f.unusable, f.rx, f.tx, f.dropped
            );
        }
        if let Some(heard) = self.heard {
            line += &format!(" heard={}ms", heard.as_millis());
        }
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_waiting_link_is_told_apart_by_numbers_only() {
        let facts = |global, unusable| {
            Some(Facts {
                local: 1,
                global,
                unusable,
                rx: 2,
                tx: 3,
                dropped: 0,
            })
        };
        let waiting = Ok(Readiness::Waiting);
        for (seen, expected) in [
            (None, State::Waiting),
            (facts(0, 0), State::NoAddress),
            (facts(1, 1), State::Unusable),
            (facts(1, 0), State::Unmatched),
            (facts(2, 1), State::Unmatched),
            (facts(2, 0), State::Several),
        ] {
            assert_eq!(state(&waiting, seen), expected);
            assert_eq!(state(&Ok(Readiness::Ready), seen), State::Ready);
            assert_eq!(state(&Err(Fault::Busy), seen), State::Failed(Fault::Busy));
        }
        let mut journal = Journal::new(Mode::Sim2Once);
        journal.note(facts(0, 0), Duration::from_secs(2));
        assert_eq!(journal.heard, None);
        let later = facts(0, 0).map(|f| Facts { rx: 3, ..f });
        journal.note(later, Duration::from_secs(4));
        journal.note(later, Duration::from_secs(6));
        assert_eq!(
            journal.line("ends Unfinished", later, Duration::from_millis(12_004)),
            "a22x-ims-net: a22x2 ends Unfinished at=12004ms looks=0 local=1 global=0 \
             unusable=0 rx=3 tx=3 drop=0 heard=4000ms"
        );
    }
}
