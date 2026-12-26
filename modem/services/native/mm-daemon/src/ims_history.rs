// SPDX-License-Identifier: GPL-2.0-or-later
//! What happened to the IMS registration of one line, for a person who asks
//! why it is missing. Kept in memory for the present card only. It holds
//! kinds and times, never an address, an identity or a code of an operator,
//! and nothing in the service decides anything from it.
use super::Binding;
use a22x_ims_access::{Kind, Note};
use a22x_ims_worker::registration::{RETRY, UNKNOWN_CARD};

const SECOND: u64 = 1_000_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Why {
    /// A final answer of the network other than its grant.
    Refused,
    NoAnswer,
    /// The network and the card did not agree on keys.
    Sim,
}

/// One entry of the registration owner, in the order of its work.
#[derive(Clone, Copy)]
pub(in crate::service) enum Entry {
    Try(Kind),
    Note(Note),
}

/// The times are CLOCK_BOOTTIME in nanoseconds.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct History {
    owner: Option<Binding>,
    worker: u64,
    registered: Option<bool>,
    pub(crate) changed: Option<u64>,
    pub(crate) attempt: Option<u64>,
    pub(crate) why: Option<Why>,
    next: Option<u64>,
    /// Whether the card has its IMS connection to the network.
    pub(crate) connected: Option<bool>,
    open: Option<Kind>,
    agreed: bool,
    failures: usize,
    accepted: bool,
}

impl History {
    /// Another card starts without the times and reasons of the old one.
    pub(in crate::service) fn follow(&mut self, owner: Option<Binding>) {
        if self.owner != owner {
            *self = Self {
                owner,
                ..Self::default()
            };
        }
    }

    pub(in crate::service) fn owned(&self, owner: Binding) -> bool {
        self.owner == Some(owner)
    }

    #[cfg(test)]
    pub(in crate::service) fn fixture(why: Option<Why>, connected: Option<bool>) -> Self {
        Self {
            why,
            connected,
            ..Self::default()
        }
    }

    /// True while a try is under way.
    pub(crate) fn trying(&self) -> bool {
        self.open == Some(Kind::Initial)
    }

    /// The next try as far as it is known and still ahead.
    pub(crate) fn next(&self, now: u64) -> Option<u64> {
        self.next
            .filter(|&at| at > now && self.registered != Some(true))
    }

    /// The pauses of the worker, which asks a network that has never
    /// accepted this card less often.
    fn plan(&mut self, at: u64) {
        let step = self.failures.saturating_sub(1);
        let last = if self.accepted {
            RETRY[RETRY.len() - 1]
        } else {
            UNKNOWN_CARD
        };
        let pause = RETRY.get(step).copied().unwrap_or(last);
        self.next = Some(at.saturating_add(pause * SECOND));
    }

    pub(in crate::service) fn entry(&mut self, entry: Entry, at: u64) {
        match entry {
            Entry::Try(kind) => {
                self.open = Some(kind);
                self.agreed = false;
                if kind != Kind::Withdraw {
                    self.attempt = Some(at);
                    self.next = None;
                }
            }
            Entry::Note(note) => self.note(note, at),
        }
    }

    fn note(&mut self, note: Note, at: u64) {
        let why = match note {
            Note::Agreed => {
                self.agreed = true;
                return;
            }
            Note::Registered(_) => {
                self.open = None;
                self.why = None;
                self.next = None;
                self.failures = 0;
                self.accepted = true;
                return;
            }
            // The card does not tell who it is, so no try begins at all.
            Note::Identity(false) => {
                self.why = Some(Why::Sim);
                return;
            }
            Note::Withdrawn => {
                self.open = Some(Kind::Withdraw);
                Why::Refused
            }
            Note::Refused(_) => Why::Sim,
            Note::Timeout => Why::NoAnswer,
            // Before the keys this is the ordinary question of the network.
            Note::Status(401) if !self.agreed => return,
            Note::Status(code) if code >= 300 => Why::Refused,
            _ => return,
        };
        // A try can end with two notes and counts once.
        match self.open.take() {
            None => {}
            // The removal after a failed try. The pause begins now.
            Some(Kind::Withdraw) => {
                if self.why.is_some() && self.failures > 0 {
                    self.plan(at);
                }
            }
            Some(_) => {
                self.why = Some(why);
                self.failures = self.failures.saturating_add(1);
                self.plan(at);
            }
        }
    }

    /// A new worker counts its pauses from the beginning.
    pub(in crate::service) fn worker(&mut self, worker: u64) {
        if worker != self.worker {
            self.worker = worker;
            self.failures = 0;
            self.accepted = false;
            self.open = None;
            self.next = None;
        }
    }

    /// The state which the service has published for this line.
    pub(in crate::service) fn state(&mut self, registered: Option<bool>, at: u64) {
        // Unknown is no event: the last known state keeps its time.
        if registered.is_some() && self.registered != registered {
            if self.registered.is_some() || registered == Some(true) {
                self.changed = Some(at);
            }
            self.registered = registered;
        }
    }

    /// The worker has ended. The service starts the next one, not earlier.
    pub(in crate::service) fn ended(&mut self, until: Option<u64>) {
        self.open = None;
        self.next = until;
    }
}

#[cfg(test)]
#[path = "ims_history_tests.rs"]
mod tests;
