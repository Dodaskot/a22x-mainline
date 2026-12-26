//! One missed-call record for a caller who could not be presented.
//! The line keeps the caller until its own transport proves that the attempt
//! is over. A caller who rings again after the conversation is not missed.
use super::*;
use a22x_telephony::backend::Direction;
use cs::wire::{Frame, Signal};

/// Addressed to the exact subscription that was called. No Debug, so the
/// number cannot reach a log through this type.
pub struct Missed {
    pub owner: Binding,
    /// Empty if the network has not supplied a usable number.
    pub number: String,
}

/// The two transports cannot confirm the end of each other's caller.
#[derive(Default)]
pub(super) struct Withheld {
    worker: Option<String>,
    circuit: Option<Circuit>,
}

struct Circuit {
    leg: Option<u8>,
    number: String,
}

impl Withheld {
    fn learn(known: &mut String, number: String) {
        if known.is_empty() {
            *known = number;
        }
    }
}

impl Service {
    fn withheld(&mut self, owner: Binding) -> &mut Withheld {
        &mut self.withheld[owner.slot as usize]
    }

    pub(super) fn withhold_worker(&mut self, owner: Binding, number: String) {
        let known = self.withheld(owner).worker.get_or_insert_default();
        Withheld::learn(known, number);
    }

    /// A repeated indication may supply the number, never a second caller.
    pub(super) fn update_withheld_worker(&mut self, owner: Binding, number: String) {
        if let Some(known) = &mut self.withheld(owner).worker {
            Withheld::learn(known, number);
        }
    }

    /// No Busy was written for this caller and none is being written, so the
    /// worker's own end still belongs to it. Otherwise Busy keeps the record.
    pub(super) fn unrefused(&self, owner: Binding) -> bool {
        self.withheld[owner.slot as usize].worker.is_some()
            && self.dialog.as_ref().is_none_or(|d| d.owner != owner)
            && !self.flight.is_some_and(|p| {
                p.token.binding == owner
                    && p.token.operation == Operation::Automatic(Automatic::Busy)
            })
    }

    /// A rule of the user refuses this circuit caller, as far as its number is
    /// known. Such a caller ends nothing.
    pub(super) fn withheld_blocked(&self, b: &Backend, owner: Binding) -> bool {
        self.withheld[owner.slot as usize]
            .circuit
            .as_ref()
            .is_some_and(|c| !emergency(b, owner, &c.number) && b.refuses_caller(owner, &c.number))
    }

    pub(super) fn withheld_number(&mut self, owner: Binding) -> String {
        self.withheld(owner).worker.clone().unwrap_or_default()
    }

    /// The same caller is about to ring normally and owns its own object.
    pub(super) fn present_worker(&mut self, owner: Binding) {
        self.withheld(owner).worker = None;
    }

    pub(super) fn present_circuit(&mut self, owner: Binding) {
        self.withheld(owner).circuit = None;
    }

    pub(super) fn missed_worker(&mut self, owner: Binding) -> Option<Missed> {
        let number = self.withheld(owner).worker.take()?;
        Some(Missed { owner, number })
    }

    /// Follow one circuit caller through this line's own notifications.
    /// `hidden` means that another conversation prevents presentation now.
    /// Only a release or a complete list without the caller ends the wait.
    pub(super) fn follow_circuit(
        &mut self,
        owner: Binding,
        hidden: bool,
        f: Frame<'_>,
    ) -> Option<Missed> {
        let seen = &mut self.withheld(owner).circuit;
        let gone = match f.signal().ok()? {
            Signal::Incoming if f.kind == 3 => {
                if hidden && seen.is_none() {
                    *seen = Some(Circuit {
                        leg: None,
                        number: String::new(),
                    });
                }
                false
            }
            Signal::List(rows) => {
                let mut ringing = rows.entries().iter().filter(|row| {
                    row.direction == Direction::Incoming && matches!(row.state, 5 | 6)
                });
                match (ringing.next(), ringing.next()) {
                    (Some(row), None) => {
                        let same = seen
                            .as_ref()
                            .is_none_or(|c| c.leg.is_none_or(|leg| leg == row.ident));
                        if same && (hidden || seen.is_some()) {
                            let known = seen.get_or_insert(Circuit {
                                leg: None,
                                number: String::new(),
                            });
                            known.leg = Some(row.ident);
                            Withheld::learn(&mut known.number, row.number.into_string());
                        }
                        false
                    }
                    (None, _) => true,
                    // Two callers at once cannot be told apart here.
                    _ => false,
                }
            }
            Signal::Status { ident, code: 4 } => seen
                .as_ref()
                .is_some_and(|c| c.leg.is_none_or(|leg| leg == ident)),
            _ => false,
        };
        if !gone {
            return None;
        }
        let Circuit { number, .. } = seen.take()?;
        Some(Missed { owner, number })
    }
}
