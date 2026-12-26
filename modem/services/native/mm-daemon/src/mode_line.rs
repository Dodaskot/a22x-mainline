// SPDX-License-Identifier: GPL-2.0-or-later
//! The network mode of one SIM, by itself. The two slots of the modem hold
//! their modes apart, so a change of one asks nothing of the other: read
//! what the modem holds, send one command if that differs, read again. The
//! order for both SIMs (modes.rs) is only for the data moving between them.
//!
//! No I/O here. The caller reads the passive record of the slot, sends what
//! `step` asks for and keeps a choice only when the modem has taken it.
use a22x_n084_io::Networks;
use a22x_radio_core::modes::n086::{Kind, Phase, Record};
use a22x_telephony::subscription::Binding;

/// The driver keeps an accepted command for 200 ms at most. A record which
/// has not moved after this time belongs to a command it has dropped.
const DROPPED_NS: u64 = 600_000_000;
/// Later than the driver's own limit for a reply, 20 s. On 24.12. the modem
/// needed 5.9 s for a change right after calls on EDGE, and it had been given
/// up after 5 s.
const REPLY_NS: u64 = 21_000_000_000;
/// The driver takes nothing for 5 s after a command whose answer it could
/// not use.
const DAMAGED_NS: u64 = 6_000_000_000;
/// The modem may still show the earlier mode right after its answer.
const LOOK_AGAIN_NS: u64 = 1_000_000_000;
const TRIES: u8 = 3;
const ACCEPTED: u16 = 0x8000;

/// The byte of 080A for an MM mask.
pub(super) fn code(mask: u32) -> Option<u8> {
    Networks::from_mask(mask).map(Networks::code)
}

fn mask(value: u16) -> Option<u32> {
    [2, 6, 14, 30].into_iter().find(|m| holds(*m, value))
}

fn holds(mask: u32, value: u16) -> bool {
    code(mask).map(u16::from) == Some(value)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Ask {
    Read,
    Set,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum End {
    /// Read back from the modem, with or without a command.
    Holds { sent: bool },
    /// The modem has taken the command and not answered the last reading.
    Taken,
    /// The modem holds something else, None for a mode we do not know.
    Other(Option<u32>),
    /// No answer at all, so nobody knows.
    Silent,
    /// Another card, or the modem has started again.
    Gone,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Step {
    Wait,
    /// Send this, then report it with `sent`.
    Send(Ask),
    /// The modem has taken the command: the choice may be saved.
    Taken,
    End(End),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    /// Not before this time.
    Next(Ask, u64),
    Sent(Ask, Record, u64),
}

/// One change, or with `set` false one look at what the modem holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Change {
    pub(super) owner: Binding,
    /// What the modem is to hold: at most 14 without the data of the phone.
    pub(super) wanted: u32,
    card: (u64, u64, u64),
    stage: Stage,
    tries: u8,
    commanded: bool,
    taken: bool,
    /// Never a command, whatever the modem holds.
    only_read: bool,
}

fn card(r: &Record) -> (u64, u64, u64) {
    (r.run_ns, r.card_epoch, r.card_event)
}

impl Change {
    pub(super) fn new(owner: Binding, wanted: u32, record: &Record) -> Option<Self> {
        code(wanted)?;
        (record.slot == owner.slot).then_some(Self {
            owner,
            wanted,
            card: card(record),
            stage: Stage::Next(Ask::Read, 0),
            tries: 0,
            commanded: false,
            taken: false,
            only_read: false,
        })
    }

    /// The same without a command. It leaves a reading as the last record of
    /// the slot, which is where the order for both SIMs can start from.
    pub(super) fn reading(self) -> Self {
        Self {
            only_read: true,
            ..self
        }
    }

    /// A command is on its way or has been taken: too late to put it off.
    pub(super) fn commanded(&self) -> bool {
        self.commanded
    }

    pub(super) fn step(&mut self, record: Option<&Record>, now: u64) -> Step {
        let Some(record) = record else {
            return Step::Wait;
        };
        if card(record) != self.card || record.slot != self.owner.slot {
            return Step::End(End::Gone);
        }
        let (ask, before, at) = match self.stage {
            Stage::Next(ask, from) if now >= from => return Step::Send(ask),
            Stage::Next(..) => return Step::Wait,
            Stage::Sent(ask, before, at) => (ask, before, at),
        };
        let late = now.saturating_sub(at);
        if record.id == before.id {
            // Not on its way yet, or dropped before the modem saw it.
            return if late < DROPPED_NS {
                Step::Wait
            } else {
                self.again(ask, now)
            };
        }
        if record.id != before.id + 1 || !self.ours(ask, record) {
            // Something else asked in between: only a new reading helps.
            return self.again(Ask::Read, now);
        }
        match (record.phase, record.value) {
            (Phase::Reply, Some(value)) => self.reply(ask, value, now),
            (Phase::Wait | Phase::Unconfirmed, _) if late < REPLY_NS => Step::Wait,
            // The command had no answer. The modem may hold the new mode all
            // the same, so look once before anyone is told that it failed.
            _ if ask == Ask::Set => {
                self.stage = Stage::Next(Ask::Read, now.max(at.saturating_add(DAMAGED_NS)));
                Step::Wait
            }
            _ => Step::End(self.unanswered()),
        }
    }

    fn ours(&self, ask: Ask, record: &Record) -> bool {
        match ask {
            Ask::Read => record.kind == Kind::Get,
            Ask::Set => record.kind == Kind::Set && code(self.wanted) == Some(record.requested),
        }
    }

    fn unanswered(&self) -> End {
        if self.taken {
            End::Taken
        } else {
            End::Silent
        }
    }

    fn again(&mut self, ask: Ask, now: u64) -> Step {
        self.tries += 1;
        if self.tries >= TRIES {
            return Step::End(self.unanswered());
        }
        self.stage = Stage::Next(ask, now);
        Step::Wait
    }

    fn reply(&mut self, ask: Ask, value: u16, now: u64) -> Step {
        if ask == Ask::Set {
            if value != ACCEPTED {
                // A refusal says nothing about what it holds.
                self.stage = Stage::Next(Ask::Read, now);
                return Step::Wait;
            }
            self.taken = true;
            self.stage = Stage::Next(Ask::Read, now);
            return Step::Taken;
        }
        if holds(self.wanted, value) {
            return Step::End(End::Holds {
                sent: self.commanded,
            });
        }
        if !self.commanded && !self.only_read {
            self.stage = Stage::Next(Ask::Set, now);
            return Step::Wait;
        }
        if self.taken && self.tries + 1 < TRIES {
            self.tries += 1;
            self.stage = Stage::Next(Ask::Read, now.saturating_add(LOOK_AGAIN_NS));
            return Step::Wait;
        }
        Step::End(End::Other(mask(value)))
    }

    /// The driver has accepted the bytes. `before` was read just ahead.
    pub(super) fn sent(&mut self, ask: Ask, before: Record, now: u64) {
        self.commanded |= ask == Ask::Set;
        self.stage = Stage::Sent(ask, before, now);
    }
}

#[cfg(test)]
#[path = "mode_line_tests.rs"]
mod tests;
