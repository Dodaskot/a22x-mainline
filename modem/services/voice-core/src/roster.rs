//! Validate both legs before publishing the first transition. An unsolicited
//! table can update known calls, but cannot create or remove a caller.
use crate::wire::{Number, Rows};
use a22x_telephony::{
    backend::{Direction, Id, Reason},
    Error,
};

pub use a22x_telephony::backend::CallState as Phase;

pub(crate) fn is_live(phase: Phase) -> bool {
    !matches!(phase, Phase::Draft | Phase::Ended)
}

/// A snapshot of one *live* CS object from the selected binding.
#[derive(Clone, Copy)]
pub struct Call<'a> {
    pub id: Id,
    pub direction: Direction,
    pub phase: Phase,
    pub ident: Option<u8>,
    pub number: &'a str,
}

/// None for id denotes a freshly identified waiting call. A non-empty number
/// is provided only for an empty field or for a new waiting object.
#[derive(Clone, Copy)]
pub struct Edit<'a> {
    pub id: Option<Id>,
    pub ident: Option<u8>,
    pub phase: Phase,
    pub reason: Reason,
    pub number: Number<'a>,
}

pub struct Plan<'a>([Option<Edit<'a>>; 2]);

impl<'a> Plan<'a> {
    pub fn edits(&self) -> impl Iterator<Item = Edit<'a>> + '_ {
        self.0.iter().flatten().copied()
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Proof {
    /// The pending read's ordered object IDs still match the live set.
    pub solicited: bool,
    /// The current management operation still refers to these calls.
    pub managing: bool,
    /// Explicit CS multi-call policy. Independent of IMS multi-call policy.
    pub multi: bool,
}

pub fn plan<'a>(live: &[Call<'_>], rows: &Rows<'a>, proof: Proof) -> Result<Plan<'a>, Error> {
    use Direction::Incoming as Mt;
    use Phase::*;
    if live.is_empty()
        || live.len() > 2
        || live
            .iter()
            .any(|c| !is_live(c.phase) || c.ident == Some(255))
    {
        return Err(Error::WrongState);
    }
    if let [a, b] = live {
        if a.id == b.id || (a.ident.is_some() && a.ident == b.ident) {
            return Err(Error::Protocol);
        }
    }

    let table = rows.entries();
    // A terminal row counts as an absence only if both its ID and direction match.
    for row in table.iter().filter(|row| row.state == 7) {
        if !live
            .iter()
            .any(|call| call.ident == Some(row.ident) && call.direction == row.direction)
        {
            return Err(Error::Stale);
        }
    }
    let count = table.iter().filter(|row| row.state != 7).count();
    let mut matched = [false; 2];
    let mut edits = [None; 2];
    let mut fresh = false;
    for (index, row) in table.iter().filter(|row| row.state != 7).enumerate() {
        let mt = row.direction == Mt;
        let ringing = matches!(row.state, 5 | 6);
        if (!mt && ringing) || (mt && matches!(row.state, 3 | 4)) {
            return Err(Error::Protocol);
        }
        let bound = live.iter().position(|c| c.ident == Some(row.ident));
        let target = bound.or_else(|| {
            let mut candidates = live.iter().enumerate().filter(|(i, c)| {
                c.ident.is_none()
                    && !matched[*i]
                    && c.direction == row.direction
                    && (!ringing || matches!(c.phase, Incoming | Waiting))
            });
            let (i, _) = candidates.next()?;
            candidates.next().is_none().then_some(i)
        });
        let (id, number) = if let Some(i) = target {
            let c = live[i];
            if matched[i]
                || c.direction != row.direction
                || (mt
                    && !row.number.is_empty()
                    && !c.number.is_empty()
                    && !row.number.matches(c.number))
                || (matches!(c.phase, Active | Held) && !matches!(row.state, 1 | 2))
            {
                return Err(Error::Stale);
            }
            matched[i] = true;
            (
                Some(c.id),
                if c.number.is_empty() {
                    row.number
                } else {
                    Number::default()
                },
            )
        } else {
            if fresh || !mt || !ringing || !proof.solicited || !proof.multi {
                return Err(Error::WrongState);
            }
            fresh = true;
            (None, row.number)
        };
        let (phase, reason) = match row.state {
            1 => (Active, Reason::Accepted),
            2 => (Held, Reason::None),
            3 => (Dialing, Reason::None),
            4 => (Alerting, Reason::None),
            5 | 6 if count > 1 || id.is_none() => (Waiting, Reason::Incoming),
            5 | 6 => (Incoming, Reason::Incoming),
            _ => return Err(Error::Protocol),
        };
        edits[index] = Some(Edit {
            id,
            ident: Some(row.ident),
            phase,
            reason,
            number,
        });
    }

    if let [Some(a), Some(b)] = edits {
        match (a.phase, b.phase) {
            (Active, Held | Waiting) => {
                // A new waiting object is announced after updating the primary.
                if b.id.is_some() {
                    edits.swap(0, 1);
                }
            }
            (Held | Waiting, Active) => {
                if a.id.is_none() {
                    edits.swap(0, 1);
                }
            }
            _ => return Err(Error::Protocol),
        }
    }
    // A validated absence precedes any surviving state change. Confirm the
    // old ID before releasing a resource or scheduling the second HangupAll.
    let mut out = [None; 2];
    let mut n = 0;
    for (i, c) in live.iter().enumerate() {
        if !matched[i] {
            if fresh || !(proof.solicited || proof.managing) || c.ident.is_none() {
                return Err(Error::WrongState);
            }
            out[n] = Some(Edit {
                id: Some(c.id),
                ident: c.ident,
                phase: Ended,
                reason: Reason::Ended,
                number: Number::default(),
            });
            n += 1;
        }
    }
    for edit in edits.into_iter().flatten() {
        // Fresh callers cannot coexist with an absence or a third entry.
        *out.get_mut(n).ok_or(Error::Protocol)? = Some(edit);
        n += 1;
    }
    Ok(Plan(out))
}
