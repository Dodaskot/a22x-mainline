//! Emergency numbers which only one line knows: those of its card (EF_ECC)
//! and of the country of the network it is registered in. They protect a call
//! that exists: from hold, from giving way and from the rules for callers.
//! How a number is dialed never depends on them.
use super::emergency_table::COUNTRIES;
use super::{Backend, Binding, CallState, State};
use crate::subscription::LineState;

/// More numbers than any card has records for them.
const MAX_CARD: usize = 32;

#[derive(Clone, Default)]
struct Known {
    owner: Option<Binding>,
    card: Vec<String>,
    country: Option<u16>,
}

impl Known {
    fn names(&self, number: &str) -> bool {
        self.card.iter().any(|n| n == number)
            || self
                .country
                .is_some_and(|c| of_country(c).any(|n| n == number))
    }
}

#[derive(Default)]
pub(super) struct Emergency([Known; 2]);

fn of_country(code: u16) -> impl Iterator<Item = &'static str> {
    COUNTRIES
        .binary_search_by_key(&code, |row| row.0)
        .map_or("", |i| COUNTRIES[i].1)
        .split_ascii_whitespace()
}

impl Backend {
    /// The numbers of EF_ECC of this very card.
    pub fn card_emergency(&mut self, owner: Binding, numbers: &[String]) {
        self.learn(owner, |known| {
            if known.card != numbers {
                known.card = numbers.iter().take(MAX_CARD).cloned().collect();
            }
        });
    }

    /// The country code of the network in which this line is registered now,
    /// None if that network is not known. Not called while the line is not
    /// registered: a gap in the coverage does not change the country.
    pub fn emergency_country(&mut self, owner: Binding, code: Option<u16>) {
        self.learn(owner, |known| known.country = code);
    }

    fn learn(&mut self, owner: Binding, change: impl FnOnce(&mut Known)) {
        if owner.generation == 0 || self.line(owner.slot).owner != owner {
            return;
        }
        let i = owner.slot as usize;
        let old = &self.emergency.0[i];
        let mut new = if old.owner == Some(owner) {
            old.clone()
        } else {
            Known {
                owner: Some(owner),
                ..Known::default()
            }
        };
        change(&mut new);
        // A call that is protected stays so until its end. The caller asks
        // again at its next turn.
        let loses = self.objects().any(|o| {
            o.owner == owner
                && matches!(o.state, State::Call(s, _) if s != CallState::Ended)
                && self.names_emergency(owner, &o.number)
                && !new.names(&o.number)
        });
        if !loses {
            self.emergency.0[i] = new;
        }
    }

    /// Whether the card or the country of this line names the number. The
    /// numbers which count everywhere are not in this list.
    pub fn names_emergency(&self, owner: Binding, number: &str) -> bool {
        let line = self.line(owner.slot);
        let known = &self.emergency.0[owner.slot as usize];
        line.owner == owner
            && line.state != LineState::Absent
            && known.owner == Some(owner)
            && known.names(number)
    }
}
