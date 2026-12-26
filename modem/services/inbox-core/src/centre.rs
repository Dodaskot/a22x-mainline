//! Per-SIM SMS centre: reading and changing are different types. Nothing here
//! talks to a modem. A change plan exists only with an explicit `Right`.
use crate::{Binding, Error};

#[derive(Clone, PartialEq, Eq)]
pub enum Centre {
    /// Not read for this generation, or the modem refused. Not the same as empty.
    Unknown,
    Known(String),
}

#[derive(Default)]
pub struct Centres {
    lanes: [Option<(u64, Centre)>; 2],
}

/// Granted by the owner for one change only. There is no Default.
pub struct Right(());

impl Right {
    pub fn granted_by_user() -> Self {
        Right(())
    }
}

#[must_use]
pub struct Change {
    pub owner: Binding,
    pub number: String,
}

fn valid(number: &str) -> bool {
    let d = number.strip_prefix('+').unwrap_or(number);
    (1..=20).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit())
}

impl Centres {
    /// Result of a read on this lane. `None` means the read failed.
    pub fn observe(&mut self, owner: Binding, value: Option<&str>) -> Result<(), Error> {
        if let Some((g, _)) = &self.lanes[owner.slot as usize] {
            if *g > owner.generation {
                return Err(Error::Stale);
            }
        }
        let centre = match value {
            Some(v) if valid(v) => Centre::Known(v.to_owned()),
            _ => Centre::Unknown,
        };
        self.lanes[owner.slot as usize] = Some((owner.generation, centre));
        Ok(())
    }

    /// A card swap never inherits an earlier centre.
    pub fn get(&self, owner: Binding) -> Centre {
        match &self.lanes[owner.slot as usize] {
            Some((g, c)) if *g == owner.generation => c.clone(),
            _ => Centre::Unknown,
        }
    }

    /// Returns a plan only; the caller performs it (this crate never does).
    /// An unchanged value or an unreadable current state yields no plan.
    pub fn plan_change(
        &self,
        owner: Binding,
        number: &str,
        _right: &Right,
    ) -> Result<Change, Error> {
        if !valid(number) {
            return Err(Error::InvalidArgs);
        }
        match self.get(owner) {
            Centre::Known(c) if c == number => Err(Error::InvalidArgs),
            Centre::Known(_) => Ok(Change {
                owner,
                number: number.to_owned(),
            }),
            Centre::Unknown => Err(Error::WrongState),
        }
    }
}
